//! One XDG window on the parent compositor, driven by the session thread.

mod buffers;
mod input;

use std::path::PathBuf;
use std::task::{Context, Poll};
use std::{env, io};

use compio::runtime::fd::PollFd;
use rustix::net::{self, AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
use wayland_client::backend::WaylandError;
use wayland_client::protocol::{wl_callback, wl_compositor, wl_registry, wl_shm, wl_surface};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, delegate_noop};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

use self::buffers::{Buffers, Size};
use self::input::Seat;

pub(crate) struct Host {
    connection: PollFd<Connection>,
    queue: EventQueue<State>,
    state: State,
    needs_flush: bool,
}

/// Positions are already in surface coordinates. Codes are evdev; times are ms.
#[derive(Debug, PartialEq)]
pub(crate) enum Event {
    Resize(i32, i32),
    Close,
    Motion(f64, f64, u32),
    Leave,
    Button(u32, bool, u32),
    Axis {
        dx: f64,
        dy: f64,
        time: u32,
        stop_x: bool,
        stop_y: bool,
    },
    Keymap(String),
    Key(u32, bool, u32),
    Modifiers(u32, u32, u32, u32),
    KeyboardEnter(Vec<u32>),
    KeyboardLeave,
}

struct State {
    surface: Option<wl_surface::WlSurface>,
    shell: Option<xdg_wm_base::XdgWmBase>,
    shm: Option<wl_shm::WlShm>,
    seat: Seat,
    error: Option<io::Error>,
    size: Size,
    suggested: (i32, i32),
    buffers: Buffers,
    events: Vec<Event>,
}

enum Callback {
    Globals,
    Frame,
}

impl Host {
    pub(crate) fn connect(width: i32, height: i32) -> io::Result<Self> {
        let connection = PollFd::new(connect()?)?;
        let queue = connection.new_event_queue();
        let qh = queue.handle();
        let display = connection.display();
        display.get_registry(&qh, ());
        display.sync(&qh, Callback::Globals);
        let mut host = Self {
            connection,
            queue,
            state: State {
                surface: None,
                shell: None,
                shm: None,
                seat: Seat::default(),
                error: None,
                size: Size::new(width, height)?,
                suggested: (0, 0),
                buffers: Buffers::default(),
                events: Vec::new(),
            },
            needs_flush: false,
        };
        host.flush()?;
        Ok(host)
    }

    /// The only reader is `dispatch`, which drains its queue before returning.
    /// No read guard or mutable state borrow survives a session wait.
    pub(crate) fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.needs_flush
            && let Poll::Ready(result) = self.connection.poll_write_ready(cx)
        {
            return Poll::Ready(result);
        }
        self.connection.poll_read_ready(cx)
    }

    pub(crate) fn dispatch(&mut self) -> io::Result<impl Iterator<Item = Event> + '_> {
        if let Some(guard) = self.connection.prepare_read() {
            match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(err)) if err.kind() == io::ErrorKind::WouldBlock => {}
                Err(err) => return Err(io::Error::other(err)),
            }
        }
        self.queue
            .dispatch_pending(&mut self.state)
            .map_err(io::Error::other)?;
        if let Some(error) = self.state.error.take() {
            return Err(error);
        }
        self.flush()?;
        Ok(self.state.events.drain(..))
    }

    /// Draw directly into a free native XRGB8888 slot. Retain damage on
    /// `false`.
    pub(crate) fn present(
        &mut self,
        draw: impl FnOnce(&mut [u8], i32, i32) -> io::Result<()>,
    ) -> io::Result<bool> {
        let state = &mut self.state;
        let (Some(surface), Some(shm)) = (&state.surface, &state.shm) else {
            return Ok(false);
        };
        let qh = self.queue.handle();
        let size = state.size;
        let Some(buffer) = state.buffers.draw(shm, &qh, size, draw)? else {
            return Ok(false);
        };
        surface.attach(Some(buffer), 0, 0);
        surface.damage(0, 0, size.width, size.height);
        surface.frame(&qh, Callback::Frame);
        surface.commit();
        self.flush()?;
        Ok(true)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.needs_flush = match self.connection.flush() {
            Ok(()) => false,
            Err(WaylandError::Io(err)) if err.kind() == io::ErrorKind::WouldBlock => true,
            Err(err) => return Err(io::Error::other(err)),
        };
        Ok(())
    }
}

fn connect() -> io::Result<Connection> {
    let mut path = env::var_os("WAYLAND_DISPLAY")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "missing parent WAYLAND_DISPLAY"))?;
    if !path.is_absolute() {
        let runtime = env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "expected an absolute XDG_RUNTIME_DIR",
                )
            })?;
        path = runtime.join(path);
    }
    // A full AF_UNIX listen backlog must not stall the session thread.
    let socket = net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::NONBLOCK | SocketFlags::CLOEXEC,
        None,
    )?;
    net::connect(&socket, &SocketAddrUnix::new(path)?)?;
    Connection::from_socket(socket.into()).map_err(io::Error::other)
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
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
                    let compositor =
                        registry.bind::<wl_compositor::WlCompositor, _, _>(name, 1, qh, ());
                    state.surface = Some(compositor.create_surface(qh, ()));
                }
                "wl_shm" => state.shm = Some(registry.bind(name, 1, qh, ())),
                "xdg_wm_base" => state.shell = Some(registry.bind(name, 1, qh, ())),
                "wl_seat" => state.seat.bind(registry, name, version, qh),
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => state.seat.remove(name, &mut state.events),
            _ => {}
        }
    }
}

impl Dispatch<wl_callback::WlCallback, Callback> for State {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        callback: &Callback,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match callback {
            Callback::Globals => {
                if let (Some(surface), Some(shell), Some(_)) =
                    (&state.surface, &state.shell, &state.shm)
                {
                    let xdg = shell.get_xdg_surface(surface, qh, ());
                    let window = xdg.get_toplevel(qh, ());
                    window.set_title("Yambaru".into());
                    window.set_app_id("yambaru".into());
                    surface.commit();
                } else {
                    state.error = Some(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "nested session requires wl_compositor, wl_shm and xdg_wm_base",
                    ));
                }
            }
            Callback::Frame => state.buffers.frame_done(),
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for State {
    fn event(
        _: &mut Self,
        shell: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            shell.pong(serial);
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for State {
    fn event(
        state: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            xdg_toplevel::Event::Configure { width, height, .. } => {
                state.suggested = (width, height)
            }
            xdg_toplevel::Event::Close => state.events.push(Event::Close),
            _ => {}
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for State {
    fn event(
        state: &mut Self,
        xdg: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg.ack_configure(serial);
            let size = state.size.configured(std::mem::take(&mut state.suggested));
            if state.buffers.configure() || size != state.size {
                state.size = size;
                state.events.push(Event::Resize(size.width, size.height));
            }
        }
    }
}

delegate_noop!(State: ignore wl_compositor::WlCompositor);
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: ignore wl_surface::WlSurface);
