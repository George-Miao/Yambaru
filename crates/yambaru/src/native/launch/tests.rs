use std::fs::{self, File, Permissions};
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use compio::time::timeout;
use nix::errno::Errno;
use nix::sys::signal::{SIGHUP, SIGINT, SIGTERM, SIGUSR1};
use nix::sys::wait::{WaitPidFlag, waitpid};
use nix::unistd::{Pid, getpid, getsid};

use super::*;

#[test]
fn package_search_never_prepends_the_working_directory() {
    for path in [None, Some(OsString::new())] {
        assert_eq!(search_path(path.clone(), None), None);
        assert_eq!(search_path(path, Some("/pkg/bin")), Some("/pkg/bin".into()));
    }
    assert_eq!(
        search_path(Some("/user/bin:/bin".into()), Some("/pkg/bin")),
        Some("/user/bin:/bin:/pkg/bin".into())
    );
}

const CASE: [&str; 4] = [
    "--ignored",
    "--exact",
    "native::launch::tests::desktop_process",
    "--nocapture",
];
const CLIENT: &str = "desktop-probe";
const LITERAL: &str = "a b; '$HOME' *";
const COMPATIBLE: &str = "compatibility enabled";
const SCRATCHPAD: &str = "scratchpad '$HOME'";
const TERMINAL: &str = "terminal child";
const SIGNALS: [Signal; 4] = [SIGTERM, SIGINT, SIGUSR1, SIGHUP];
const DEADLINE: Duration = Duration::from_secs(5);

fn expect_eof(mut socket: UnixStream, expected: &[u8]) {
    socket.set_nonblocking(true).unwrap();
    let mut bytes = Vec::new();
    socket.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, expected);
}

#[test]
fn direct_launch_rejection_closes_peer_at_desktop_capacity() {
    yambaru::Driver::Polling.runtime().unwrap().block_on(async {
        // Fill admission without yielding to any exec worker.
        let launcher = Launcher::new("desk-1", None);
        let empty: Arc<[String]> = [].into();
        for _ in 0..CAPACITY {
            launcher.spawn(empty.clone());
        }
        let (socket, peer) = UnixStream::pair().unwrap();
        let (closed, guard) = UnixStream::pair().unwrap();
        launcher.terminal(empty, peer, guard);
        expect_eof(socket, &[]);
        expect_eof(closed, &[]);
        let mut cx = Context::from_waker(Waker::noop());
        assert!(launcher.poll_exit(&mut cx).is_ready());
        assert!(launcher.poll_exit(&mut cx).is_pending());
    });
}

#[test]
fn cancelling_terminal_launch_wakes_idle_dispatch_and_disconnects_peer() {
    struct Dispatch(async_channel::Sender<()>);

    impl std::task::Wake for Dispatch {
        fn wake(self: Arc<Self>) {
            self.0.try_send(()).unwrap();
        }
    }

    yambaru::Driver::Polling.runtime().unwrap().block_on(async {
        let launcher = Launcher::new("desk-1", None);
        let (guard, peer) = UnixStream::pair().unwrap();
        let held = peer.try_clone().unwrap();
        launcher.terminal([].into(), peer, guard);
        let (tx, rx) = async_channel::bounded(1);
        let waker = Waker::from(Arc::new(Dispatch(tx)));
        let mut cx = Context::from_waker(&waker);
        assert!(launcher.poll_exit(&mut cx).is_pending());

        // Cancel before the exec worker starts. The executor may drop
        // the future on a later turn, so wait for the display wake.
        let task = launcher.starting.take().pop().unwrap();
        assert!(task.cancel().await.is_none());
        timeout(DEADLINE, rx.recv()).await.unwrap().unwrap();
        expect_eof(held, &[]);
        assert!(launcher.poll_exit(&mut cx).is_ready());
    });
}

