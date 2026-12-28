use std::future::poll_fn;
use std::io;
use std::os::unix::net::UnixStream;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

pub use gpu::Export;
#[cfg(feature = "test-input")]
pub use gpu::FrameMetrics;
pub use graphics::{GraphicsConfig, OutputConfig};
use host::Nested;
pub use native::{NativeOutput, NativeStatus};
use render::{Head, VirtualOutput};
use server::Server;
use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::desktop::{PopupGrab, PopupManager, Space, Window};
use smithay::input::keyboard::{KeyboardHandle, SerializedMods};
use smithay::input::pointer::{CursorImageStatus, PointerHandle};
use smithay::input::{Seat, SeatState};
use smithay::reexports::wayland_server::{DisplayHandle, ListeningSocket};
use smithay::utils::{Logical, Point};
use smithay::wayland::compositor::CompositorState;
use smithay::wayland::fractional_scale::FractionalScaleManagerState;
use smithay::wayland::output::OutputManagerState;
use smithay::wayland::pointer_constraints::PointerConstraintsState;
use smithay::wayland::relative_pointer::RelativePointerManagerState;
use smithay::wayland::selection::data_device::DataDeviceState;
use smithay::wayland::shell::xdg::XdgShellState;
use smithay::wayland::shm::ShmState;
use smithay::wayland::viewporter::ViewporterState;

use crate::Trackpad;

mod buffer;
mod color;
mod configure;
#[cfg(feature = "test-input")]
mod fixture;
mod gpu;
mod graphics;
mod host;
mod input;
mod native;
mod presentation;
mod render;
mod scene;
mod server;
mod shell;
mod subsurface;
mod transfer;

#[cfg(test)]
mod tests;

const REFRESH: Duration = Duration::from_nanos(1_000_000_000 / 60);

// Some sources latch readiness in poll rather than dispatch. A ready seat
// batch or output must not prevent a later fence from observing its signal.
fn any_ready(sources: impl IntoIterator<Item = Poll<io::Result<()>>>) -> Poll<io::Result<()>> {
    let mut ready = Poll::Pending;
    for source in sources {
        if let Poll::Ready(result) = source {
            result?;
            ready = Poll::Ready(Ok(()));
        }
    }
    ready
}

/// Destination for the same protocol, scene and input dispatcher.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// Two adjacent 640x480 logical outputs at 100% and 150%.
    Headless,

    /// One SDR window paced by the parent compositor.
    Nested,

    /// Unscaled fixture output without vsync. Each dirty dispatch presents
    /// synchronously, so subsequent fixture input observes that exact frame.
    /// Client callbacks are still paced at the advertised refresh rate.
    Virtual { width: i32, height: i32 },
}

/// In-process fixture events. No Wayland or IPC request exposes these controls.
/// Key and button codes are evdev codes. Absolute positions are logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TestInput {
    Motion(f64, f64, u32),
    Relative(f64, f64, u64),
    Button(u32, bool, u32),
    CancelButton(u32, u32),
    Key(u32, bool, u32),

    /// Raw counts of the 40 counts/mm virtual pad, before clipping or scaling.
    Pad {
        time_us: u64,
        dx: f64,
        dy: f64,
    },

    Resize(i32, i32),
    Close,
    RemoveOutput(usize),
    Position {
        client: u64,
        surface: u32,
        x: i32,
        y: i32,
    },
}

/// Owned by the session thread. Dispatch once before sleeping and again after
/// readiness, a deadline or fixture input. Dropping it unregisters the sources.
pub struct Session {
    server: Server,
    state: State,
    renderer: PixmanRenderer,
    outputs: Vec<VirtualOutput>,
    nested: Option<Box<Nested>>,
    native: Option<Box<native::Native>>,
    gpu: Option<Box<gpu::Pipeline>>,
    next_frame: Instant,
    synchronous: bool,
    delayed_callbacks: bool,
}

struct State {
    display: DisplayHandle,
    compositor: CompositorState,
    shell: XdgShellState,
    objects: configure::ShellObjects,
    shm: ShmState,
    clipboard: DataDeviceState,
    seats: SeatState<Self>,
    seat: Seat<Self>,
    keyboard: KeyboardHandle<Self>,
    pointer: PointerHandle<Self>,
    pointer_origin: Option<Point<f64, Logical>>,
    pointer_inside: bool,
    keyboard_active: bool,
    host_modifiers: Option<SerializedMods>,
    cursor: CursorImageStatus,
    pad: Trackpad,
    binding: Box<dyn FnMut()>,
    binding_down: bool,
    trigger: Option<input::Trigger>,
    transfer: transfer::Transfer,
    native: bool,
    popup_grab: Option<PopupGrab<Self>>,
    space: Space<Window>,
    windows: Vec<(Window, Point<i32, Logical>)>,
    heads: Vec<Head>,
    popups: PopupManager,
    popup_order: u64,
    layers: Vec<scene::Layer>,
    buffers: buffer::Buffers,
    graphics: GraphicsConfig,
    #[cfg(feature = "test-input")]
    effect_time: Option<u32>,
    committed: bool,
    dirty: bool,
    started: Instant,
}

