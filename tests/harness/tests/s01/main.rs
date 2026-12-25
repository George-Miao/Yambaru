use std::env;
use std::fs::{self, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;
use rustix::process::{Pid, PidfdFlags, Signal, kill_process_group, pidfd_open};
use yambaru::{Backend, Driver, TestInput};

mod foot;
mod headless;
mod ipc;

const TIMEOUT: Duration = Duration::from_secs(5);
const DISPLAY: &str = "child";
const IPC: &str = "control.sock";

#[test]
#[ignore = "requires the pinned shell and YAM_BIN; run cargo xtask verify S01"]
fn two_clients() {
    isolated(
        "two_clients",
        |_, exe| Command::new(exe),
        |runtime| {
            let run = |driver| {
                session(runtime, driver, Backend::Headless, |input| {
                    let subscription = ipc::exercise(input);
                    headless::run(runtime, input, &subscription);
                    subscription
                })
                .finish();
            };
            run(Driver::Polling);
            match Driver::IoUring.runtime() {
                Ok(driver) => assert!(driver.driver_type().is_iouring()),
                Err(error)
                    if matches!(
                        Errno::from_io_error(&error),
                        Some(Errno::PERM | Errno::ACCESS | Errno::NOSYS)
                    ) =>
                {
                    eprintln!("io_uring unavailable: {error}");
                    return;
                }
                Err(error) => panic!("io_uring startup failed: {error}"),
            }
            run(Driver::IoUring);
        },
    );
}

#[test]
#[ignore = "requires Weston, foot and pinned fonts; run cargo xtask verify S01"]
fn nested_foot() {
    isolated("nested_foot", foot::weston, |runtime| {
        assert_eq!(env::var("WAYLAND_DISPLAY").unwrap(), "parent");
        session(runtime, Driver::Auto, Backend::Nested, foot::run);
    });
}

// Re-exec rather than mutating the multithreaded test runner's process environment.
// Check a completion marker as well as exit status: --exact accepts zero tests.
fn isolated(name: &str, launch: fn(&Path, &Path) -> Command, run: impl FnOnce(&Path)) {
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

struct Input(async_channel::Sender<TestInput>);

impl Input {
    fn send(&self, event: TestInput) {
        self.0.try_send(event).expect("session input stalled");
    }
}

fn session<T>(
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

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
