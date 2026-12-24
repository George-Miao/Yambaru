use std::fs::File;
use std::io;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Instant;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::backend::WaylandError;
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, delegate_noop};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

/// One toplevel on its own connection. Drive this blocking fixture outside the session thread.
#[derive(Debug)]
pub struct XdgClient {
    queue: EventQueue<Window>,
    window: Window,
    shm: wl_shm::WlShm,
    surface: wl_surface::WlSurface,
    xdg: xdg_surface::XdgSurface,
    toplevel: xdg_toplevel::XdgToplevel,
    buffer_id: u64,
}

#[derive(Debug, Default)]
struct Window {
    size: (i32, i32),
    pending: Option<u32>,
    events: Vec<ClientEvent>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClientEvent {
    Configure {
        serial: u32,
        width: i32,
        height: i32,
    },
    Close,
    Released(u64),
}

impl XdgClient {
    /// Discover globals on an explicit test socket and request the initial configure.
    pub fn connect(socket: &Path, title: &str) -> io::Result<Self> {
        // Fit set_title in a 4096-byte message including header, string length and NUL.
        if title.len() > 4096 - 8 - 4 - 1 || title.contains('\0') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "XDG title must be at most 4083 bytes and contain no NUL",
            ));
        }
        let connection =
            Connection::from_socket(UnixStream::connect(socket)?).map_err(io::Error::other)?;
        let (globals, queue) =
            registry_queue_init::<Window>(&connection).map_err(io::Error::other)?;
        let qh = queue.handle();
        let compositor: wl_compositor::WlCompositor =
            globals.bind(&qh, 1..=1, ()).map_err(io::Error::other)?;
        let wm: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=1, ()).map_err(io::Error::other)?;
        let shm = globals.bind(&qh, 1..=1, ()).map_err(io::Error::other)?;
        let surface = compositor.create_surface(&qh, ());
        let xdg = wm.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg.get_toplevel(&qh, ());
        toplevel.set_title(title.to_owned());
        surface.commit();
        queue.flush().map_err(io::Error::other)?;
        Ok(Self {
            queue,
            window: Window::default(),
            shm,
            surface,
            xdg,
            toplevel,
            buffer_id: 0,
        })
    }

    /// Wait for one batch of client events without acknowledging any configure.
    /// Reuse the same deadline across batches to bound the entire wait.
    pub fn dispatch_until(&mut self, deadline: Instant) -> io::Result<&[ClientEvent]> {
        self.window.events.clear();
        loop {
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            self.queue
                .dispatch_pending(&mut self.window)
                .map_err(io::Error::other)?;
            self.queue.flush().map_err(io::Error::other)?;
            if !self.window.events.is_empty() {
                return Ok(&self.window.events);
            }
            let Some(guard) = self.queue.prepare_read() else {
                continue;
            };
            let mut socket = [PollFd::from_borrowed_fd(
                guard.connection_fd(),
                PollFlags::IN,
            )];
            let timeout = Timespec::try_from(deadline.saturating_duration_since(Instant::now()))
                .map_err(io::Error::other)?;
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

    /// Collect server events without acknowledging any configure. Blocks through a display sync.
    pub fn roundtrip(&mut self) -> io::Result<&[ClientEvent]> {
        self.window.events.clear();
        self.queue
            .roundtrip(&mut self.window)
            .map_err(io::Error::other)?;
        self.queue.flush().map_err(io::Error::other)?;
        Ok(&self.window.events)
    }

    /// Acknowledge the newest configure and commit a fresh black XRGB buffer.
    /// Returns its release ID. Reject pre-configure commits and invalid SHM dimensions.
    pub fn commit(&mut self, width: i32, height: i32) -> io::Result<u64> {
        if self.buffer_id == 0 && self.window.pending.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "missing initial configure",
            ));
        }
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
        if let Some(serial) = self.window.pending.take() {
            self.xdg.ack_configure(serial);
        }
        self.surface.attach(Some(&buffer), 0, 0);
        self.surface.damage(0, 0, width, height);
        self.surface.commit();
        self.queue.flush().map_err(io::Error::other)?;
        Ok(self.buffer_id)
    }

    /// Destroy the role before the surface and let the server process both requests.
    pub fn close(mut self) -> io::Result<()> {
        self.toplevel.destroy();
        self.xdg.destroy();
        self.surface.destroy();
        self.roundtrip()?;
        Ok(())
    }
}

delegate_noop!(Window: wl_compositor::WlCompositor);
delegate_noop!(Window: ignore wl_surface::WlSurface);
delegate_noop!(Window: ignore wl_shm::WlShm);
delegate_noop!(Window: wl_shm_pool::WlShmPool);

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Window {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // Only the singleton globals present at startup are used.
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