impl Session {
    /// Listen on a fresh socket in a private XDG_RUNTIME_DIR. The binding runs
    /// synchronously on this thread, once per F12 press, not on key release.
    pub fn bind(socket: &str, target: Target, binding: impl FnMut() + 'static) -> io::Result<Self> {
        Self::new(server::bind(socket)?, target, binding)
    }

    fn new(
        listener: ListeningSocket,
        target: Target,
        binding: impl FnMut() + 'static,
    ) -> io::Result<Self> {
        let mut session = Self::create(listener, "seat0", binding)?;
        let state = &mut session.state;
        session.outputs = match target {
            Target::Nested => {
                session.nested = Some(Box::new(Nested::connect(state)?));
                Vec::new()
            }
            Target::Headless => vec![
                state.virtual_output(0, 0, 1.0, 640, 480)?,
                state.virtual_output(1, 640, 1.5, 960, 720)?,
            ],
            Target::Virtual { width, height } => {
                let output = state.virtual_output(0, 0, 1.0, width, height)?;
                state
                    .pointer
                    .set_location((f64::from(width) / 2.0, f64::from(height) / 2.0).into());
                vec![output]
            }
        };
        session.synchronous = matches!(target, Target::Virtual { .. });
        Ok(session)
    }

    fn create(
        listener: ListeningSocket,
        seat: &str,
        binding: impl FnMut() + 'static,
    ) -> io::Result<Self> {
        let server = Server::new(listener)?;
        let state = State::new(server.display.handle(), seat, binding)?;
        Ok(Self {
            server,
            state,
            renderer: PixmanRenderer::new().map_err(io::Error::other)?,
            outputs: Vec::new(),
            nested: None,
            native: None,
            gpu: None,
            next_frame: Instant::now(),
            synchronous: false,
            delayed_callbacks: false,
        })
    }

    /// Wait for file descriptor readiness. Cancelling this wait leaves queued
    /// work intact. The driver races it with [`Self::deadline`] and shutdown.
    pub async fn ready(&self) -> io::Result<()> {
        poll_fn(|cx| self.poll_ready(cx)).await
    }

