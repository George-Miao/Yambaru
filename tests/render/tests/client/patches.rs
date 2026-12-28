//! Operator workload. No test-input, output configuration or capture requests.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::path::Path;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use wayland_client::protocol::wl_output::Transform;
use wayland_protocols::wp::color_management::v1::client::wp_color_management_surface_v1::WpColorManagementSurfaceV1;
use yambaru_harness::{ClientEvent, OutputInfo};

use super::{Client, Event, SIDE, TIMEOUT};

type Heads = BTreeMap<u32, OutputInfo>;

// ST 2084 at 0, 100, 203, 250, 300, 400, 600 and 1000 cd/m², full range.
const PQ: [u32; 8] = [0, 520, 594, 616, 636, 668, 712, 769];

#[derive(Default)]
struct Receipt {
    output: Option<u32>,
    displayed: Option<(Duration, u64)>,
    drawn: bool,
}

struct Window {
    client: Client,
    tag: Option<WpColorManagementSurfaceV1>,
    output: Option<u32>,
    frame: u32,
    receipt: Receipt,
}

impl Window {
    fn open(socket: &Path, video: bool) -> io::Result<Self> {
        let (name, app) = if video {
            ("PQ patches", "org.yambaru.Patches.Video")
        } else {
            ("Editor", "org.yambaru.Patches.Editor")
        };
        let mut client = Client::configured(socket, name, Some(app)).map_err(unavailable)?;
        client.require_pq().map_err(unavailable)?;
        if !client.window.ack_configure() {
            return Err(io::Error::other("missing initial XDG configure"));
        }
        let (_, role) = client.window.shell();
        role.set_min_size(SIDE, SIDE);
        role.set_max_size(SIDE, SIDE);
        let tag = if video {
            Some(client.tag_pq().map_err(unavailable)?)
        } else {
            None
        };
        Ok(Self {
            client,
            tag,
            output: None,
            frame: 0,
            receipt: Receipt::default(),
        })
    }

    fn submit(&mut self) -> io::Result<()> {
        self.receipt = Receipt::default();
        self.frame += 1;
        let id = self.frame;
        let image = if self.tag.is_some() {
            self.client.patches(id, PQ)
        } else {
            let white = self.client.shm(id);
            white.paint([255; 4]);
            white
        };
        self.client
            .commit_surface(self.client.window.surface(), &image, id)
    }

    fn check(&mut self, heads: &Heads) -> io::Result<()> {
        if self.client.window.outputs() != heads {
            return Err(io::Error::other(
                "output topology changed; restart the workload",
            ));
        }
        for event in self.client.state.events.drain(..) {
            match event {
                Event::Frame(n, _) if n == self.frame => self.receipt.drawn = true,
                Event::Output(n, global) if n == self.frame => {
                    if self.receipt.output.replace(global).is_some() {
                        return Err(io::Error::other("ambiguous sync_output"));
                    }
                }
                Event::Displayed {
                    id, time, sequence, ..
                } if id == self.frame => {
                    self.receipt.displayed = Some((time, sequence));
                }
                Event::Discarded(id) if id == self.frame => {
                    return Err(io::Error::other("presentation discarded"));
                }
                Event::Window(ClientEvent::Close) => {
                    return Err(io::Error::other("window closed by compositor"));
                }
                Event::Window(ClientEvent::EnteredOutput(id)) => {
                    if self
                        .output
                        .replace(id)
                        .is_some_and(|previous| previous != id)
                    {
                        return Err(io::Error::other("window spans multiple outputs"));
                    }
                }
                Event::Window(ClientEvent::LeftOutput(_)) => {
                    return Err(io::Error::other("window left its output"));
                }
                Event::Window(ClientEvent::PreferredScale(scale)) if scale != 120 => {
                    return Err(io::Error::other("expected scale 1"));
                }
                _ => {}
            }
        }
        if self.client.window.ack_configure() {
            self.client.queue.flush().map_err(io::Error::other)?;
        }
        Ok(())
    }

    fn close(self) -> io::Result<()> {
        if let Some(tag) = self.tag {
            tag.destroy();
        }
        self.client.window.close()?;
        Ok(())
    }
}

fn unavailable(error: io::Error) -> io::Error {
    io::Error::other(format!("PQ patches unavailable: {error}"))
}

fn marker(message: &str) -> io::Result<()> {
    let mut out = io::stdout().lock();
    writeln!(out, "{message}")?;
    out.flush()
}

pub fn run(socket: &Path, input: &impl AsFd) -> io::Result<()> {
    let mut first = Window::open(socket, false)?;
    let heads = first.client.window.outputs().clone();
    if heads.is_empty()
        || heads.values().any(|head| {
            head.scale != Some(1)
                || head.transform != Some(Transform::Normal)
                || !matches!(head.mode, Some((w, h)) if w >= 2 * SIDE && h >= 192)
        })
    {
        return Err(io::Error::other(
            "need active unrotated scale-1 outputs of at least 256x192",
        ));
    }
    first.check(&heads)?;
    // Native Yambaru distributes successive new toplevels round-robin. Map
    // all editors first, then another full rotation for the adjacent PQ peers.
    let mut windows = vec![first];
    let result = commands(socket, input, &heads, &mut windows);
    let closed = close(&mut windows, 0);
    result?;
    closed?;
    marker("CLOSED")
}

