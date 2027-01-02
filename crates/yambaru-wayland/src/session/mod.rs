use std::future::poll_fn;
use std::io;
use std::os::unix::net::UnixStream;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

pub use cast::{Picked, Screenshot};
#[cfg(feature = "test-input")]
pub use gpu::FrameMetrics;
pub use gpu::{Export, ExportPermit};
pub use graphics::{GraphicsConfig, OutputConfig, OutputRotation, VrrMode, WindowConfig};
use host::Nested;
pub use native::{DirectReason, FrameCost, FrameTiming, NativeOutput, NativeStatus};
use render::{Head, VirtualOutput};
use server::Server;
use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::desktop::{PopupGrab, PopupManager, Space, Window};
use smithay::input::keyboard::{KeyboardHandle, SerializedMods};
use smithay::input::pointer::{CursorImageStatus, PointerHandle};
use smithay::input::{Seat, SeatState};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::{DisplayHandle, ListeningSocket};
use smithay::utils::{Logical, Point};
use smithay::wayland::compositor::CompositorState;
use smithay::wayland::fractional_scale::FractionalScaleManagerState;
use smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitState;
use smithay::wayland::output::OutputManagerState;
use smithay::wayland::relative_pointer::RelativePointerManagerState;
use smithay::wayland::shell::xdg::XdgShellState;
use smithay::wayland::shell::xdg::decoration::XdgDecorationState;
use smithay::wayland::shm::ShmState;
use smithay::wayland::viewporter::ViewporterState;
pub use transfer::GrabOwner;
pub use virtual_display::VirtualDisplay;
pub use workspaces::{
    Announcement, AppearanceRules, Background, Feedback, InitialPlacement, OverviewCorners,
    PlacementEffect, PlacementOutput, PlacementRules, PlacementWorkspace, SceneProfile,
    WorkspaceGroups, WorkspaceMode, WorkspaceStatus,
};

use crate::Trackpad;

mod app;
mod buffer;
mod cast;
mod color;
mod configure;
mod decoration;
#[cfg(feature = "test-input")]
mod fixture;
mod gpu;
mod graphics;
mod host;
mod idle;
mod ime;
mod input;
pub mod keyboard;
mod layer;
mod lease;
mod lock;
mod mirror;
mod native;
mod presentation;
mod projected;
mod render;
mod scene;
mod selection;
mod server;
mod shell;
mod subsurface;
mod tearing;
mod transfer;
mod virtual_display;
mod workspaces;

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

    /// A single isolated desktop paced at its advertised refresh rate.
    Private(VirtualDisplay),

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

    #[cfg(feature = "test-input")]
    fixture_primary: Option<fixture::Primary>,
}

