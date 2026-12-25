//! Operator workload. No test-input, output configuration or capture requests.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::path::Path;
use std::time::Instant;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use wayland_client::protocol::wl_output::Transform;
use wayland_protocols::wp::color_management::v1::client::wp_color_management_surface_v1::WpColorManagementSurfaceV1;
use yambaru_harness::{ClientEvent, OutputInfo};

use super::{Client, Event, SIDE, TIMEOUT};

type Heads = BTreeMap<u32, OutputInfo>;

// ST 2084 at 0, 100, 203, 250, 300, 400, 600 and 1000 cd/m², full range.
const PQ: [u32; 8] = [0, 520, 594, 616, 636, 668, 712, 769];

struct Window {
    client: Client,
    tag: Option<WpColorManagementSurfaceV1>,
    output: Option<u32>,
    frame: u32,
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
        })
    }

    fn present(&mut self, heads: &Heads) -> io::Result<u32> {
        self.frame += 1;
        let id = self.frame;
        let image = if self.tag.is_some() {
            self.client.patches(id, PQ)
        } else {
            let white = self.client.shm(id);
            white.paint([255; 4]);
            white
        };
        self.client.commit(&image, id);
        let deadline = Instant::now() + TIMEOUT;
        let mut feedback = None;
        let mut drawn = false;
        let mut synced = None;
        loop {
            self.check(heads)?;
            for event in self.client.state.events.drain(..) {
                match event {
                    Event::Frame(n, _) if n == id => drawn = true,
                    Event::Output(n, global) if n == id => {
                        if synced.replace(global).is_some() {
                            return Err(io::Error::other("ambiguous sync_output"));
                        }
                    }
                    Event::Displayed {
                        id: n,
                        time,
                        sequence,
                        ..
                    } if n == id => {
                        feedback = Some((time, sequence));
                    }
                    Event::Discarded(n) if n == id => {
                        return Err(io::Error::other("presentation discarded"));
                    }
                    _ => {}
                }
            }
            if drawn && let Some((time, sequence)) = feedback {
                let output = self
                    .output
                    .ok_or_else(|| io::Error::other("no wl_surface.enter"))?;
                if synced != Some(output) || !heads.contains_key(&output) {
                    return Err(io::Error::other(
                        "presentation does not match surface output",
                    ));
                }
                let kind = if self.tag.is_some() { "PQ10" } else { "editor" };
                eprintln!(
                    "{kind} presentation output_global={output} sequence={sequence} time_ns={}",
                    time.as_nanos()
                );
                return Ok(output);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            let mut fds = [PollFd::new(self.client.window.connection(), PollFlags::IN)];
            if remaining.is_zero()
                || poll(&mut fds, Some(&Timespec::try_from(remaining).unwrap()))? == 0
            {
                return Err(io::Error::other(
                    "missing frame callback or presentation feedback",
                ));
            }
            self.client.receive()?;
        }
    }

    fn check(&mut self, heads: &Heads) -> io::Result<()> {
        if self.client.window.outputs() != heads {
            return Err(io::Error::other(
                "output topology changed; restart the workload",
            ));
        }
        for event in &self.client.state.events {
            match *event {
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
    let first = Window::open(socket, false)?;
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
    for _ in 1..count {
        windows.push(Window::open(socket, false)?);
    }
    present(windows, heads)?;
    marker("READY editor")?;
    let mut line = Vec::new();
    let mut bytes = [0; 256];
    loop {
        // Wayland stays responsive even when stdin is idle or a command is
        // split across reads. Never use read_line after seeing a single byte.
        let ready = {
            let mut fds: Vec<_> = windows
                .iter()
                .map(|window| PollFd::new(window.client.window.connection(), PollFlags::IN))
                .collect();
            fds.push(PollFd::new(input, PollFlags::IN));
            poll(&mut fds, None)?;
            fds.iter().position(|fd| !fd.revents().is_empty()).unwrap()
        };
        if let Some(window) = windows.get_mut(ready) {
            window.client.receive()?;
            window.check(heads)?;
            window.client.state.events.clear();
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
                    for _ in 0..count {
                        windows.push(Window::open(socket, true)?);
                    }
                    present(&mut windows[count..], heads)?;
                    marker("READY mixed")?;
                }
                b"hide" if windows.len() > count => {
                    close(windows, count)?;
                    present(windows, heads)?;
                    marker("READY editor")?;
                }
                b"quit" => return Ok(()),
                _ => return Err(io::Error::other("expected show, hide or quit in sequence")),
            }
            line.clear();
        }
    }
}

fn present(windows: &mut [Window], heads: &Heads) -> io::Result<()> {
    let mut outputs = BTreeSet::new();
    for window in windows {
        if !outputs.insert(window.present(heads)?) {
            return Err(io::Error::other("windows did not cover distinct outputs"));
        }
    }
    Ok(())
}

fn close(windows: &mut Vec<Window>, keep: usize) -> io::Result<()> {
    while windows.len() > keep {
        windows.pop().unwrap().close()?;
    }
    Ok(())
}
