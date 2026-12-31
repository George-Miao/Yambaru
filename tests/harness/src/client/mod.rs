use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::backend::WaylandError;
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_display, wl_output, wl_region, wl_registry, wl_shm,
    wl_shm_pool, wl_subcompositor, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1, wp_fractional_scale_v1,
};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

mod activation;
mod children;
mod decoration;
mod dialog;
pub mod ime;
mod seat;
mod tablet;

pub use tablet::TabletEvent;

const SYNC_TIMEOUT: Duration = Duration::from_secs(5);

/// One toplevel on its own connection. Drive this blocking fixture outside the
/// session thread.
#[derive(Debug)]
pub struct XdgClient {
    connection: Connection,
    queue: EventQueue<Window>,
    window: Window,
    compositor: wl_compositor::WlCompositor,
    wm: xdg_wm_base::XdgWmBase,
    shm: wl_shm::WlShm,
    surface: wl_surface::WlSurface,
    xdg: xdg_surface::XdgSurface,
    toplevel: xdg_toplevel::XdgToplevel,
    buffer_id: u64,
}

#[derive(Clone, Copy, Debug, Default)]
struct Toplevel {
    width: i32,
    height: i32,
    maximized: bool,
    fullscreen: bool,
}

#[derive(Debug, Default)]
struct Window {
    compositor: Option<wl_compositor::WlCompositor>,
    wm: Option<xdg_wm_base::XdgWmBase>,
    shm: Option<wl_shm::WlShm>,
    scale: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    seat: seat::Seat,
    tablet: tablet::State,
    children: children::Children,
    activation: Option<XdgActivationV1>,
    decoration: decoration::Decoration,
    dialogs: dialog::Dialogs,
    ime: ime::State,
    synced: bool,
    proposed: Toplevel,
    configured_state: Toplevel,
    pending: Option<u32>,
    configured: bool,
    outputs: BTreeMap<u32, OutputInfo>,
    heads: BTreeMap<u32, wl_output::WlOutput>,
    events: Vec<ClientEvent>,
}

