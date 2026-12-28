use std::io::{Read, Write};
use std::os::fd::FromRawFd;
use std::os::unix::fs::MetadataExt;
use std::{env, fs};

use compio::time::timeout;
use futures_lite::future::poll_once;
use nix::errno::Errno;
use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
use nix::unistd::Pid;
use rustix::io::fcntl_getfd;
use rustix::process::{PidfdFlags, pidfd_open};

use super::*;
use crate::native::launch;

#[test]
fn locker_program_cannot_use_the_callers_search_path() {
    assert!(command(Path::new("swaylock")).is_err());
}

#[test]
fn repeated_failures_back_off_without_disabling_recovery() {
    let mut locker = Locker::default();
    for millis in [250, 500, 1000, 2000, 4000, 8000, 8000, 8000] {
        let delay = Duration::from_millis(millis);
        let before = Instant::now();
        let State::Retry(deadline) = locker.retry(true) else {
            panic!("missing retry while covered");
        };
        assert!((before + delay..=Instant::now() + delay).contains(&deadline));
    }
    assert!(matches!(locker.retry(false), State::Idle));
}

const CASE: [&str; 4] = [
    "--ignored",
    "--exact",
    "native::launch::locker::tests::private_locker",
    "--nocapture",
];
const LIMIT: Duration = Duration::from_secs(5);
const PROBE: &str = "private-fd-probe";
const ORDINARY: &str = "ordinary-fd-probe:";
const STUBBORN: &str = "blocked-locker-probe";

// Hold the direct child past connection teardown. The fixture has its own
// pidfd so even a failing (old-code) control is cleaned up before reporting.
#[test]
#[ignore = "requires an isolated Linux runtime and private PID namespace"]
fn locker_shutdown() {
    if env::args_os().next().unwrap() == STUBBORN {
        let fd = env::var("WAYLAND_SOCKET").unwrap().parse().unwrap();
        assert!(fd >= 3);
        // SAFETY: The private probe alone owns this endpoint after exec.
        let mut socket = unsafe { UnixStream::from_raw_fd(fd) };
        socket.write_all(b"!").unwrap();
        std::thread::sleep(LIMIT * 2);
        return;
    }
    yambaru::Driver::Polling.runtime().unwrap().block_on(async {
        let mut leaked = Vec::new();
        for phase in [
            Phase::Starting,
            Phase::Ready,
            Phase::Running,
            Phase::Retiring,
        ] {
            let mut peer = spawn_blocking(stubborn).await.unwrap().unwrap();
            let guard = Cleanup::new(&peer.child);
            let mut byte = [0];
            peer.socket.set_read_timeout(Some(LIMIT)).unwrap();
            peer.socket.read_exact(&mut byte).unwrap();
            assert_eq!(byte, *b"!");
            let mut connection = None;
            let state = match phase {
                Phase::Starting => State::Starting(spawn_blocking(move || Ok(peer))),
                Phase::Ready => State::Ready(Ok(peer)),
                Phase::Running => supervise(peer, true, |socket| {
                    connection = Some(socket);
                    Ok(())
                }),
                Phase::Retiring => supervise(peer, false, |_| unreachable!()),
            };
            drop(connection);
            let locker = Locker {
                state,
                ..Locker::default()
            };
            timeout(LIMIT, locker.settle())
                .await
                .expect("locker shutdown stalled");
            if waitpid(guard.pid, Some(WaitPidFlag::WNOHANG)) != Err(Errno::ECHILD) {
                leaked.push(phase);
            }
        }
        assert!(
            leaked.is_empty(),
            "unreaped locker after settle: {leaked:?}"
        );
    });
}

#[derive(Debug)]
enum Phase {
    Starting,
    Ready,
    Running,
    Retiring,
}

fn stubborn() -> io::Result<Peer> {
    let mut probe = command(&env::current_exe()?)?;
    probe.arg0(STUBBORN).args([
        "--ignored",
        "--exact",
        "native::launch::locker::tests::locker_shutdown",
    ]);
    if let Some(path) = env::var_os("LD_LIBRARY_PATH") {
        probe.env("LD_LIBRARY_PATH", path);
    }
    connect(probe)
}

struct Cleanup {
    pid: Pid,
    fd: OwnedFd,
}

impl Cleanup {
    fn new(child: &std::process::Child) -> Self {
        Self {
            pid: Pid::from_raw(child.id().try_into().unwrap()),
            fd: pidfd_open(rustix::process::Pid::from_child(child), PidfdFlags::empty()).unwrap(),
        }
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        loop {
            match waitpid(self.pid, Some(WaitPidFlag::WNOHANG)) {
                Err(Errno::EINTR) => continue,
                Ok(WaitStatus::StillAlive) => {
                    let _ = pidfd_send_signal(&self.fd, Signal::KILL);
                    while waitpid(self.pid, None) == Err(Errno::EINTR) {}
                }
                _ => (),
            }
            break;
        }
    }
}

