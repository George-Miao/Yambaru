use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Instant;
use std::{env, fs};

use yambaru::TestInput;

use super::{DISPLAY, Input, Process, TIMEOUT};

// Weston launches the test process after binding and exits with it. No socket
// polling, host compositor, hardware renderer or startup delay is needed.
pub(super) fn weston(runtime: &Path, exe: &Path) -> Command {
    // Weston and foot may reach the private fontconfig cache concurrently.
    fs::create_dir(runtime.join("yambaru-test-fonts")).unwrap();
    let fonts = env::var_os("YAMBARU_TEST_FONTS").expect("missing pinned test fonts");
    // The host exits with the test. Do not leave a fading view in its shell
    // layer after the nested display has already shut down.
    let config = runtime.join("weston.ini");
    fs::write(&config, "[shell]\nclose-animation=none\n").unwrap();
    let mut command = Command::new("weston");
    command
        .env("FONTCONFIG_FILE", fonts)
        .arg("-c")
        .arg(config)
        .args([
            "--backend=headless",
            "--renderer=pixman",
            "--fake-seat",
            "--socket=parent",
            "--idle-time=0",
            "--",
        ])
        .arg(exe);
    command
}

pub(super) fn run(input: &Input) {
    let first = Terminal::map("first");
    let second = Terminal::map("second");
    first.keyboard(".leave(");
    second.resize_and_close(input, 480, 300);
    // Process exit alone does not prove the compositor has restored focus.
    first.keyboard(".enter(");
    first.resize_and_close(input, 520, 360);
}

// Libwayland's client trace lets us follow foot's own root surface, not a
// decoration, startup roundtrip or the compositor's separate Weston window.
struct Terminal {
    name: &'static str,
    process: Process,
    lines: mpsc::Receiver<String>,
    focus: mpsc::Receiver<String>,
    reader: thread::JoinHandle<()>,
    surface: String,
}

impl Terminal {
    fn map(name: &'static str) -> Self {
        let mut process = Process(
            Command::new("foot")
                .args([
                    "--config=/dev/null",
                    "--hold",
                    "--log-level=error",
                    "--title",
                    name,
                    "--",
                    "true",
                ])
                .env("WAYLAND_DISPLAY", DISPLAY)
                .env_remove("WAYLAND_SOCKET")
                .env("WAYLAND_DEBUG", "client")
                .env("LC_ALL", "C.UTF-8")
                .stderr(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let stderr = process.0.stderr.take().unwrap();
        let (tx, lines) = mpsc::channel();
        let (keys, focus) = mpsc::channel();
        let reader = thread::spawn(move || {
            for line in BufReader::new(stderr).lines() {
                let line = line.unwrap();
                // Focus and frame completion can arrive in either order.
                let keyboard = line.contains("wl_keyboard")
                    && (line.contains(".enter(") || line.contains(".leave("));
                let output = if keyboard { &keys } else { &tx };
                if output.send(line).is_err() {
                    break;
                }
            }
        });
        let mut terminal = Self {
            name,
            process,
            lines,
            focus,
            reader,
            surface: String::new(),
        };
        let root = terminal.wait_for("xdg surface", |line| line.contains(".get_xdg_surface("));
        terminal.surface = root
            .rsplit_once(", ")
            .unwrap()
            .1
            .trim_end_matches(')')
            .to_owned();
        terminal.redraw(None);
        terminal.keyboard(".enter(");
        eprintln!(
            "foot {name}: mapped {}, received a frame and keyboard focus",
            terminal.surface
        );
        terminal
    }

    fn keyboard(&self, event: &str) {
        let line = self.focus.recv_timeout(TIMEOUT).unwrap_or_else(|error| {
            panic!("foot {} awaiting keyboard {event}: {error}", self.name)
        });
        assert!(
            line.contains(event) && line.contains(&self.surface),
            "{line}"
        );
    }

    fn resize_and_close(mut self, input: &Input, width: i32, height: i32) {
        input.send(TestInput::Resize(width, height));
        self.redraw(Some((width, height)));
        input.send(TestInput::Close);
        self.wait_for("close", |line| {
            line.contains("xdg_toplevel") && line.contains(".close()")
        });
        let destroy = format!("{}.destroy()", self.surface);
        self.wait_for("surface destruction", |line| line.contains(&destroy));
        assert!(self.process.0.wait().unwrap().success());
        self.reader.join().unwrap();
        eprintln!(
            "foot {}: acknowledged {width}x{height}, redrew and closed",
            self.name
        );
    }

    fn redraw(&self, size: Option<(i32, i32)>) {
        let configure = match size {
            Some((w, h)) => format!(".configure({w}, {h},"),
            None => ".configure(".to_owned(),
        };
        self.wait_for(&configure, |line| {
            line.contains("xdg_toplevel") && line.contains(&configure)
        });
        let serial = self.wait_for("surface configure", |line| {
            line.contains("xdg_surface") && line.contains(".configure(")
        });
        let ack = format!(".ack_configure({}", serial.rsplit_once('(').unwrap().1);
        self.wait_for(&ack, |line| line.contains(&ack));
        let attach = format!("{}.attach(wl_buffer", self.surface);
        let frame = format!("{}.frame(new id ", self.surface);
        let commit = format!("{}.commit()", self.surface);
        let mut attached = false;
        let mut callback = None;
        self.wait_for("root buffer commit", |line| {
            if let Some((_, id)) = line.split_once(&frame) {
                callback = Some(format!("{}.done(", id.trim_end_matches(')')));
            }
            attached |= line.contains(&attach);
            attached && line.contains(&commit)
        });
        let callback = callback.expect("foot did not request a frame on its root surface");
        self.wait_for(&callback, |line| line.contains(&callback));
    }

    fn wait_for(&self, event: &str, mut matches: impl FnMut(&str) -> bool) -> String {
        let deadline = Instant::now() + TIMEOUT;
        let mut recent = std::collections::VecDeque::new();
        loop {
            let next = deadline
                .checked_duration_since(Instant::now())
                .and_then(|remaining| self.lines.recv_timeout(remaining).ok());
            let Some(line) = next else {
                panic!("foot stopped before {event}:\n{recent:#?}");
            };
            if matches(&line) {
                return line;
            }
            if recent.len() == 12 {
                recent.pop_front();
            }
            recent.push_back(line);
        }
    }
}