/// Raw wl_output reports. These do not establish a surface's position or
/// visibility.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct OutputInfo {
    pub mode: Option<(i32, i32)>,
    pub refresh_mhz: Option<i32>,
    pub scale: Option<i32>,
    pub transform: Option<wl_output::Transform>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Surface {
    Toplevel,
    Popup,
    ChildA,
    ChildB,
    Dialog(u64),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ClientEvent {
    Configure {
        serial: u32,
        width: i32,
        height: i32,
    },
    PopupConfigured {
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    },
    Close,
    Released(u64),
    Frame(u64),
    OutputScale(u32, i32),
    EnteredOutput(u32),
    LeftOutput(u32),
    GlobalRemoved(u32),
    PreferredScale(u32),
    Keymap,
    EnterKey(u32),
    RepeatInfo {
        rate: i32,
        delay: i32,
    },
    Modifiers {
        serial: u32,
        depressed: u32,
        latched: u32,
        locked: u32,
        group: u32,
    },
    ShortcutsInhibited(bool),
    KeyboardFocus(bool),
    Tablet(TabletEvent),
    TouchCapability(bool),
    TouchDown {
        serial: u32,
        time: u32,
        surface: Surface,
        id: i32,
        x: f64,
        y: f64,
    },
    TouchMotion {
        time: u32,
        id: i32,
        x: f64,
        y: f64,
    },
    TouchUp {
        serial: u32,
        time: u32,
        id: i32,
    },
    TouchFrame,
    TouchCancel,
    PointerFocus(Option<Surface>),
    /// Surface-local coordinates immediately following a pointer focus gain.
    PointerEnter {
        x: f64,
        y: f64,
    },
    Button {
        serial: u32,
        time: u32,
        button: u32,
        pressed: bool,
    },
    Key {
        serial: u32,
        time: u32,
        key: u32,
        pressed: bool,
    },
    VerticalAxis {
        time: u32,
        value: f64,
    },
    VerticalStop(u32),
    HorizontalAxis {
        time: u32,
        value: f64,
    },
    HorizontalStop(u32),
    AxisSource(wayland_client::protocol::wl_pointer::AxisSource),
    AxisRelativeDirection {
        axis: wayland_client::protocol::wl_pointer::Axis,
        direction: wayland_client::protocol::wl_pointer::AxisRelativeDirection,
    },
    AxisValue120 {
        axis: wayland_client::protocol::wl_pointer::Axis,
        value120: i32,
    },
    AxisFrame,
    Locked(bool),
    Confined(bool),
    Motion {
        x: f64,
        y: f64,
    },
    Relative {
        time_us: u64,
        delta: (f64, f64),
        unaccelerated: (f64, f64),
    },
}

impl XdgClient {
    /// Discover globals on an explicit test socket and request the initial
    /// configure.
    pub fn connect(socket: &Path, title: &str) -> io::Result<Self> {
        Self::create(socket, title)?.initial_commit()
    }

    fn initial_commit(self) -> io::Result<Self> {
        self.surface.commit();
        self.queue.flush().map_err(io::Error::other)?;
        Ok(self)
    }

    /// Deliberately violate the initial XDG handshake on a disposable
    /// connection. Return the server's offending interface and error code, not
    /// an I/O failure.
    pub fn initial_buffer_error(socket: &Path) -> io::Result<(String, u32)> {
        let mut client = Self::create(socket, "unconfigured")?;
        let buffer = client.buffer(16, 16)?;
        buffer.commit(&client.surface, &client.queue.handle());
        let result = client.roundtrip().map(|_| ());
        if let Some(error) = client.connection.protocol_error() {
            return Ok((error.object_interface, error.code));
        }
        result?;
        Err(io::Error::other(
            "compositor accepted an unconfigured buffer",
        ))
    }

    fn create(socket: &Path, title: &str) -> io::Result<Self> {
        // Fit set_title in a 4096-byte message including header, string length
        // and NUL.
        if title.len() > 4096 - 8 - 4 - 1 || title.contains('\0') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "XDG title must be at most 4083 bytes and contain no NUL",
            ));
        }
        let connection =
            Connection::from_socket(UnixStream::connect(socket)?).map_err(io::Error::other)?;
        let display = connection.display();
        let mut queue = connection.new_event_queue::<Window>();
        let qh = queue.handle();
        display.get_registry(&qh, ());
        let mut window = Window::default();
        window.sync(&display, &mut queue)?;
        let Some(compositor) = window.compositor.take() else {
            return Err(io::Error::other("missing wl_compositor"));
        };
        let Some(wm) = window.wm.take() else {
            return Err(io::Error::other("missing xdg_wm_base"));
        };
        let Some(shm) = window.shm.take() else {
            return Err(io::Error::other("missing wl_shm"));
        };
        let surface = compositor.create_surface(&qh, Surface::Toplevel);
        if let Some(scale) = window.scale.take() {
            scale.get_fractional_scale(&surface, &qh, ());
        }
        let xdg = wm.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg.get_toplevel(&qh, ());
        toplevel.set_title(title.to_owned());
        let mut client = Self {
            connection,
            queue,
            window,
            compositor,
            wm,
            shm,
            surface,
            xdg,
            toplevel,
            buffer_id: 0,
        };
        client.window.tablet.initial_seat = client.bind_tablet_seat();
        Ok(client)
    }

    pub fn outputs(&self) -> &BTreeMap<u32, OutputInfo> {
        &self.window.outputs
    }

    pub fn maximize(&self, enabled: bool) -> io::Result<()> {
        if enabled {
            self.toplevel.set_maximized();
        } else {
            self.toplevel.unset_maximized();
        }
        self.connection.flush().map_err(io::Error::other)
    }

    /// Request fullscreen on a specific advertised output, or leave fullscreen.
    pub fn fullscreen(&self, output: Option<u32>) -> io::Result<()> {
        if let Some(name) = output {
            let head =
                self.window.heads.get(&name).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "unbound wl_output")
                })?;
            self.toplevel.set_fullscreen(Some(head));
        } else {
            self.toplevel.unset_fullscreen();
        }
        self.connection.flush().map_err(io::Error::other)
    }

    pub fn maximized(&self) -> bool {
        self.window.configured_state.maximized
    }

    pub fn fullscreen_configured(&self) -> bool {
        self.window.configured_state.fullscreen
    }

    /// Serial the next call to `ack_configure` would acknowledge.
    pub fn pending_configure(&self) -> Option<u32> {
        self.window.pending
    }

    /// Acknowledge the newest configure before attaching a caller-owned buffer.
    pub fn ack_configure(&mut self) -> bool {
        let Some(serial) = self.window.pending.take() else {
            return false;
        };
        self.xdg.ack_configure(serial);
        self.window.configured = true;
        true
    }

    /// Bind additional protocols on this client's connection using their own
    /// event queue.
    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    pub fn surface(&self) -> &wl_surface::WlSurface {
        &self.surface
    }

    /// Create an empty region on this window's connection.
    pub fn region(&self) -> wl_region::WlRegion {
        self.compositor.create_region(&self.queue.handle(), ())
    }

    /// Queue an application identity for the next toplevel commit.
    pub fn set_app_id(&self, id: &str) {
        self.toplevel.set_app_id(id.to_owned());
    }

    /// Borrow the shell and parent role for another toplevel on this
    /// connection.
    pub fn shell(&self) -> (&xdg_wm_base::XdgWmBase, &xdg_toplevel::XdgToplevel) {
        (&self.wm, &self.toplevel)
    }

    /// Dispatch only this window's queued events, without waiting for input.
    /// Use after reading the socket shared with an extension queue.
    pub fn dispatch_pending(&mut self) -> io::Result<&[ClientEvent]> {
        self.window.events.clear();
        self.window.dispatch_pending(&mut self.queue)?;
        Ok(&self.window.events)
    }

    /// Wait for one batch of client events without acknowledging any configure.
    /// Reuse the same deadline across batches to bound the entire wait.
    pub fn dispatch_until(&mut self, deadline: Instant) -> io::Result<&[ClientEvent]> {
        self.window.events.clear();
        self.window.dispatch(&mut self.queue, deadline, |window| {
            !window.events.is_empty()
        })?;
        Ok(&self.window.events)
    }

    /// Collect server events without acknowledging any configure. Blocks
    /// through a display sync.
    pub fn roundtrip(&mut self) -> io::Result<&[ClientEvent]> {
        self.window
            .sync(&self.connection.display(), &mut self.queue)?;
        Ok(&self.window.events)
    }

    /// Request a frame on the mapped surface without replacing its buffer.
    /// The callback reports `Frame(0)`, distinct from nonzero buffer IDs.
    pub fn request_frame(&self) -> io::Result<()> {
        self.surface.frame(&self.queue.handle(), Some(0));
        self.surface.commit();
        self.queue.flush().map_err(io::Error::other)
    }

    /// Acknowledge the newest configure and commit a fresh black XRGB buffer.
    /// Returns its release ID. Reject pre-configure commits and invalid SHM
    /// dimensions.
    pub fn commit(&mut self, width: i32, height: i32) -> io::Result<u64> {
        if !self.window.configured && self.window.pending.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "missing initial configure",
            ));
        }
        let buffer = self.buffer(width, height)?;
        self.ack_configure();
        self.attach(buffer)
    }

    /// Attach a solid XRGB frame for the last acknowledged configure. A newer
    /// configure can already be queued without being acknowledged by this
    /// commit.
    pub fn commit_acked(&mut self, width: i32, height: i32, rgb: [u8; 3]) -> io::Result<u64> {
        if !self.window.configured {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "no acknowledged configure",
            ));
        }
        let buffer = self.solid(width, height, rgb)?;
        self.attach(buffer)
    }

    fn attach(&mut self, buffer: Buffer) -> io::Result<u64> {
        buffer.commit(&self.surface, &self.queue.handle());
        self.queue.flush().map_err(io::Error::other)?;
        Ok(buffer.id)
    }

    /// Create a black XRGB buffer for tests that need to order attach and
    /// commit separately around other requests.
    pub fn shm_buffer(&mut self, width: i32, height: i32) -> io::Result<wl_buffer::WlBuffer> {
        Ok(self.buffer(width, height)?.buffer)
    }

    fn buffer(&mut self, width: i32, height: i32) -> io::Result<Buffer> {
        self.solid(width, height, [0; 3])
    }

    fn solid(&mut self, width: i32, height: i32, rgb: [u8; 3]) -> io::Result<Buffer> {
        Buffer::solid(
            &self.shm,
            &self.queue.handle(),
            &mut self.buffer_id,
            width,
            height,
            rgb,
        )
    }

    /// Destroy the role before the surface, collecting final releases through a
    /// display sync.
    pub fn close(mut self) -> io::Result<Vec<ClientEvent>> {
        self.window.children.destroy();
        self.window.dialogs.destroy();
        self.destroy_decoration();
        self.toplevel.destroy();
        self.xdg.destroy();
        self.surface.destroy();
        self.roundtrip()?;
        Ok(self.window.events)
    }
}