    /// Poll without retaining a borrow of the session between driver turns.
    pub fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        any_ready(
            [
                self.native.as_ref().map(|native| native.poll_ready(cx)),
                self.gpu.as_ref().map(|gpu| gpu.poll_ready(cx)),
                self.gpu.as_ref().map(|_| self.state.buffers.poll_ready(cx)),
                Some(self.server.poll_ready(cx)),
                self.nested
                    .as_ref()
                    .map(|nested| nested.host.poll_ready(cx)),
            ]
            .into_iter()
            .flatten(),
        )
    }

    /// Earliest pending frame. Idle outputs have no periodic wakeup.
    pub fn deadline(&self) -> Option<Instant> {
        if let Some(gpu) = &self.gpu {
            // KMS rejection can require an SDR repaint after this turn's
            // schedules were built, without leaving an outstanding flip.
            if gpu.export_ready() || (self.state.dirty && !self.state.heads.is_empty()) {
                return Some(Instant::now());
            }
            return gpu
                .deadline()
                .into_iter()
                .chain(self.state.buffers.deadline())
                .min();
        }
        ((self.state.dirty || self.delayed_callbacks) && !self.outputs.is_empty())
            .then_some(self.next_frame)
    }

    /// Process protocol requests and present due frames without blocking.
    /// Returns false when the display host has requested shutdown.
    pub fn dispatch(&mut self) -> io::Result<bool> {
        if let Some(native) = &mut self.native {
            native.dispatch(&mut self.state, &mut self.gpu)?;
        }
        self.server.dispatch(&mut self.state)?;
        if let Some(gpu) = &mut self.gpu {
            for surface in self.state.buffers.dispatch()? {
                self.state.applied(&surface);
            }
            gpu.dispatch(&mut self.state, self.native.as_deref_mut())?;
        } else if let Some(native) = &mut self.native {
            native.paint(&mut self.state, &mut self.renderer)?;
        }
        if self.gpu.is_some() || self.native.is_some() {
            self.server.display.flush_clients()?;
            return Ok(true);
        }
        if let Some(nested) = &mut self.nested
            && !nested.dispatch(&mut self.state)?
        {
            return Ok(false);
        }
        if self.state.dirty {
            self.state.refresh();
            if let Some(nested) = &mut self.nested {
                self.state.dirty = !nested.present(&mut self.state, &mut self.renderer)?;
            }
        }
        let now = Instant::now();
        let due = self.deadline().is_some_and(|time| time <= now);
        if self.state.dirty && (due || self.synchronous) {
            self.state.publish();
            for output in &mut self.outputs {
                self.state
                    .draw(&mut self.renderer, &output.head, &mut output.image)?;
            }
            self.state.dirty = false;
            self.delayed_callbacks =
                !due && (self.state.has_callbacks() || self.state.icon_callbacks());
        }
        if due {
            for output in &self.outputs {
                self.state.frame(&output.head);
            }
            self.delayed_callbacks = false;
            self.next_frame = now + REFRESH;
        }
        self.server.display.flush_clients()?;
        Ok(true)
    }

    /// Attach one end of a private socket pair to the conformance fixture.
    /// Its unique key disambiguates per-client Wayland protocol IDs.
    pub fn connect_test(&mut self, id: u64, server: UnixStream) -> io::Result<()> {
        self.server.connect(Some(id), server)
    }

    /// Apply one in-process fixture event. Dispatch before waiting again.
    pub fn input(&mut self, input: TestInput) {
        #[cfg(feature = "test-input")]
        if let Some(gpu) = &mut self.gpu {
            gpu.input(input);
        }
        let state = &mut self.state;
        match input {
            TestInput::Motion(x, y, time) => state.motion((x, y).into(), time),
            TestInput::Relative(dx, dy, time_us) => state.relative((dx, dy), (dx, dy), time_us),
            TestInput::Button(code, down, time) => state.button(code, down, time),
            TestInput::CancelButton(code, time) => state.cancel_button(code, time),
            TestInput::Key(code, down, time) => state.key(code, down, time),
            TestInput::Pad { time_us, dx, dy } => {
                let delta = state.pad.motion(time_us, dx, dy);
                state.relative(delta, (dx, dy), time_us);
            }
            TestInput::Resize(w, h) => state.resize(w, h),
            TestInput::Close => state.close(),
            TestInput::RemoveOutput(id) => {
                #[cfg(feature = "test-input")]
                if self.native.is_none()
                    && let Some(gpu) = &mut self.gpu
                {
                    gpu.remove(id);
                    state.remove_output(id);
                    return;
                }
                if let Some(index) = self.outputs.iter().position(|output| output.id == id) {
                    self.outputs.remove(index);
                    state.remove_output(id);
                }
            }
            TestInput::Position {
                client,
                surface,
                x,
                y,
            } => state.position(client, surface, (x, y).into()),
        }
    }
}

impl State {
    fn new(
        display: DisplayHandle,
        name: &str,
        binding: impl FnMut() + 'static,
    ) -> io::Result<Self> {
        let mut seats = SeatState::new();
        let mut seat = seats.new_wl_seat(&display, name);
        let keyboard = seat
            .add_keyboard(Default::default(), 400, 25)
            .map_err(io::Error::other)?;
        let pointer = seat.add_pointer();
        pointer.set_location((32.0, 32.0).into());
        RelativePointerManagerState::new::<Self>(&display);
        PointerConstraintsState::new::<Self>(&display);
        FractionalScaleManagerState::new::<Self>(&display);
        ViewporterState::new::<Self>(&display);
        OutputManagerState::new_with_xdg_output::<Self>(&display);
        Ok(Self {
            compositor: CompositorState::new_v6::<Self>(&display),
            shell: XdgShellState::new_with_capabilities::<Self>(&display, []),
            objects: configure::ShellObjects::default(),
            shm: ShmState::new::<Self>(&display, []),
            clipboard: DataDeviceState::new::<Self>(&display),
            display,
            seats,
            seat,
            keyboard,
            pointer,
            pointer_origin: None,
            pointer_inside: true,
            keyboard_active: true,
            host_modifiers: None,
            cursor: CursorImageStatus::default_named(),
            pad: Trackpad::new(40.0).expect("valid virtual pad resolution"),
            binding: Box::new(binding),
            binding_down: false,
            trigger: None,
            transfer: transfer::Transfer::default(),
            native: false,
            popup_grab: None,
            space: Space::default(),
            windows: Vec::new(),
            heads: Vec::new(),
            popups: PopupManager::default(),
            popup_order: 0,
            layers: Vec::new(),
            buffers: buffer::Buffers::default(),
            graphics: GraphicsConfig::default(),
            #[cfg(feature = "test-input")]
            effect_time: None,
            committed: false,
            dirty: true,
            started: Instant::now(),
        })
    }

    fn time(&self) -> u32 {
        self.started.elapsed().as_millis() as u32
    }
}
