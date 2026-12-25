use std::env;
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::process::{Pid, PidfdFlags, Signal, kill_process_group, pidfd_open};
use yambaru::{Backend, Driver, TestInput};
use yambaru_harness::{ClientEvent as Event, XdgClient};

pub(super) const TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const BTN_LEFT: u32 = 0x110;
pub(super) const DISPLAY: &str = "child";
pub(super) const IPC: &str = "control.sock";

// Re-exec rather than mutating the multithreaded test runner's process environment.
// Check a completion marker as well as exit status: --exact accepts zero tests.
pub(super) fn isolated(name: &str, launch: fn(&Path, &Path) -> Command, run: impl FnOnce(&Path)) {
    if let Some(runtime) = env::var_os("YAMBARU_S01_RUNTIME") {
        let runtime = Path::new(&runtime);
        assert_eq!(runtime, Path::new(&env::var_os("XDG_RUNTIME_DIR").unwrap()));
        run(runtime);
        fs::write(runtime.join("passed"), name).unwrap();
        return;
    }
    let directory = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let runtime = directory.path();
    let mut child = launch(runtime, &env::current_exe().unwrap())
        .args(["--ignored", "--exact", name, "--nocapture"])
        .env("YAMBARU_S01_RUNTIME", runtime)
        .env("XDG_RUNTIME_DIR", runtime)
        .env("XDG_CONFIG_HOME", runtime)
        .env("XDG_CACHE_HOME", runtime)
        .env("HOME", runtime)
        .env("YAMBARU_SOCKET", runtime.join(IPC))
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DEBUG")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .stdin(Stdio::null())
        .process_group(0)
        .spawn()
        .unwrap();
    let pid = Pid::from_child(&child);
    let result = pidfd_open(pid, PidfdFlags::empty()).and_then(|fd| {
        let mut fds = [PollFd::new(&fd, PollFlags::IN)];
        poll(
            &mut fds,
            Some(&Timespec {
                tv_sec: 40,
                tv_nsec: 0,
            }),
        )
    });
    // Keep the group leader unreaped until all descendants have been signalled.
    let _ = kill_process_group(pid, Signal::KILL);
    let status = child.wait().unwrap();
    assert_eq!(result.unwrap(), 1, "{name} exceeded its process deadline");
    assert!(status.success(), "{name}: {status}");
    assert_eq!(fs::read_to_string(runtime.join("passed")).unwrap(), name);
}

pub(super) struct Input(async_channel::Sender<TestInput>);

impl Input {
    pub(super) fn send(&self, event: TestInput) {
        self.0.try_send(event).expect("session input stalled");
    }
}

pub(super) fn session<T>(
    runtime: &Path,
    driver: Driver,
    backend: Backend,
    run: impl FnOnce(&Input) -> T,
) -> T {
    let (tx, rx) = async_channel::bounded(16);
    let (shutdown, stop) = async_channel::bounded::<()>(1);
    let (ready, started) = mpsc::channel();
    let server = thread::spawn(move || {
        yambaru::run_test(
            driver,
            backend,
            DISPLAY,
            rx,
            || ready.send(()).unwrap(),
            async {
                let _ = stop.recv().await;
            },
        )
    });
    match started.recv_timeout(TIMEOUT) {
        Ok(()) => (),
        Err(mpsc::RecvTimeoutError::Disconnected) => panic!("startup failed: {:?}", server.join()),
        Err(mpsc::RecvTimeoutError::Timeout) => panic!("session startup timed out"),
    }
    let input = Input(tx);
    let result = run(&input);
    shutdown.close();
    server.join().unwrap().unwrap();
    for name in [DISPLAY, "child.lock", IPC] {
        assert!(!runtime.join(name).exists(), "leaked {name} socket");
    }
    eprintln!("{driver:?}: session completed and sockets retired");
    result
}

// Preserve unrelated events from the same dispatch batch. In particular a
// buffer release can legally accompany a configure, callback or sync reply.
pub(super) struct Client {
    name: &'static str,
    pub(super) client: XdgClient,
    pub(super) pending: Vec<Event>,
    last: u64,
}

impl Client {
    pub(super) fn new(runtime: &Path, name: &'static str) -> Self {
        let client = XdgClient::connect(&runtime.join(DISPLAY), name).unwrap();
        let mut window = Self {
            name,
            client,
            pending: Vec::new(),
            last: 0,
        };
        window.configure(640, 480);
        window
    }

    pub(super) fn take(&mut self, label: &str, matches: impl Fn(&Event) -> bool) -> Event {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(index) = self.pending.iter().position(&matches) {
                // Keep releases for exact accounting when the client closes.
                if let event @ Event::Released(_) = self.pending[index] {
                    return event;
                }
                return self.pending.remove(index);
            }
            let batch = self
                .client
                .dispatch_until(deadline)
                .unwrap_or_else(|error| {
                    panic!(
                        "{} waiting for {label}: {error}; pending {:?}",
                        self.name, self.pending
                    )
                });
            self.pending.extend_from_slice(batch);
        }
    }

    pub(super) fn expect(&mut self, event: Event) {
        self.take(&format!("{event:?}"), |e| *e == event);
    }

    pub(super) fn left_button(&mut self, down: bool, stamp: u32) -> u32 {
        let event = self.take("left button", |event| matches!(event, Event::Button { .. }));
        let Event::Button {
            button,
            pressed,
            time,
            serial,
        } = event
        else {
            unreachable!()
        };
        assert_eq!((button, pressed, time), (BTN_LEFT, down, stamp));
        serial
    }

    pub(super) fn configure(&mut self, w: i32, h: i32) {
        self.take(
            &format!("configure {w}x{h}"),
            |e| matches!(*e, Event::Configure { width, height, .. } if (width, height) == (w, h)),
        );
    }

    pub(super) fn output(&mut self) -> u32 {
        let Event::EnteredOutput(id) = self.take("output enter", |event| {
            matches!(event, Event::EnteredOutput(_))
        }) else {
            unreachable!()
        };
        id
    }

    pub(super) fn sync(&mut self) {
        self.pending
            .extend_from_slice(self.client.roundtrip().unwrap());
    }

    pub(super) fn present(&mut self, w: i32, h: i32) -> u64 {
        self.last = self.client.commit(w, h).unwrap();
        self.expect(Event::Frame(self.last));
        self.last
    }

    pub(super) fn close(mut self, input: &Input) {
        input.send(TestInput::Close);
        self.expect(Event::Close);
        self.pending.extend(self.client.close().unwrap());
        for id in 1..=self.last {
            let releases = self
                .pending
                .iter()
                .filter(|event| **event == Event::Released(id))
                .count();
            assert_eq!(releases, 1, "{} buffer {id} release count", self.name);
        }
        assert!(!self.pending.iter().any(|e| matches!(e, Event::Frame(_))));
    }
}