struct State {
    display: DisplayHandle,
    compositor: CompositorState,
    shell: XdgShellState,
    objects: configure::ShellObjects,
    shm: ShmState,
    selections: selection::Selections,
    idle: idle::Idle,
    layer: layer::Layers,
    workspace_lists: workspaces::Lists,
    lock: lock::Lock,
    leases: lease::Leases,
    mirrors: mirror::Mirrors,
    cast: cast::Cast,
    seats: SeatState<Self>,
    seat: Seat<Self>,
    keyboard: KeyboardHandle<Self>,
    keys: input::Keys,
    assistance: input::Assistance,
    shortcuts: Option<KeyboardShortcutsInhibitState>,
    ime: Option<ime::Ime>,
    pointer: PointerHandle<Self>,
    touch: Option<input::Contacts>,
    tablets: input::Tablets,
    scroll: input::Scroll,
    pointer_origin: Option<Point<f64, Logical>>,
    pointer_inside: bool,
    constraints: input::Constraints,
    keyboard_active: bool,
    disconnected_focus: Option<WlSurface>,
    host_modifiers: Option<SerializedMods>,
    cursor: CursorImageStatus,
    pad: Trackpad,
    binding: Box<dyn FnMut()>,
    binding_down: bool,
    trigger: Option<input::Trigger>,
    transfer: transfer::Transfer,
    native: bool,
    virtual_display: Option<VirtualDisplay>,
    popup_grab: Option<PopupGrab<Self>>,
    space: Space<Window>,
    windows: Vec<(Window, Point<i32, Logical>)>,
    workspaces: Option<Box<workspaces::Workspaces>>,
    heads: Vec<Head>,
    retired: render::Retired,
    popups: PopupManager,
    popup_order: u64,
    layers: Vec<scene::Layer>,
    buffers: buffer::Buffers,
    graphics: GraphicsConfig,
    privacy_revision: u64,
    export_watch: gpu::ExportWatch,
    window_hook: Option<yambaru_render::effects::WindowProgram>,
    #[cfg(feature = "test-input")]
    effect_time: Option<u32>,
    dirty: bool,
    // New pixels at unchanged geometry cannot supersede a prepared pose.
    repaint: bool,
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
                state.keys.host = true;
                session.nested = Some(Box::new(Nested::connect(state)?));
                Vec::new()
            }
            Target::Headless => vec![state.headless_output(0)?, state.headless_output(1)?],
            Target::Private(display) => {
                state.virtual_display = Some(display);
                state.enable_desktop()?;
                let output = state.virtual_output_mode(0, 0, 1.0, display.mode())?;
                state.connect_workspace(0, &output.head, &output.head.name())?;
                vec![output]
            }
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
            #[cfg(feature = "test-input")]
            fixture_primary: None,
        })
    }

    /// Install a validated seat profile. Held routes keep their original
    /// actions. A nested seat always follows its host's keymap instead.
    pub fn install_keyboard(&mut self, profile: keyboard::Prepared) {
        if self.nested.is_none() {
            self.state.install_keyboard(profile);
        }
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
                Some(self.state.assistance.poll_ready(cx)),
                self.nested
                    .as_ref()
                    .map(|nested| nested.host.poll_ready(cx)),
            ]
            .into_iter()
            .flatten(),
        )
    }

    /// Earliest frame, seat action, idle timeout, output retirement or cast.
    /// Retired globals still expire under lock and without active heads.
    pub fn deadline(&self) -> Option<Instant> {
        let timers = self
            .desktop_deadline()
            .into_iter()
            .chain(self.state.idle_deadline())
            .chain(self.state.assistance.deadline())
            .chain(self.native.as_deref().and_then(native::Native::deadline))
            .chain(self.state.retired.deadline())
            .chain(self.state.direct_launch_deadline())
            .chain(self.state.cast_deadline());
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
                .chain(timers)
                .min();
        }
        self.paint_deadline().into_iter().chain(timers).min()
    }

    fn pending_shortcut(&self) -> Option<Instant> {
        let due = if self.state.command_ready() {
            self.state.started
        } else {
            self.state.corner_deadline()?
        };
        self.native
            .as_deref()
            .is_none_or(|native| native.drained_input().is_some())
            .then_some(due)
    }

    fn desktop_deadline(&self) -> Option<Instant> {
        if self.state.locked() {
            return None;
        }
        self.state
            .keyboard_deadline()
            .into_iter()
            .chain(self.state.release_deadline().filter(|_| {
                self.native
                    .as_deref()
                    .and_then(native::Native::drained_input)
                    .is_some()
            }))
            .chain(
                self.state
                    .drag_deadline()
                    .filter(|_| !self.state.heads.is_empty()),
            )
            .chain(self.pending_shortcut())
            .chain(self.state.background_deadline())
            .min()
    }

    fn paint_deadline(&self) -> Option<Instant> {
        if let Some(native) = &self.native {
            return native.paint_deadline(&self.state);
        }
        if self.outputs.is_empty() {
            return None;
        }
        if self.state.covering() {
            return self.layout_deadline();
        }
        self.layout_deadline()
            .into_iter()
            .chain(
                self.outputs
                    .iter()
                    .filter_map(|head| self.state.virtual_deadline(head.id)),
            )
            .min()
            .map(|due| {
                if self.state.virtual_display.is_some() {
                    due.max(self.next_frame)
                } else {
                    due
                }
            })
    }

    fn layout_deadline(&self) -> Option<Instant> {
        if !self.state.dirty && (!self.delayed_callbacks || self.state.locked()) {
            return None;
        }
        let ready = if self.state.scene_manual() {
            self.state.started
        } else {
            self.next_frame
        };
        Some(
            self.state
                .workspace_barrier()
                .map_or(ready, |cap| ready.max(cap)),
        )
    }

    /// Process protocol requests and present due frames without blocking.
    /// Returns false when the display host has requested shutdown.
    pub fn dispatch(&mut self) -> io::Result<bool> {
        if let Some(native) = &mut self.native {
            native.dispatch(&mut self.state, &mut self.gpu)?;
        }
        self.server.dispatch(&mut self.state)?;
        self.state.retire_direct_launches(Instant::now);
        self.state.sync_cast();
        if !self.state.locked() {
            self.dispatch_desktop();
        }
        if let Some(gpu) = &mut self.gpu {
            gpu.publish(&mut self.state, self.native.as_deref())?;
        }
        if let Some(native) = &mut self.native {
            native.sync_outputs(&mut self.state, self.gpu.as_deref_mut())?;
            // A same-turn screenshot must not turn a previous direct image
            // into the composition that verifies a new signal.
            self.sync_screenshot();
        }
        if let Some(gpu) = &mut self.gpu {
            gpu.dispatch(&mut self.state, self.native.as_deref_mut())?;
        } else if let Some(native) = &mut self.native {
            native.paint(&mut self.state, &mut self.renderer)?;
        }
        if let Some(native) = &mut self.native {
            native.suspend_if_revoked(&mut self.state, self.gpu.as_deref_mut());
        }
        if self.gpu.is_some() || self.native.is_some() {
            return self.finish_dispatch();
        }
        if let Some(nested) = &mut self.nested
            && !nested.dispatch(&mut self.state)?
        {
            return Ok(false);
        }
        if self.state.workspaces.is_some() {
            self.state.prepare_workspaces()?;
        } else if self.state.dirty {
            self.state.refresh();
            if let Some(nested) = &mut self.nested {
                self.state.dirty = !nested.present(&mut self.state, &mut self.renderer)?;
            }
        }
        self.dispatch_virtual(Instant::now())
    }

    fn dispatch_virtual(&mut self, now: Instant) -> io::Result<bool> {
        let due = self.paint_deadline().is_some_and(|time| time <= now);
        if self.state.workspaces.is_some() {
            // A virtual desktop waiting for configure acknowledgements
            // must keep its last presented tiles. Publishing ordinary
            // Space coordinates here would replace their input regions.
            if due {
                // Applying focus on a confirmed frame may dirty a later
                // activation configure. Never consume that change as part of
                // the old frame.
                let all = self.layout_deadline().is_some_and(|at| at <= now);
                if all {
                    self.state.dirty = false;
                }
                self.present_workspace_heads(all, now)?;
                // A late draw must not make the next callback immediately
                // eligible. Both layout and animation consume the same slot.
                if let Some(display) = self.state.virtual_display {
                    self.next_frame = Instant::now().max(now) + display.interval();
                } else if all {
                    self.next_frame = now + REFRESH;
                }
            }
            return self.finish_dispatch();
        }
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
        self.finish_dispatch()
    }

    fn dispatch_desktop(&mut self) {
        self.state.sync_layer_input();
        if !self.state.layer_focused() {
            self.state.restore_disconnected_focus();
        }
        self.state.sync_seat();
        let now = Instant::now();
        self.state.tick_drag(now);
        if self.state.release_deadline().is_some_and(|due| due <= now)
            && let Some(input) = self
                .native
                .as_deref()
                .and_then(native::Native::drained_input)
        {
            self.state
                .settle_releases(now, false, |release| input.live(release));
        }
        if self
            .state
            .keyboard_deadline()
            .is_some_and(|deadline| deadline <= now)
        {
            self.state.tick_keyboard(now);
        }
        // A native batch owns the next wake until input drains. Never open a
        // corner or issue a mode command in front of an unread seat reset.
        if self.pending_shortcut().is_some() {
            if self.state.command_ready() {
                self.state.settle_command();
            } else {
                self.state.tick_corner(now);
            }
        }
    }

    fn finish_dispatch(&mut self) -> io::Result<bool> {
        // Resolve the entire topology and presentation batch before sampling
        // inhibitors. An expiring lock must precede any background callbacks.
        self.state.sync_lock();
        self.state.sync_constraint();
        let now = Instant::now();
        self.state.retired.expire(&self.state.display, now);
        if self.state.dispatch_idle(now) {
            self.state.request_lock();
        }
        if let Some(native) = &mut self.native {
            native.reset_lock_input(&mut self.state);
        }
        self.dispatch_standby(now);
        // A flip can finish before a stop or an idle lock in the same turn.
        // Deliver only after those decisions, even when no repaint was due.
        self.state.sync_cast();
        self.dispatch_cast()?;
        if !self.state.mirrors.is_empty()
            && let Some(native) = &mut self.native
        {
            native.paint_mirrors(&mut self.state, self.gpu.as_deref_mut())?;
            native.suspend_if_revoked(&mut self.state, self.gpu.as_deref_mut());
        }
        if !self.state.locked() {
            self.state.pace_background();
        }
        self.state.sync_data_control();
        self.state.sync_absolute();
        if self.state.assistance.armed() {
            let drained = self
                .native
                .as_ref()
                .is_none_or(|native| native.drained_input().is_some());
            self.state.dispatch_assistance(drained);
        }
        self.state.publish_workspace_lists();
        // Expiry, admission and retirement can all drop a final primary
        // read after buffer dispatch, including the last source of a wake.
        self.state.buffers.check_releases()?;
        // Even an idle lock or a revoked flip late in this turn must win
        // over any client asking for a new lease in the same batch.
        if self.state.graphics.drm_lease
            && let Some(native) = &mut self.native
        {
            native.sync_leases(&mut self.state)?;
            native.suspend_if_revoked(&mut self.state, self.gpu.as_deref_mut());
        }
        self.server.flush(&mut self.state)?;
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
        state.revoke_assistance();
        match input {
            TestInput::Motion(x, y, time) => state.motion((x, y).into(), time),
            TestInput::Relative(dx, dy, time_us) => state.relative((dx, dy), (dx, dy), time_us),
            TestInput::Button(code, down, time) => state.button(0, code, down, time),
            TestInput::CancelButton(code, time) => state.cancel_button(code, time),
            TestInput::Key(code, down, time) if self.nested.is_some() => {
                state.key(code, down, time)
            }
            TestInput::Key(code, down, time) => state.native_key(0, code, down, time, false, None),
            TestInput::Pad { time_us, dx, dy } => {
                let delta = state.pad.motion(time_us, dx, dy);
                state.relative(delta, (dx, dy), time_us);
            }
            TestInput::Resize(w, h) => state.resize(w, h),
            TestInput::Close => state.close(),
            TestInput::RemoveOutput(id) => {
                if state.virtual_display.is_some() {
                    return;
                }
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
        tearing::install(&display);
        RelativePointerManagerState::new::<Self>(&display);
        let constraints = input::Constraints::new(&display);
        let tablets = input::Tablets::new(&display);
        FractionalScaleManagerState::new::<Self>(&display);
        ViewporterState::new::<Self>(&display);
        OutputManagerState::new_with_xdg_output::<Self>(&display);
        XdgDecorationState::new::<Self>(&display);
        let mut state = Self {
            compositor: CompositorState::new_v6::<Self>(&display),
            shell: XdgShellState::new_with_capabilities::<Self>(&display, []),
            objects: configure::ShellObjects::default(),
            shm: ShmState::new::<Self>(&display, []),
            selections: selection::Selections::new(&display),
            idle: idle::Idle::default(),
            layer: layer::Layers::new(&display),
            workspace_lists: workspaces::Lists::new(&display),
            lock: lock::Lock::new(&display),
            leases: lease::Leases::default(),
            mirrors: mirror::Mirrors::default(),
            cast: cast::Cast::default(),
            display,
            seats,
            seat,
            keyboard,
            keys: input::Keys::default(),
            assistance: input::Assistance::default(),
            shortcuts: None,
            ime: None,
            pointer,
            touch: None,
            tablets,
            scroll: input::Scroll::default(),
            pointer_origin: None,
            pointer_inside: true,
            constraints,
            keyboard_active: true,
            disconnected_focus: None,
            host_modifiers: None,
            cursor: CursorImageStatus::default_named(),
            pad: Trackpad::new(40.0).expect("valid virtual pad resolution"),
            binding: Box::new(binding),
            binding_down: false,
            trigger: None,
            transfer: transfer::Transfer::default(),
            native: false,
            virtual_display: None,
            popup_grab: None,
            space: Space::default(),
            windows: Vec::new(),
            workspaces: None,
            heads: Vec::new(),
            retired: render::Retired::default(),
            popups: PopupManager::default(),
            popup_order: 0,
            layers: Vec::new(),
            buffers: buffer::Buffers::default(),
            graphics: GraphicsConfig::default(),
            privacy_revision: 0,
            export_watch: gpu::ExportWatch::default(),
            window_hook: None,
            #[cfg(feature = "test-input")]
            effect_time: None,
            dirty: true,
            repaint: false,
            started: Instant::now(),
        };
        state.init_keyboard();
        Ok(state)
    }

    // Focus callbacks can run under the keyboard lock. Reconcile the text
    // target first, after the complete seat or protocol transition unwinds.
    fn sync_seat(&mut self) {
        if self.locked() {
            return;
        }
        self.sync_ime();
        self.sync_selection_focus();
        self.sync_ime_output();
        self.sync_keyboard();
    }

    fn time(&self) -> u32 {
        self.started.elapsed().as_millis() as u32
    }
}