#[derive(Debug)]
struct Buffer {
    id: u64,
    buffer: wl_buffer::WlBuffer,
    width: i32,
    height: i32,
}

impl Buffer {
    fn solid(
        shm: &wl_shm::WlShm,
        qh: &QueueHandle<Window>,
        id: &mut u64,
        width: i32,
        height: i32,
        rgb: [u8; 3],
    ) -> io::Result<Self> {
        let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "invalid SHM size");
        if width <= 0 || height <= 0 {
            return Err(invalid());
        }
        let stride = width.checked_mul(4).ok_or_else(invalid)?;
        let size = stride.checked_mul(height).ok_or_else(invalid)?;
        let mut file = File::from(memfd_create("yambaru-shm", MemfdFlags::CLOEXEC)?);
        file.set_len(size as u64)?;
        if rgb != [0; 3] {
            let [r, g, b] = rgb;
            let pixel = u32::from_be_bytes([0, r, g, b]).to_ne_bytes();
            let row = pixel.repeat(width as usize);
            for _ in 0..height {
                file.write_all(&row)?;
            }
        }
        let pool = shm.create_pool(file.as_fd(), size, qh, ());
        *id += 1;
        let buffer =
            pool.create_buffer(0, width, height, stride, wl_shm::Format::Xrgb8888, qh, *id);
        pool.destroy();
        Ok(Self {
            id: *id,
            buffer,
            width,
            height,
        })
    }

    fn commit(&self, surface: &wl_surface::WlSurface, qh: &QueueHandle<Window>) {
        surface.attach(Some(&self.buffer), 0, 0);
        surface.damage(0, 0, self.width, self.height);
        surface.frame(qh, Some(self.id));
        surface.commit();
    }
}

