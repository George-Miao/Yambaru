//! Native Wayland fixtures for guest input and presentation measurements.
//! The socket is explicit: never fall back to the caller's desktop.

use std::path::Path;
use std::time::{Duration, Instant};
use std::{env, io};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use wayland_client::Proxy;
use wayland_client::backend::WaylandError;
use yambaru_harness::XdgClient;

use self::drag::Drag;
use self::input::{Batch, Input, Mode, Request};
use self::trace::{Client, Event, Trace};

mod cadence;
mod drag;
mod gesture;
mod input;
mod provider;
mod trace;

struct Peer {
    xdg: XdgClient,
    input: Input,
    drag: Drag,
    commits: Option<Client>,
}

impl Peer {
    fn map(socket: &Path, client: Client, mode: Probe, trace: &mut Trace) -> io::Result<Self> {
        let title = match client {
            Client::A => "A",
            Client::B => "B",
        };
        let mut xdg = XdgClient::connect(socket, title)?;
        if mode == Probe::Devices {
            let available = xdg.input_method_advertised();
            trace.emit(client, Event::InputMethodManager { available })?;
            if available {
                return Err(io::Error::other(
                    "private input method exposed to ordinary XDG client",
                ));
            }
        }
        let mut input = Input::new(client, mode == Probe::Devices);
        let (drag, initial) =
            Drag::bind(client, &mut xdg, &mut input, mode == Probe::Gestures, trace)?;
        let mut peer = Self {
            xdg,
            input,
            drag,
            commits: (mode == Probe::Devices).then_some(client),
        };
        peer.apply(initial, trace)?;
        let deadline = Instant::now() + Duration::from_secs(5);
        // Map in order. An XDG configure alone proves neither presentation
        // nor that this connection can receive input from the guest seat.
        while !peer.input.framed || !peer.input.focused {
            let events = peer.xdg.dispatch_until(deadline)?;
            let batch = peer.input.handle(events, trace)?;
            peer.apply(batch, trace)?;
        }
        if mode == Probe::Devices {
            let pointer = peer
                .xdg
                .pointer()
                .ok_or_else(|| io::Error::other("missing wl_pointer"))?;
            trace.emit(
                client,
                Event::PointerVersion {
                    version: pointer.version(),
                },
            )?;
        }
        Ok(peer)
    }

    fn dispatch(&mut self, sync: bool, trace: &mut Trace) -> io::Result<()> {
        let events = if sync {
            self.xdg.roundtrip()?
        } else {
            self.xdg.dispatch_pending()?
        };
        let batch = self.input.handle(events, trace)?;
        self.apply(batch, trace)
    }

    fn apply(&mut self, batch: Batch, trace: &mut Trace) -> io::Result<()> {
        if let Some((width, height)) = batch.size {
            // A dispatch can coalesce several configures. Only commit's
            // newest ack owns the current toplevel flags and buffer.
            let serial = self.xdg.pending_configure();
            let id = self.xdg.commit(width, height)?;
            if let Some(client) = self.commits {
                trace.emit(
                    client,
                    Event::Commit {
                        serial: serial.expect("configure batch has a pending serial"),
                        maximized: self.xdg.maximized(),
                        fullscreen: self.xdg.fullscreen_configured(),
                        width,
                        height,
                        id,
                    },
                )?;
            }
        }
        if let Some(request) = batch.request {
            let event = match request {
                Request::Move(serial) => {
                    self.xdg.request_move(serial)?;
                    Event::Move { serial }
                }
                Request::Drag(serial) => {
                    self.drag
                        .start(&self.xdg, serial, self.input.mode == Mode::StaleDrag)?;
                    Event::Drag { serial }
                }
            };
            trace.emit(Client::A, event)?;
        }
        self.drag.dispatch(&self.xdg, trace)
    }
}

struct Pair {
    a: Peer,
    b: Peer,
    trace: Trace,
}

impl Pair {
    fn command(&mut self, line: &[u8]) -> io::Result<bool> {
        // A's request can cause an offer at B and B's response can cause a
        // source event at A. Drain both queues at each bounded display sync.
        self.a.dispatch(true, &mut self.trace)?;
        self.b.dispatch(true, &mut self.trace)?;
        self.a.dispatch(true, &mut self.trace)?;
        if line == b"frame" {
            self.a.xdg.request_frame()?;
            return Ok(true);
        }
        if line == b"sync" || line == b"commits" {
            if line == b"commits" {
                self.a.commits = Some(Client::A);
                self.b.commits = Some(Client::B);
            }
            self.trace.emit(None, Event::Synced)?;
            return Ok(true);
        }
        self.a.drag.idle()?;
        self.b.drag.idle()?;
        let mode = match line {
            b"observe" => Mode::Observe,
            b"select" => Mode::Select,
            b"move" => Mode::Move,
            b"stale_move" => Mode::StaleMove,
            b"drag" => Mode::Drag,
            b"stale_drag" => Mode::StaleDrag,
            b"quit" => return Ok(false),
            _ => return Err(io::Error::other("unknown native client command")),
        };
        self.a.input.mode = mode;
        self.trace.emit(None, Event::Mode { mode })?;
        Ok(true)
    }