// Re-exec the test binary privately as both the compositor and its client.
// Never change signal dispositions, environment or fd flags in the test runner.
#[test]
#[ignore = "requires an isolated Linux runtime and private procfs"]
fn desktop_process() {
    if let Some(dir) = env::var_os("YAMBARU_LAUNCH_TEST") {
        let dir = Path::new(&dir);
        if env::args_os().next().unwrap() == CLIENT {
            client(dir);
        } else {
            compositor(dir);
        }
        return;
    }

    let temp = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let dir = temp.path();
    let exe = env::current_exe().unwrap();
    symlink(&exe, dir.join(CLIENT)).unwrap();
    let secret = File::create(dir.join("private")).unwrap();
    let fd = secret.as_raw_fd();
    let mut test = Command::new(exe);
    test.args(CASE)
        .env_clear()
        .env("HOME", dir)
        .env("PATH", dir)
        .env("XDG_RUNTIME_DIR", dir)
        .env("YAMBARU_LAUNCH_TEST", dir)
        .env("TEST_FD", fd.to_string())
        .env("WAYLAND_SOCKET", fd.to_string())
        .env("WAYLAND_DISPLAY", "old")
        .env("DISPLAY", "old")
        .env("XAUTHORITY", "old")
        .env("XAUTHLOCALHOSTNAME", "old")
        .env("XLOCAL", "old")
        .env("XDG_SESSION_TYPE", "tty")
        .env("XDG_CURRENT_DESKTOP", "old");
    if let Some(path) = env::var_os("LD_LIBRARY_PATH") {
        test.env("LD_LIBRARY_PATH", path);
    }
    // SAFETY: Only the forked child's private descriptor flags, dispositions
    // and mask change. The marker file stays open until after the exec.
    unsafe {
        test.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            let ignore = SigAction::new(SigHandler::SigIgn, SaFlags::empty(), SigSet::empty());
            let mut mask = SigSet::empty();
            for signal in SIGNALS {
                mask.add(signal);
                sigaction(signal, &ignore)?;
            }
            mask.thread_block()?;
            Ok(())
        });
    }
    assert!(test.status().unwrap().success());
    // An incorrect --exact selector also exits successfully.
    assert!(dir.join("reaped").is_file());
}

fn compositor(dir: &Path) {
    let fd = env::var("TEST_FD").unwrap();
    assert_eq!(
        fs::read_link(format!("/proc/self/fd/{fd}")).unwrap(),
        dir.join("private")
    );
    let mask = SigSet::thread_get_mask().unwrap();
    assert!(SIGNALS.into_iter().all(|signal| mask.contains(signal)));
    yambaru::Driver::Polling.runtime().unwrap().block_on(async {
        // Reserve only fixture listeners. Never start a server, connect to
        // any X display or inspect the contents of an authority file.
        let base = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let bridge = xwayland::fixture(base.path()).unwrap();
        exercise(dir, Some(&bridge), COMPATIBLE).await;
        exercise(dir, Some(&bridge), SCRATCHPAD).await;
        exercise(dir, Some(&bridge), TERMINAL).await;
        bridge.settle().await.unwrap();
        for name in ["DISPLAY", "XAUTHORITY", "XAUTHLOCALHOSTNAME"] {
            assert!(env::var_os(name).unwrap() == "old");
        }
        exercise(dir, None, LITERAL).await;
    });
    fs::write(dir.join("reaped"), []).unwrap();
}

