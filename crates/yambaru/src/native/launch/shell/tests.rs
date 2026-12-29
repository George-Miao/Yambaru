use std::io::{Read, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::fs::symlink;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::Command;
use std::time::Duration;
use std::{env, fs};

use compio::runtime::fd::PollFd;
use compio::time::timeout;
use futures_lite::future::poll_once;
use nix::errno::Errno;
use nix::sys::signal::{SIGUSR1, SigSet};
use nix::sys::wait::{WaitPidFlag, waitpid};
use nix::unistd::Pid;
use rustix::io::{FdFlags, fcntl_getfd};
use rustix::process::{PidfdFlags, Signal, pidfd_open, pidfd_send_signal};

use super::*;
use crate::native::launch;

const CASE: [&str; 4] = [
    "--ignored",
    "--exact",
    "native::launch::shell::tests::private_shell",
    "--nocapture",
];
const LIMIT: Duration = Duration::from_secs(5);
const BUS: &str = "unix:path=/synthetic-session-bus";
const FIRST: &str = "panel 'a b' $HOME; *";
const SECOND: &str = "notification client";
const MANAGER: &str = "clipboard manager";
const ORDINARY: &str = "public window";

// The probe reaches an independent barrier without touching WAYLAND_SOCKET.
// Even a failing control must terminate and reap only its own direct child.
#[test]
#[ignore = "requires a private Linux PID namespace and isolated runtime"]
fn shell_shutdown() {
    if let Some(path) = env::var_os("SHELL_PROBE_BARRIER") {
        let _barrier = UnixStream::connect(path).unwrap();
        std::thread::sleep(LIMIT * 2);
        return;
    }
    yambaru::Driver::Polling.runtime().unwrap().block_on(async {
        let mut leaked = Vec::new();
        for phase in [Phase::Starting, Phase::Ready, Phase::Rejected] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("barrier");
            let listener = PollFd::new(UnixListener::bind(&path).unwrap()).unwrap();
            let peer = spawn_blocking(move || {
                let exe = env::current_exe()?.into_os_string().into_string().unwrap();
                let mut command = desktop("desktop-5", &[exe])?;
                command.args([
                    "--ignored",
                    "--exact",
                    "native::launch::shell::tests::shell_shutdown",
                ]);
                command.env("SHELL_PROBE_BARRIER", path);
                connect(command)
            })
            .await
            .unwrap()
            .unwrap();
            let guard = Cleanup::new(&peer.child);
            timeout(LIMIT, listener.read_ready())
                .await
                .unwrap()
                .unwrap();
            let _barrier = listener.accept().unwrap();

            let mut shell = Shell::new("desktop-5", Vec::new(), None);
            shell.state = State::Starting(Role::Shell, spawn_blocking(move || Ok(peer)));
            if !matches!(phase, Phase::Starting) {
                timeout(LIMIT, shell.wait()).await.unwrap();
            }
            if matches!(phase, Phase::Rejected) {
                let mut attempted = false;
                shell.advance(|_, _| {
                    attempted = true;
                    Err(io::ErrorKind::PermissionDenied.into())
                });
                assert!(attempted);
            }
            timeout(LIMIT, shell.settle())
                .await
                .expect("shell shutdown stalled");
            if waitpid(guard.pid, Some(WaitPidFlag::WNOHANG)) != Err(Errno::ECHILD) {
                leaked.push(phase);
            }
        }
        assert!(leaked.is_empty(), "unreaped shell after settle: {leaked:?}");
    });
}

#[derive(Debug)]
enum Phase {
    Starting,
    Ready,
    Rejected,
}

struct Cleanup {
    pid: Pid,
    fd: OwnedFd,
}

impl Cleanup {
    fn new(child: &std::process::Child) -> Self {
        let pid = rustix::process::Pid::from_child(child);
        Self {
            pid: Pid::from_raw(child.id().try_into().unwrap()),
            fd: pidfd_open(pid, PidfdFlags::empty()).unwrap(),
        }
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        if waitpid(self.pid, Some(WaitPidFlag::WNOHANG)) != Err(Errno::ECHILD) {
            let _ = pidfd_send_signal(&self.fd, Signal::KILL);
            while waitpid(self.pid, None) == Err(Errno::EINTR) {}
        }
    }
}

// Re-exec only this test with a synthetic parent environment, never a real
// panel, notification daemon, session bus or compositor socket.
#[test]
#[ignore = "requires an isolated Linux runtime and private procfs"]
fn private_shell() {
    let role = env::args().next_back().unwrap();
    match role.as_str() {
        FIRST | SECOND | MANAGER | ORDINARY => return probe(&role),
        "compositor" => {
            yambaru::Driver::Polling.runtime().unwrap().block_on(async {
                timeout(LIMIT, exercise())
                    .await
                    .expect("shell startup stalled");
            });
            fs::write("complete", []).unwrap();
            return;
        }
        _ => (),
    }
    let dir = tempfile::tempdir().unwrap();
    let exe = env::current_exe().unwrap();
    symlink(&exe, dir.path().join("probe")).unwrap();
    let mut test = Command::new(exe);
    test.args(CASE)
        .args(["--skip", "compositor"])
        .current_dir(dir.path())
        .env_clear()
        .env("HOME", dir.path())
        .env("PATH", dir.path())
        .env("XDG_RUNTIME_DIR", dir.path())
        .env("DBUS_SESSION_BUS_ADDRESS", BUS)
        .env("WAYLAND_SOCKET", "stale")
        .env("DISPLAY", "old")
        .env("XAUTHORITY", "old")
        .env("XAUTHLOCALHOSTNAME", "old")
        .env("WAYLAND_DISPLAY", "old");
    if let Some(path) = env::var_os("LD_LIBRARY_PATH") {
        test.env("LD_LIBRARY_PATH", path);
    }
    assert!(test.status().unwrap().success());
    assert!(dir.path().join("complete").is_file());
}