impl Window {
    fn sync(
        &mut self,
        display: &wl_display::WlDisplay,
        queue: &mut EventQueue<Self>,
    ) -> io::Result<()> {
        self.synced = false;
        self.events.clear();
        display.sync(&queue.handle(), None);
        self.dispatch(queue, Instant::now() + SYNC_TIMEOUT, |window| window.synced)
    }

    fn dispatch_pending(&mut self, queue: &mut EventQueue<Self>) -> io::Result<()> {
        queue.dispatch_pending(self).map_err(io::Error::other)?;
        queue.flush().map_err(io::Error::other)
    }

    fn dispatch(
        &mut self,
        queue: &mut EventQueue<Self>,
        deadline: Instant,
        ready: impl Fn(&Self) -> bool,
    ) -> io::Result<()> {
        loop {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(io::ErrorKind::TimedOut.into());
            };
            self.dispatch_pending(queue)?;
            if ready(self) {
                return Ok(());
            }
            let Some(guard) = queue.prepare_read() else {
                continue;
            };
            let mut socket = [PollFd::from_borrowed_fd(
                guard.connection_fd(),
                PollFlags::IN,
            )];
            let timeout = Timespec::try_from(remaining).map_err(io::Error::other)?;
            match poll(&mut socket, Some(&timeout)) {
                Ok(0) => return Err(io::ErrorKind::TimedOut.into()),
                Err(rustix::io::Errno::INTR) => continue,
                Err(error) => return Err(error.into()),
                Ok(_) => {}
            }
            match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(io::Error::other(error)),
            }
        }
    }
}