async fn exercise(dir: &Path, bridge: Option<&Xwayland>, argument: &str) {
    let release = dir.join("release");
    let listener = UnixListener::bind(&release).unwrap();
    listener.set_nonblocking(true).unwrap();
    let listener = PollFd::new(listener).unwrap();
    let launcher = Launcher::new("desk-1", bridge);
    let clients = launcher.clients.clone();
    let exits = launcher.exits.clone();
    let missing = [dir.join("missing").display().to_string()].into();
    let argv = [CLIENT]
        .into_iter()
        .chain(CASE)
        .chain(["--skip", argument])
        .map(str::to_owned)
        .collect();
    let mut scratchpad = None;
    let mut terminal = None;
    match argument {
        SCRATCHPAD => {
            let (failure, invalid) = UnixStream::pair().unwrap();
            let (socket, peer) = UnixStream::pair().unwrap();
            launcher.scratchpad(missing, invalid);
            launcher.scratchpad(argv, peer);
            scratchpad = Some((failure, socket));
        }
        TERMINAL => {
            // Keep a duplicate of the inherited endpoint. Only dropping
            // the guard (here the server socket) can give it EOF.
            let launch = |command| {
                let (guard, peer) = UnixStream::pair().unwrap();
                let held = peer.try_clone().unwrap();
                launcher.terminal(command, peer, guard);
                held
            };
            terminal = Some((launch(missing), launch(argv)));
        }
        _ => {
            launcher.spawn(missing);
            launcher.spawn(argv);
        }
    }
    timeout(DEADLINE, async {
        // Settlement must not wait on the live client. Only after it
        // completes do we release the client and await its own reaper.
        launcher.settle().await;
        listener.read_ready().await.unwrap();
        let barrier = listener.accept().unwrap();
        if let Some((failure, socket)) = scratchpad {
            // The probe closed its Wayland connection before reaching the
            // barrier. Neither the worker nor the reaper may keep it alive.
            expect_eof(failure, &[]);
            expect_eof(socket, SCRATCHPAD.as_bytes());
        }
        let held = terminal.map(|(failure, mut peer)| {
            expect_eof(failure, &[]);
            let mut cx = Context::from_waker(Waker::noop());
            assert!(exits.poll(&mut cx).is_ready());
            assert!(exits.poll(&mut cx).is_pending());
            peer.set_nonblocking(true).unwrap();
            assert_eq!(
                peer.read(&mut [0]).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
            peer
        });
        drop(barrier);
        if let Some(peer) = held {
            // No other Wayland traffic or reaper join drives this wake.
            std::future::poll_fn(|cx| exits.poll(cx)).await;
            expect_eof(peer, &[]);
        }
        for task in clients.take() {
            task.await.unwrap();
        }
    })
    .await
    .expect("launch or child reaping stalled");
    let pid = fs::read_to_string(dir.join("exited"))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(
        waitpid(Pid::from_raw(pid), Some(WaitPidFlag::WNOHANG)),
        Err(Errno::ECHILD)
    );
    fs::remove_file(dir.join("exited")).unwrap();
    fs::remove_file(release).unwrap();
}

fn client(dir: &Path) {
    let argument = env::args_os().next_back().unwrap();
    if argument == COMPATIBLE {
        assert!(env::var("DISPLAY").unwrap().starts_with(':'));
        assert!(Path::new(&env::var_os("XAUTHORITY").unwrap()).is_absolute());
    } else {
        assert!(argument == LITERAL || argument == SCRATCHPAD || argument == TERMINAL);
        assert!(env::var_os("DISPLAY").is_none());
        assert!(env::var_os("XAUTHORITY").is_none());
    }
    assert_eq!(env::var("WAYLAND_DISPLAY").unwrap(), "desk-1");
    assert_eq!(env::var("XDG_SESSION_TYPE").unwrap(), "wayland");
    assert_eq!(env::var("XDG_CURRENT_DESKTOP").unwrap(), "Yambaru");
    assert_eq!(env::var("XDG_SESSION_DESKTOP").unwrap(), "yambaru");
    assert_eq!(PathBuf::from(env::var_os("XDG_RUNTIME_DIR").unwrap()), dir);
    assert!(env::var_os("XAUTHLOCALHOSTNAME").is_none());
    let entries = fs::read_dir("/proc/self/fd").unwrap();
    let mut sockets = entries.filter_map(|fd| {
        let fd = fd.unwrap();
        fs::read_link(fd.path())
            .ok()?
            .as_os_str()
            .as_encoded_bytes()
            .starts_with(b"socket:[")
            .then(|| fd.file_name())
    });
    if argument == SCRATCHPAD || argument == TERMINAL {
        assert!(env::var_os("XLOCAL").is_none());
        let fd = env::var_os("WAYLAND_SOCKET").unwrap();
        assert_eq!(sockets.next().as_ref(), Some(&fd));
        let fd = fd.to_str().unwrap().parse::<i32>().unwrap();
        assert!(fd >= 3);
        // SAFETY: This isolated probe owns the socket inherited at exec.
        // Its descriptor was verified open above.
        let mut peer = unsafe { UnixStream::from_raw_fd(fd) };
        if argument == SCRATCHPAD {
            peer.write_all(SCRATCHPAD.as_bytes()).unwrap();
        }
    } else {
        assert!(env::var_os("WAYLAND_SOCKET").is_none());
    }
    assert!(sockets.next().is_none());
    assert_eq!(getsid(None).unwrap(), getpid());
    for fd in 0..3 {
        assert_eq!(
            fs::read_link(format!("/proc/self/fd/{fd}")).unwrap(),
            Path::new("/dev/null")
        );
    }
    let fd = env::var("TEST_FD").unwrap();
    assert_ne!(
        fs::read_link(format!("/proc/self/fd/{fd}")).ok(),
        Some(dir.join("private"))
    );
    let status = fs::read_to_string("/proc/thread-self/status").unwrap();
    for name in ["SigBlk:", "SigIgn:"] {
        let value = status
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .unwrap();
        let bits = u64::from_str_radix(value.trim(), 16).unwrap();
        for signal in SIGNALS {
            assert_eq!(bits & (1 << (signal as i32 - 1)), 0);
        }
    }
    let mut release = UnixStream::connect(dir.join("release")).unwrap();
    release.set_read_timeout(Some(DEADLINE)).unwrap();
    assert_eq!(release.read(&mut [0]).unwrap(), 0);
    fs::write(dir.join("exited"), getpid().as_raw().to_string()).unwrap();
}