fn probe(role: &str) {
    assert_eq!(env::var("DBUS_SESSION_BUS_ADDRESS").unwrap(), BUS);
    assert_eq!(env::var("WAYLAND_DISPLAY").unwrap(), "desktop-5");
    for name in ["DISPLAY", "XAUTHORITY", "XAUTHLOCALHOSTNAME"] {
        assert!(env::var_os(name).is_none());
    }
    assert!(!SigSet::thread_get_mask().unwrap().contains(SIGUSR1));
    let sockets: Vec<_> = fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(|fd| {
            let fd = fd.unwrap();
            fs::read_link(fd.path())
                .ok()?
                .to_str()?
                .starts_with("socket:[")
                .then(|| fd.file_name())
        })
        .collect();
    if role == ORDINARY {
        assert!(sockets.is_empty());
        assert!(env::var_os("WAYLAND_SOCKET").is_none());
        fs::write("public", []).unwrap();
        return;
    }
    let fd = env::var_os("WAYLAND_SOCKET").unwrap();
    assert_eq!(sockets.as_slice(), std::slice::from_ref(&fd));
    let fd = fd.to_str().unwrap().parse::<i32>().unwrap();
    assert!(fd >= 3);
    // SAFETY: This probe owns the one socket transferred across exec by
    // connect. Its descriptor was verified open above.
    let mut socket = unsafe { UnixStream::from_raw_fd(fd) };
    assert!(socket.local_addr().unwrap().is_unnamed());
    assert!(socket.peer_addr().unwrap().is_unnamed());
    socket.set_read_timeout(Some(LIMIT)).unwrap();
    socket.write_all(role.as_bytes()).unwrap();
    let mut reply = [0];
    socket.read_exact(&mut reply).unwrap();
    assert_eq!(reply[0], role.as_bytes()[0]);
    fs::write(role, []).unwrap();
}

fn argv(role: &str) -> Arc<[String]> {
    ["probe"]
        .into_iter()
        .chain(CASE)
        .chain(["--skip", role])
        .map(str::to_owned)
        .collect()
}

async fn accept(shell: &mut Shell, expected: &str) -> PollFd<UnixStream> {
    shell.wait().await;
    // Deferred admission, e.g. while covered, must not spin or exec again.
    assert!(poll_once(shell.wait()).await.is_none());
    let mut peer = None;
    shell.advance(|role, socket| {
        assert_eq!(
            role,
            if expected == MANAGER {
                Role::Clipboard
            } else {
                Role::Shell
            }
        );
        assert!(fcntl_getfd(&socket)?.contains(FdFlags::CLOEXEC));
        peer = Some(PollFd::new(socket)?);
        Ok(())
    });
    let peer = peer.unwrap();
    peer.read_ready().await.unwrap();
    peer.set_read_timeout(Some(LIMIT)).unwrap();
    let mut name = vec![0; expected.len()];
    (&*peer).read_exact(&mut name).unwrap();
    assert_eq!(name, expected.as_bytes());
    peer
}

async fn exercise() {
    let commands = vec![argv(FIRST), ["./missing".to_owned()].into(), argv(SECOND)];
    let mut shell = Shell::new("desktop-5", commands, Some(argv(MANAGER)));
    let first = accept(&mut shell, FIRST).await;
    shell.wait().await;
    shell.advance(|_, _| panic!("failed exec granted shell authority"));
    let second = accept(&mut shell, SECOND).await;
    let manager = accept(&mut shell, MANAGER).await;
    assert!(poll_once(shell.wait()).await.is_none());

    // All private pairs remain open across an ordinary launch. Neither end
    // of any of the three connections may be inherited by that child.
    let status = spawn_blocking(|| launch::start("desktop-5", &argv(ORDINARY), None)?.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success() && Path::new("public").is_file());
    (&*manager).write_all(&MANAGER.as_bytes()[..1]).unwrap();
    shell.wait().await;
    assert!(matches!(shell.state, State::Exited));
    assert!(Path::new(MANAGER).is_file());
    (&*second).write_all(&SECOND.as_bytes()[..1]).unwrap();
    shell.clients.pop().unwrap().await.unwrap();
    assert!(Path::new(SECOND).is_file());
    // An admitted client may still be serving when the compositor exits.
    // Retain its reaper in the test so there is no orphan after shutdown.
    let reaped = shell.clients.pop().unwrap();
    shell.settle().await;
    (&*first).write_all(&FIRST.as_bytes()[..1]).unwrap();
    reaped.await.unwrap();
    assert!(Path::new(FIRST).is_file());
}