delegate_noop!(Window: wl_compositor::WlCompositor);
delegate_noop!(Window: wl_region::WlRegion);
delegate_noop!(Window: ignore wl_shm::WlShm);
delegate_noop!(Window: wl_shm_pool::WlShmPool);
delegate_noop!(Window: wl_subcompositor::WlSubcompositor);
delegate_noop!(Window: wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1);

impl Dispatch<wl_registry::WlRegistry, ()> for Window {
    fn event(
        window: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => match interface.as_str() {
                "wl_compositor" => {
                    window.compositor = Some(registry.bind(name, version.min(4), qh, ()));
                }
                "wl_shm" => window.shm = Some(registry.bind(name, 1, qh, ())),
                "wl_subcompositor" => {
                    window.children.subcompositor = Some(registry.bind(name, 1, qh, ()));
                }
                "xdg_wm_base" => window.wm = Some(registry.bind(name, 1, qh, ())),
                "xdg_activation_v1" => window.activation = Some(registry.bind(name, 1, qh, ())),
                "xdg_wm_dialog_v1" => window.dialogs.manager = Some(registry.bind(name, 1, qh, ())),
                "zxdg_decoration_manager_v1" => {
                    window.decoration.manager = Some(registry.bind(name, 1, qh, ()));
                }
                "zwp_text_input_manager_v3" => {
                    window.ime.editor = Some(registry.bind(name, 1, qh, ()))
                }
                "zwp_input_method_manager_v2" => {
                    window.ime.advertised = true;
                    if window.ime.private {
                        window.ime.manager = Some(registry.bind(name, 1, qh, ()));
                    }
                }
                "wp_fractional_scale_manager_v1" => {
                    window.scale = Some(registry.bind(name, 1, qh, ()));
                }
                "wl_output" => {
                    window.outputs.insert(name, OutputInfo::default());
                    window
                        .heads
                        .insert(name, registry.bind(name, version.min(4), qh, name));
                }
                "wl_seat" if window.seat.proxy.is_none() => {
                    window.seat.proxy = Some(registry.bind(name, version.min(9), qh, ()));
                }
                "zwp_keyboard_shortcuts_inhibit_manager_v1" => {
                    window.seat.shortcuts = Some(registry.bind(name, 1, qh, ()));
                }
                "zwp_tablet_manager_v2" if !window.ime.private => {
                    window.tablet.manager = Some(registry.bind(name, 1, qh, ()));
                }
                "zwp_relative_pointer_manager_v1" => {
                    window.seat.relative = Some(registry.bind(name, 1, qh, ()));
                }
                "zwp_pointer_constraints_v1" => {
                    window.seat.constraints = Some(registry.bind(name, 1, qh, ()));
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                window.outputs.remove(&name);
                window.heads.remove(&name);
                window.events.push(ClientEvent::GlobalRemoved(name));
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_callback::WlCallback, Option<u64>> for Window {
    fn event(
        window: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        id: &Option<u64>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match id {
            Some(id) => window.events.push(ClientEvent::Frame(*id)),
            None => window.synced = true,
        }
    }
}

impl Dispatch<wl_output::WlOutput, u32> for Window {
    fn event(
        window: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(output) = window.outputs.get_mut(name) else {
            return;
        };
        match event {
            wl_output::Event::Scale { factor } => {
                output.scale = Some(factor);
                window.events.push(ClientEvent::OutputScale(*name, factor));
            }
            wl_output::Event::Mode {
                flags: wayland_client::WEnum::Value(flags),
                width,
                height,
                refresh,
            } if flags.contains(wl_output::Mode::Current) => {
                output.mode = Some((width, height));
                output.refresh_mhz = Some(refresh);
            }
            wl_output::Event::Geometry { transform, .. } => {
                output.transform = transform.into_result().ok()
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_surface::WlSurface, Surface> for Window {
    fn event(
        window: &mut Self,
        surface: &wl_surface::WlSurface,
        event: wl_surface::Event,
        role: &Surface,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if *role != Surface::Toplevel && !window.ime.private {
            return;
        }
        let event = match event {
            wl_surface::Event::Enter { output } => {
                ClientEvent::EnteredOutput(*output.data::<u32>().unwrap())
            }
            wl_surface::Event::Leave { output } => {
                ClientEvent::LeftOutput(*output.data::<u32>().unwrap())
            }
            _ => return,
        };
        if window.ime.private {
            window.ime.membership.push((surface.clone(), event));
        } else {
            window.events.push(event);
        }
    }
}

impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ()> for Window {
    fn event(
        window: &mut Self,
        _: &wp_fractional_scale_v1::WpFractionalScaleV1,
        event: wp_fractional_scale_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
            window.events.push(ClientEvent::PreferredScale(scale));
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Window {
    fn event(
        _: &mut Self,
        wm: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl Window {
    fn toplevel(&mut self, event: xdg_toplevel::Event) {
        match event {
            xdg_toplevel::Event::Configure {
                width,
                height,
                states,
            } => {
                let (states, trailing) = states.as_chunks::<4>();
                assert!(trailing.is_empty(), "malformed xdg_toplevel state array");
                let has =
                    |state: xdg_toplevel::State| states.contains(&(state as u32).to_ne_bytes());
                self.proposed = Toplevel {
                    width,
                    height,
                    maximized: has(xdg_toplevel::State::Maximized),
                    fullscreen: has(xdg_toplevel::State::Fullscreen),
                };
            }
            xdg_toplevel::Event::Close => self.events.push(ClientEvent::Close),
            _ => {}
        }
    }

    fn configure(&mut self, serial: u32) {
        // A dispatch can stop between the next toplevel and surface events.
        // Only the surface serial seals a complete size and state transaction.
        self.decoration.configure(serial);
        self.configured_state = self.proposed;
        self.pending = Some(serial);
        self.events.push(ClientEvent::Configure {
            serial,
            width: self.configured_state.width,
            height: self.configured_state.height,
        });
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Window {
    fn event(
        window: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        window.toplevel(event);
    }
}

#[test]
fn split_configures_preserve_the_state_of_the_acknowledgeable_serial() {
    use xdg_toplevel::State;

    let mut window = Window::default();
    let offer = |height, state: State| xdg_toplevel::Event::Configure {
        width: 640,
        height,
        states: (state as u32).to_ne_bytes().to_vec(),
    };
    window.toplevel(offer(448, State::Maximized));
    window.configure(17);
    window.toplevel(offer(480, State::Fullscreen));
    assert_eq!(window.pending, Some(17));
    assert!(window.configured_state.maximized);
    assert!(!window.configured_state.fullscreen);
    assert_eq!(
        window.events,
        [ClientEvent::Configure {
            serial: 17,
            width: 640,
            height: 448
        }]
    );
    window.configure(18);
    assert_eq!(window.pending, Some(18));
    assert!(window.configured_state.fullscreen);
    assert!(!window.configured_state.maximized);
    assert_eq!(
        window.events[1],
        ClientEvent::Configure {
            serial: 18,
            width: 640,
            height: 480
        }
    );
}

impl Dispatch<xdg_surface::XdgSurface, ()> for Window {
    fn event(
        window: &mut Self,
        _: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            window.configure(serial);
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, u64> for Window {
    fn event(
        window: &mut Self,
        buffer: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        id: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            window.events.push(ClientEvent::Released(*id));
            buffer.destroy();
        }
    }
}
