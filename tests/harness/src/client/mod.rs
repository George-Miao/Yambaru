use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::backend::WaylandError;
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_display, wl_output, wl_registry, wl_shm, wl_shm_pool,
    wl_subcompositor, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1, wp_fractional_scale_v1,
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

mod children;
mod seat;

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

#[derive(Debug, Default)]
struct Window {
    compositor: Option<wl_compositor::WlCompositor>,
    wm: Option<xdg_wm_base::XdgWmBase>,
    shm: Option<wl_shm::WlShm>,
    scale: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    seat: seat::Seat,
    children: children::Children,
    synced: bool,
    size: (i32, i32),
    pending: Option<u32>,
    configured: bool,
    outputs: BTreeMap<u32, OutputInfo>,
    events: Vec<ClientEvent>,
}

/// Raw wl_output reports. These do not establish a surface's position or
/// visibility.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct OutputInfo {
    pub mode: Option<(i32, i32)>,
    pub scale: Option<i32>,
    pub transform: Option<wl_output::Transform>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Surface {
    Toplevel,
    Popup,
    ChildA,
    ChildB,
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
    KeyboardFocus(bool),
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
    Locked(bool),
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
        let client = Self::create(socket, title)?;
        client.surface.commit();
        client.queue.flush().map_err(io::Error::other)?;
        Ok(client)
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
        Ok(Self {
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
        })
    }

    pub fn outputs(&self) -> &BTreeMap<u32, OutputInfo> {
        &self.window.outputs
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
        buffer.commit(&self.surface, &self.queue.handle());
        self.queue.flush().map_err(io::Error::other)?;
        Ok(buffer.id)
    }

    fn buffer(&mut self, width: i32, height: i32) -> io::Result<Buffer> {
        let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "invalid SHM size");
        if width <= 0 || height <= 0 {
            return Err(invalid());
        }
        let stride = width.checked_mul(4).ok_or_else(invalid)?;
        let size = stride.checked_mul(height).ok_or_else(invalid)?;
        let file = File::from(memfd_create("yambaru-shm", MemfdFlags::CLOEXEC)?);
        file.set_len(size as u64)?;
        let qh = self.queue.handle();
        let pool = self.shm.create_pool(file.as_fd(), size, &qh, ());
        self.buffer_id += 1;
        let buffer = pool.create_buffer(
            0,
            width,
            height,
            stride,
            wl_shm::Format::Xrgb8888,
            &qh,
            self.buffer_id,
        );
        pool.destroy();
        Ok(Buffer {
            id: self.buffer_id,
            buffer,
            width,
            height,
        })
    }

    /// Destroy the role before the surface, collecting final releases through a
    /// display sync.
    pub fn close(mut self) -> io::Result<Vec<ClientEvent>> {
        self.window.children.destroy();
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
                "wl_compositor" => window.compositor = Some(registry.bind(name, 1, qh, ())),
                "wl_shm" => window.shm = Some(registry.bind(name, 1, qh, ())),
                "wl_subcompositor" => {
                    window.children.subcompositor = Some(registry.bind(name, 1, qh, ()));
                }
                "xdg_wm_base" => window.wm = Some(registry.bind(name, 1, qh, ())),
                "wp_fractional_scale_manager_v1" => {
                    window.scale = Some(registry.bind(name, 1, qh, ()));
                }
                "wl_output" => {
                    window.outputs.insert(name, OutputInfo::default());
                    registry.bind::<wl_output::WlOutput, _, _>(name, version.min(4), qh, name);
                }
                "wl_seat" if window.seat.proxy.is_none() => {
                    window.seat.proxy = Some(registry.bind(name, version.min(7), qh, ()));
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
                ..
            } if flags.contains(wl_output::Mode::Current) => output.mode = Some((width, height)),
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
        _: &wl_surface::WlSurface,
        event: wl_surface::Event,
        role: &Surface,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if *role != Surface::Toplevel {
            return;
        }
        match event {
            wl_surface::Event::Enter { output } => {
                window
                    .events
                    .push(ClientEvent::EnteredOutput(*output.data::<u32>().unwrap()));
            }
            wl_surface::Event::Leave { output } => {
                window
                    .events
                    .push(ClientEvent::LeftOutput(*output.data::<u32>().unwrap()));
            }
            _ => {}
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

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Window {
    fn event(
        window: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_toplevel::Event::Configure { width, height, .. } => window.size = (width, height),
            xdg_toplevel::Event::Close => window.events.push(ClientEvent::Close),
            _ => {}
        }
    }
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
            window.pending = Some(serial);
            window.events.push(ClientEvent::Configure {
                serial,
                width: window.size.0,
                height: window.size.1,
            });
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