fn commands(
    socket: &Path,
    input: &impl AsFd,
    heads: &Heads,
    windows: &mut Vec<Window>,
) -> io::Result<()> {
    let count = heads.len();
    ready(socket, windows, heads, false)?;
    let mut line = Vec::new();
    let mut bytes = [0; 256];
    loop {
        // Wayland stays responsive even when stdin is idle or a command is
        // split across reads. Never use read_line after seeing a single byte.
        if !service(windows, heads, Some(input.as_fd()), None)? {
            continue;
        }
        let n = rustix::io::read(input, &mut bytes)?;
        if n == 0 && line.is_empty() {
            return Ok(());
        }
        if n == 0 {
            return Err(io::Error::other("incomplete command at EOF"));
        }
        for &byte in &bytes[..n] {
            if byte != b'\n' {
                if line.len() == 5 {
                    return Err(io::Error::other("command too long"));
                }
                line.push(byte);
                continue;
            }
            match line.strip_suffix(b"\r").unwrap_or(&line) {
                b"show" if windows.len() == count => {
                    ready(socket, windows, heads, true)?;
                }
                b"hide" if windows.len() > count => {
                    close(windows, count)?;
                    ready(socket, windows, heads, false)?;
                }
                b"quit" => return Ok(()),
                _ => return Err(io::Error::other("expected show, hide or quit in sequence")),
            }
            line.clear();
        }
    }
}

// Give every readable connection a turn, including editors while showing PQ.
// A partial stdin command never prevents a close or a topology change winning.
fn service(
    windows: &mut [Window],
    heads: &Heads,
    input: Option<BorrowedFd<'_>>,
    timeout: Option<Duration>,
) -> io::Result<bool> {
    let mut fds: Vec<_> = windows
        .iter()
        .map(|window| PollFd::new(window.client.window.connection(), PollFlags::IN))
        .chain(input.map(|fd| PollFd::from_borrowed_fd(fd, PollFlags::IN)))
        .collect();
    let timeout = timeout
        .map(Timespec::try_from)
        .transpose()
        .map_err(io::Error::other)?;
    if poll(&mut fds, timeout.as_ref())? == 0 {
        return Ok(false);
    }
    let readable: Vec<_> = fds
        .into_iter()
        .enumerate()
        .filter_map(|(i, fd)| (!fd.revents().is_empty()).then_some(i))
        .collect();
    for i in readable {
        let Some(window) = windows.get_mut(i) else {
            return Ok(true);
        };
        window.client.receive()?;
        window.check(heads)?;
    }
    Ok(false)
}

fn ready(socket: &Path, windows: &mut Vec<Window>, heads: &Heads, video: bool) -> io::Result<()> {
    let start = if video { heads.len() } else { 0 };
    while windows.len() < start + heads.len() {
        let mut window = Window::open(socket, video)?;
        window.check(heads)?;
        windows.push(window);
        service(windows, heads, None, Some(Duration::ZERO))?;
    }

    // Keep first-map order deterministic for native placement. Waiting for
    // one callback must not suspend the other connections.
    for index in start..windows.len() {
        windows[index].submit()?;
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let receipt = &windows[index].receipt;
            if receipt.drawn && receipt.displayed.is_some() {
                break;
            }
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or_else(|| {
                    io::Error::other("missing frame callback or presentation feedback")
                })?;
            service(windows, heads, None, Some(remaining))?;
        }
    }

    // A presentation is only a barrier for its own connection. Fence each
    // window, then recheck coverage of both groups before acknowledging.
    for window in &mut *windows {
        window.client.roundtrip()?;
        window.check(heads)?;
    }
    service(windows, heads, None, Some(Duration::ZERO))?;
    for group in windows.chunks(heads.len()) {
        let mut outputs = BTreeSet::new();
        for window in group {
            let output = window
                .output
                .ok_or_else(|| io::Error::other("no wl_surface.enter"))?;
            if window.receipt.output != Some(output)
                || !heads.contains_key(&output)
                || !outputs.insert(output)
            {
                return Err(io::Error::other(
                    "presentations do not cover distinct surface outputs",
                ));
            }
        }
    }
    for window in &windows[start..] {
        let (time, sequence) = window.receipt.displayed.unwrap();
        let output = window.receipt.output.unwrap();
        let kind = if video { "PQ10" } else { "editor" };
        eprintln!(
            "{kind} presentation output_global={output} sequence={sequence} time_ns={}",
            time.as_nanos()
        );
    }
    marker(if video { "READY mixed" } else { "READY editor" })
}

fn close(windows: &mut Vec<Window>, keep: usize) -> io::Result<()> {
    while windows.len() > keep {
        windows.pop().unwrap().close()?;
    }
    Ok(())
}
