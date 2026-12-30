use std::io::{Read, Write};
use std::os::fd::FromRawFd;
use std::os::unix::process::CommandExt;
use std::time::Duration;
use std::{env, fs};

use compio::time::timeout;
use futures_lite::future::poll_once;
use nix::errno::Errno;
use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
use nix::unistd::Pid;
use rustix::io::{FdFlags, fcntl_getfd};
use rustix::process::{Signal, pidfd_send_signal};

use super::*;
use crate::native::launch::transfer;

const CASE: &str = "native::launch::assist::tests::private_assistance";
const HOST: &str = "assistance-host-probe";
const HELPER: &str = "assistance-child-probe";
const LITERAL: &str = "two words; '$HOME' *";
const LIMIT: Duration = Duration::from_secs(5);
const ID: u64 = 71;
const STALE: &[&str] = &[
    "HOME",
    "PATH",
    "WAYLAND_DISPLAY",
    "WAYLAND_DEBUG",
    "DISPLAY",
    "XAUTHORITY",
    "XLOCAL",
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
    "YAMBARU_PORTAL",
    "YAMBARU_GLOBAL_SHORTCUTS",
    "YAMBARU_LOCKER",
];

#[test]
fn assistance_rejects_lookup_and_relative_paths() {
    for argv in [vec![], vec!["probe".to_owned()], vec!["./probe".to_owned()]] {
        assert_eq!(
            command(&argv).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
}

// Use the test binary for both processes. No real display, session bus,
// helper, input devices or protocol requests participate in this fixture.
#[test]
#[ignore = "requires an isolated Linux runtime, private PID namespace and procfs"]
fn private_assistance() {
    let role = env::args_os().next().unwrap();
    if role == HELPER {
        probe();
    } else if role == HOST {
        yambaru::Driver::Polling.runtime().unwrap().block_on(async {
            timeout(LIMIT, exercise())
                .await
                .expect("assistance supervisor stalled");
        });
        fs::write("complete", []).unwrap();
    } else {
        let dir = tempfile::tempdir().unwrap();
        let mut host = Command::new(env::current_exe().unwrap());
        host.arg0(HOST)
            .args(["--ignored", "--exact", CASE])
            .current_dir(dir.path())
            .env_clear()
            .env("WAYLAND_SOCKET", "stale");
        for name in STALE {
            host.env(name, "stale");
        }
        if let Some(path) = env::var_os("LD_LIBRARY_PATH") {
            host.env("LD_LIBRARY_PATH", path);
        }
        assert!(host.status().unwrap().success());
        assert!(dir.path().join("complete").is_file());
    }
}

fn probe() {
    assert_eq!(env::args().next_back().unwrap(), LITERAL);
    for name in STALE {
        assert!(env::var_os(name).is_none(), "inherited {name}");
    }
    let fd = env::var_os("WAYLAND_SOCKET").unwrap();
    let sockets: Vec<_> = fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(|entry| {
            let entry = entry.unwrap();
            fs::read_link(entry.path())
                .ok()?
                .to_str()?
                .starts_with("socket:[")
                .then(|| entry.file_name())
        })
        .collect();
    assert_eq!(sockets.as_slice(), std::slice::from_ref(&fd));
    let fd = fd.to_str().unwrap().parse::<i32>().unwrap();
    assert!(fd >= 3);
    // SAFETY: This private re-exec owns the only socket above, transferred
    // by the launcher's child hook.
    let mut socket = unsafe { UnixStream::from_raw_fd(fd) };
    assert!(socket.local_addr().unwrap().is_unnamed());
    assert!(socket.peer_addr().unwrap().is_unnamed());
    socket.set_read_timeout(Some(LIMIT)).unwrap();
    socket.write_all(&std::process::id().to_ne_bytes()).unwrap();
    let mut byte = [0];
    socket.read_exact(&mut byte).unwrap();
    assert_eq!(byte, *b"!");
}

fn launch() -> io::Result<(Peer, UnixStream)> {
    let exe = env::current_exe()?.into_os_string().into_string().unwrap();
    let argv = [
        exe.as_str(),
        "--ignored",
        "--exact",
        CASE,
        "--skip",
        LITERAL,
    ]
    .map(str::to_owned);
    let mut probe = command(&argv)?;
    probe.arg0(HELPER);
    if let Some(path) = env::var_os("LD_LIBRARY_PATH") {
        probe.env("LD_LIBRARY_PATH", path);
    }
    let (socket, client) = UnixStream::pair()?;
    let inherited = client.try_clone()?;
    let child = transfer(probe, client)?;
    Ok((Peer { child, socket }, inherited))
}

// Retain both ends independently, so neither a dead owner's inherited
// socket nor an uncooperative live child can be mistaken for a clean exit.
struct Guard {
    pid: Pid,
    fd: PollFd<OwnedFd>,
    socket: UnixStream,
    inherited: UnixStream,
}

impl Guard {
    async fn start() -> (Assist, Self) {
        let (peer, inherited) = spawn_blocking(launch).await.unwrap().unwrap();
        let mut guard = Self {
            pid: Pid::from_raw(peer.child.id().try_into().unwrap()),
            fd: monitor(&peer.child).unwrap(),
            socket: peer.socket.try_clone().unwrap(),
            inherited,
        };
        guard.socket.set_read_timeout(Some(LIMIT)).unwrap();
        let mut pid = [0; 4];
        guard.socket.read_exact(&mut pid).unwrap();
        assert_eq!(u32::from_ne_bytes(pid), peer.child.id());
        let assist = Assist {
            state: State::Starting(ID, spawn_blocking(move || Ok(peer))),
            ..Assist::default()
        };
        (assist, guard)
    }

    fn reaped(&self) {
        assert_eq!(
            waitpid(self.pid, Some(WaitPidFlag::WNOHANG)),
            Err(Errno::ECHILD)
        );
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Ok(WaitStatus::StillAlive) = waitpid(self.pid, Some(WaitPidFlag::WNOHANG)) {
            let _ = pidfd_send_signal(&*self.fd, Signal::KILL);
            while waitpid(self.pid, None) == Err(Errno::EINTR) {}
        }
    }
}

async fn exercise() {
    let mut failed = Assist {
        state: State::Starting(
            ID,
            spawn_blocking(|| connect(command(&["/invalid\0program".to_owned()])?)),
        ),
        ..Assist::default()
    };
    assert_eq!(failed.wait().await, Some(ID));

    let (mut assist, mut guard) = Guard::start().await;
    assert_eq!(assist.wait().await, None);
    let mut admitted = None;
    assert!(assist.admit(|socket, process| {
        assert!(fcntl_getfd(&socket)?.contains(FdFlags::CLOEXEC));
        assert!(fcntl_getfd(&process)?.contains(FdFlags::CLOEXEC));
        admitted = Some((socket, PollFd::new(process)?));
        Ok(())
    }));
    let (mut socket, process) = admitted.unwrap();
    assert!(poll_once(assist.wait()).await.is_none());
    socket.write_all(b"!").unwrap();
    process.read_ready().await.unwrap();
    guard.inherited.write_all(b"?").unwrap();
    assert_eq!(assist.wait().await, Some(ID));
    guard.reaped();

    // The child can finish before exec is collected, while the offer is
    // paused behind a map, or just before the post-dispatch admission.
    enum Exit {
        BeforeExecResult,
        Deferred,
        AtAdmission,
    }
    for phase in [Exit::BeforeExecResult, Exit::Deferred, Exit::AtAdmission] {
        let (mut assist, mut guard) = Guard::start().await;
        if !matches!(phase, Exit::BeforeExecResult) {
            assert_eq!(assist.wait().await, None);
            assert!(poll_once(assist.wait()).await.is_none());
        }
        guard.socket.write_all(b"!").unwrap();
        guard.fd.read_ready().await.unwrap();
        if matches!(phase, Exit::AtAdmission) {
            assert!(!assist.admit(|_, _| panic!("admitted a dead owner")));
        } else {
            assert_eq!(assist.wait().await, Some(ID));
        }
        guard.reaped();
    }

    for phase in [
        Phase::Starting,
        Phase::Stale,
        Phase::Denied,
        Phase::Active,
        Phase::Revoked,
    ] {
        let (mut assist, guard) = Guard::start().await;
        if !matches!(phase, Phase::Starting) {
            assert_eq!(assist.wait().await, None);
        }
        match phase {
            Phase::Starting => (),
            Phase::Stale => assist.stop(),
            Phase::Denied => {
                assert!(!assist.admit(|_, _| Err(io::ErrorKind::PermissionDenied.into())));
            }
            Phase::Active | Phase::Revoked => {
                assert!(assist.admit(|_, _| Ok(())));
                if matches!(phase, Phase::Revoked) {
                    assist.stop();
                    // A delayed exit must not withdraw a successor.
                    assert_eq!(assist.wait().await, None);
                }
            }
        }
        assist.settle().await;
        guard.reaped();
    }
}

enum Phase {
    Starting,
    Stale,
    Denied,
    Active,
    Revoked,
}