    fn run(&mut self) -> io::Result<()> {
        let stdin = io::stdin();
        let mut line = Vec::with_capacity(32);
        loop {
            self.a.dispatch(false, &mut self.trace)?;
            self.b.dispatch(false, &mut self.trace)?;
            let deadline = self
                .a
                .drag
                .deadline()
                .unwrap_or_else(|| Instant::now() + Duration::from_secs(120));
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or(io::ErrorKind::TimedOut)?;
            let timeout = Timespec::try_from(remaining).map_err(io::Error::other)?;
            let Some(a) = self.a.xdg.connection().prepare_read() else {
                continue;
            };
            let Some(b) = self.b.xdg.connection().prepare_read() else {
                continue;
            };
            let mut fds = [
                PollFd::from_borrowed_fd(a.connection_fd(), PollFlags::IN),
                PollFd::from_borrowed_fd(b.connection_fd(), PollFlags::IN),
                PollFd::new(&stdin, PollFlags::IN),
                PollFd::new(&stdin, PollFlags::empty()),
            ];
            let count = if let Some(pipe) = self.b.drag.reader() {
                fds[3] = PollFd::new(pipe, PollFlags::IN);
                4
            } else {
                3
            };
            match poll(&mut fds[..count], Some(&timeout)) {
                Ok(0) => return Err(io::ErrorKind::TimedOut.into()),
                Err(rustix::io::Errno::INTR) => continue,
                Err(e) => return Err(e.into()),
                Ok(_) => {}
            }
            let commands = !fds[2].revents().is_empty();
            let readable = [!fds[0].revents().is_empty(), !fds[1].revents().is_empty()];
            for (guard, ready) in [a, b].into_iter().zip(readable) {
                if ready {
                    match guard.read() {
                        Ok(_) => {}
                        Err(WaylandError::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => {}
                        Err(e) => return Err(io::Error::other(e)),
                    }
                }
            }
            if commands && !read_commands(&stdin, &mut line, |cmd| self.command(cmd))? {
                return Ok(());
            }
        }
    }
}

fn read_commands(
    stdin: &io::Stdin,
    line: &mut Vec<u8>,
    mut handle: impl FnMut(&[u8]) -> io::Result<bool>,
) -> io::Result<bool> {
    let mut chunk = [0; 64];
    let n = rustix::io::read(stdin, &mut chunk)?;
    if n == 0 {
        return Err(io::Error::other("driver closed stdin before quit"));
    }
    for &byte in &chunk[..n] {
        if byte == b'\n' {
            if !handle(line)? {
                return Ok(false);
            }
            line.clear();
        } else if line.len() < 32 {
            line.push(byte);
        } else {
            return Err(io::Error::other("oversized native client command"));
        }
    }
    Ok(true)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Probe {
    Pair,
    Gestures,
    Devices,
}

fn main() -> io::Result<()> {
    let mut args = env::args_os().skip(1);
    let usage = || {
        io::Error::other(
            "usage: yambaru-native-clients /absolute/socket [--gestures|--devices] | --provider | \
             --cadence /absolute/socket [--wait-ack] [--dmabuf /dev/dri/renderD128]",
        )
    };
    let socket = args.next().ok_or_else(usage)?;
    if socket == "--cadence" {
        let path = args.next().ok_or_else(usage)?;
        let socket = Path::new(&path);
        let mut args = args.peekable();
        let wait_ack = args.next_if(|arg| arg == "--wait-ack").is_some();
        let node = match args.next() {
            None => None,
            Some(flag) if flag == "--dmabuf" => Some(args.next().ok_or_else(usage)?),
            _ => return Err(usage()),
        };
        if !socket.is_absolute() || args.next().is_some() {
            return Err(usage());
        }
        return cadence::run(socket, node.as_deref().map(Path::new), wait_ack);
    }
    if socket == "--provider" {
        if args.next().is_some() {
            return Err(usage());
        }
        return provider::run();
    }
    let socket = Path::new(&socket);
    let mode = match args.next() {
        None => Probe::Pair,
        Some(arg) if arg == "--gestures" => Probe::Gestures,
        Some(arg) if arg == "--devices" => Probe::Devices,
        _ => return Err(usage()),
    };
    if !socket.is_absolute() || args.next().is_some() {
        return Err(usage());
    }
    let mut trace = Trace::default();
    let mut a = Peer::map(socket, Client::A, mode, &mut trace)?;
    let b = Peer::map(socket, Client::B, mode, &mut trace)?;
    a.dispatch(true, &mut trace)?;
    trace.emit(None, Event::Ready)?;
    Pair { a, b, trace }.run()
}