// Re-exec this exact test, never swaylock. Keep both endpoints alive during
// an ordinary launch, and compare kernel socket identities across exec.
#[test]
#[ignore = "requires an isolated Linux runtime and private procfs"]
fn private_locker() {
    if env::args_os().next().unwrap() == PROBE {
        return private_child();
    }
    if let Some(sockets) = env::args().next_back().unwrap().strip_prefix(ORDINARY) {
        assert!(env::var_os("WAYLAND_SOCKET").is_none());
        for fd in fs::read_dir("/proc/self/fd").unwrap() {
            if let Ok(target) = fs::read_link(fd.unwrap().path()) {
                for inode in sockets.split(',') {
                    assert_ne!(target, Path::new(&format!("socket:[{inode}]")));
                }
            }
        }
        return;
    }
    yambaru::Driver::Polling.runtime().unwrap().block_on(async {
        timeout(LIMIT, exercise())
            .await
            .expect("supervisor stalled");
    });
}

fn private_child() {
    let mask = SigSet::thread_get_mask().unwrap();
    assert!(mask.contains(SIGUSR1));
    assert!(!mask.contains(nix::sys::signal::SIGTERM));
    for key in [
        "PATH",
        "HOME",
        "DISPLAY",
        "XAUTHORITY",
        "XAUTHLOCALHOSTNAME",
        "WAYLAND_DISPLAY",
        "WAYLAND_DEBUG",
    ] {
        assert!(env::var_os(key).is_none());
    }
    let fd = env::var("WAYLAND_SOCKET").unwrap().parse::<i32>().unwrap();
    assert!(fd >= 3);
    let path = format!("/proc/self/fd/{fd}");
    let inode = fs::metadata(path).unwrap().ino();
    // SAFETY: This is the private re-exec above. The sole transferred
    // descriptor is open and owned only by this probe after exec.
    let mut socket = unsafe { UnixStream::from_raw_fd(fd) };
    assert!(socket.local_addr().unwrap().is_unnamed());
    assert!(socket.peer_addr().unwrap().is_unnamed());
    socket.set_read_timeout(Some(LIMIT)).unwrap();
    socket.write_all(&inode.to_ne_bytes()).unwrap();
    let mut byte = [0];
    socket.read_exact(&mut byte).unwrap();
    socket.write_all(&byte).unwrap();
}

async fn exercise() {
    let dir = tempfile::tempdir().unwrap();
    let mut locker = Locker {
        state: State::Starting(spawn_blocking(move || {
            connect(command(&dir.path().join("missing"))?)
        })),
        ..Locker::default()
    };
    locker.wait().await;
    assert!(matches!(
        &locker.state,
        State::Ready(Err(error)) if error.kind() == io::ErrorKind::NotFound
    ));
    let earliest = Instant::now() + FIRST_RETRY;
    locker.state = locker.retry(true);
    locker.wait().await;
    assert!(Instant::now() >= earliest);
    assert!(matches!(locker.state, State::Idle));

    locker.state = State::Starting(spawn_blocking(|| {
        let mut probe = command(&env::current_exe()?)?;
        probe.arg0(PROBE).args(CASE);
        if let Some(path) = env::var_os("LD_LIBRARY_PATH") {
            probe.env("LD_LIBRARY_PATH", path);
        }
        connect(probe)
    }));
    locker.wait().await;
    let State::Ready(result) = locker.state else {
        panic!("missing exec result");
    };
    let peer = result.unwrap();
    let pid = Pid::from_raw(peer.child.id().try_into().unwrap());
    let mut server = None;
    locker.state = supervise(peer, true, |socket| {
        assert!(fcntl_getfd(&socket)?.contains(FdFlags::CLOEXEC));
        server = Some(PollFd::new(socket)?);
        Ok(())
    });
    let server = server.unwrap();
    server.read_ready().await.unwrap();
    let mut socket = &*server;
    socket.set_read_timeout(Some(LIMIT)).unwrap();
    let mut inode = [0; 8];
    socket.read_exact(&mut inode).unwrap();
    let client = u64::from_ne_bytes(inode);
    let endpoint = fs::metadata(format!("/proc/self/fd/{}", socket.as_raw_fd()))
        .unwrap()
        .ino();
    assert_ne!(client, endpoint);
    assert!(poll_once(locker.wait()).await.is_none());

    let status = spawn_blocking(move || {
        let exe = env::current_exe().unwrap();
        let sockets = format!("{ORDINARY}{endpoint},{client}");
        let argv: Vec<_> = [exe.to_str().unwrap()]
            .into_iter()
            .chain(CASE)
            .chain(["--skip", &sockets])
            .map(str::to_owned)
            .collect();
        launch::start("private-test", &argv, None)?.wait()
    })
    .await
    .unwrap()
    .unwrap();
    assert!(status.success());
    socket.write_all(&[42]).unwrap();
    locker.wait().await;
    assert!(matches!(locker.state, State::Exited { admitted: true }));
    // Even a successful exit must leave buffered protocol input readable
    // until the daemon's dispatch, and cannot itself clear the lock.
    let mut reply = [0];
    socket.read_exact(&mut reply).unwrap();
    assert_eq!(reply, [42]);
    assert_eq!(waitpid(pid, Some(WaitPidFlag::WNOHANG)), Err(Errno::ECHILD));
}
