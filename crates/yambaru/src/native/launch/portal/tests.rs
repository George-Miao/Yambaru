use std::fs;
use std::io::IoSlice;
use std::net::Shutdown;
use std::os::fd::{AsFd, FromRawFd};
use std::os::unix::net::UnixListener;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;

use compio::time::timeout;
use futures_lite::future::poll_once;
use nix::errno::Errno;
use nix::sys::wait::{WaitPidFlag, waitpid};
use nix::unistd::Pid;
use rustix::io::{FdFlags, dup, fcntl_setfd};
use rustix::net::{SendAncillaryBuffer, SendAncillaryMessage, SendFlags, sendmsg};

use super::*;

const CASE: &str = "native::launch::portal::tests::portal_lifecycle";
const SESSION: &str = "portal-session-probe";
const BROKER: &str = "portal-peer-probe";
const FRONTEND: &str = "portal-frontend-probe";
const STREAM: u32 = 0x7654_3210;
const LIMIT: Duration = Duration::from_secs(8);

#[test]
fn both_services_require_fixed_absolute_programs() {
    let broker = Some("/synthetic/broker");
    let frontend = Some("/synthetic/frontend");
    let programs = Programs::new(broker, frontend).unwrap();
    assert_eq!(programs.broker, Path::new("/synthetic/broker"));
    assert_eq!(programs.frontend, Path::new("/synthetic/frontend"));

    let unsupported = |broker, frontend| {
        let Err(error) = Programs::new(broker, frontend) else {
            panic!("accepted an unfixed portal executable")
        };
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    };
    unsupported(None, None);
    for bad in [None, Some(""), Some("portal"), Some("./portal")] {
        unsupported(bad, frontend);
        unsupported(broker, bad);
    }
}

// Only re-exec this test binary, never the installed services or a real bus.
#[test]
#[ignore = "requires a private Linux runtime and procfs"]
fn portal_lifecycle() {
    let role = env::args_os().next().unwrap();
    if role == BROKER || role == FRONTEND {
        probe(role == FRONTEND);
    } else if role == SESSION {
        yambaru::Driver::Polling.runtime().unwrap().block_on(async {
            timeout(LIMIT, exercise()).await.expect("portal stalled");
        });
    } else {
        let dir = tempfile::tempdir().unwrap();
        let mut session = Command::new(env::current_exe().unwrap());
        session
            .env_clear()
            .env("HOME", dir.path())
            .env("XDG_RUNTIME_DIR", dir.path())
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/absent")
            .env("XDG_DATA_DIRS", "/synthetic")
            .env("DISPLAY", ":99")
            .env("XAUTHORITY", "stale")
            .env("WAYLAND_SOCKET", "99")
            .env("WAYLAND_DEBUG", "1")
            .env("NOTIFY_SOCKET", "stale")
            .env("YAMBARU_PORTAL", "stale");
        assert!(reexec(session, SESSION).status().unwrap().success());
    }
}

fn reexec(mut command: Command, role: &str) -> Command {
    command.arg0(role).args(["--ignored", "--exact", CASE]);
    if let Some(path) = env::var_os("LD_LIBRARY_PATH") {
        command.env("LD_LIBRARY_PATH", path);
    }
    command
}

async fn exercise() {
    let listener = UnixListener::bind(ack()).unwrap();
    // Only the sterile session re-exec has this intentionally inheritable fd.
    fcntl_setfd(&listener, FdFlags::empty()).unwrap();
    let listener = PollFd::new(listener).unwrap();
    let programs = Programs::new(Some("/broker"), Some("/frontend")).unwrap();
    let mut portal = Portal::configured("cast-1", programs);
    assert!(matches!(portal.reconcile(false, 1, false), Change::None));
    assert!(poll_once(portal.wait()).await.is_none());

    // A stop and immediate resume while exec was in flight must discard
    // the stale completion, even if the seat is ready again at admission.
    begin(&mut portal, 1);
    portal.wait().await;
    let stale = running(&portal.backend);
    assert!(matches!(portal.reconcile(true, 2, false), Change::None));
    portal.wait().await;
    reaped(stale);
    let State::Retry(deadline) = portal.state else {
        panic!("replacement started without backoff");
    };
    assert!(matches!(portal.reconcile(true, 2, false), Change::None));
    portal.wait().await;
    assert!(Instant::now() >= deadline);

    let (mut socket, bad) = admit(&mut portal, 2).await;
    socket.write_all(b"0").unwrap();
    portal.wait().await;
    assert!(matches!(portal.reconcile(true, 2, true), Change::Revoke));
    portal.wait().await;
    reaped(bad);
    portal.wait().await;

    let (mut socket, broker) = admit(&mut portal, 2).await;
    assert!(matches!(portal.reconcile(true, 2, true), Change::None));
    assert!(poll_once(portal.wait()).await.is_none());
    socket.write_all(b"1").unwrap();
    portal.wait().await;
    assert!(matches!(portal.reconcile(true, 2, true), Change::Frontend));
    let command = portal.command(&env::current_exe().unwrap(), true);
    portal.desktop = Process::frontend(reexec(command, FRONTEND));
    portal.wait().await;
    listener.accept_ready().await.unwrap();
    let (mut proof, _) = listener.accept().unwrap();
    let frontend = read_pid(&mut proof);
    assert_eq!(frontend, running(&portal.desktop));

    // The existing ordinary frontend survives broker revocation. It is
    // never given a second launch, even after a new positive handshake.
    assert!(matches!(portal.reconcile(false, 3, false), Change::None));
    portal.wait().await;
    reaped(broker);
    portal.wait().await;
    assert!(poll_once(portal.wait()).await.is_none());
    let (mut socket, next) = admit(&mut portal, 3).await;
    assert!(!portal.switch(STREAM));
    socket.write_all(b"1").unwrap();
    portal.wait().await;
    assert!(matches!(portal.reconcile(true, 3, true), Change::None));
    assert_eq!(running(&portal.desktop), frontend);

    assert!(portal.switch(STREAM));
    socket.write_all(b"S").unwrap();
    let mut reply = [0];
    socket.read_exact(&mut reply).unwrap();
    assert_eq!(reply, *b"S");

    // Only the active epoch may admit the child's private dialog socket.
    socket.write_all(b"?").unwrap();
    portal.wait().await;
    let Change::Chooser(mut dialog) = portal.reconcile(true, 3, true) else {
        panic!("no chooser")
    };
    let mut marker = [0];
    dialog.read_exact(&mut marker).unwrap();
    assert_eq!(marker, *b"D");
    assert!(matches!(portal.reconcile(true, 3, true), Change::None));
    socket.write_all(b"?").unwrap();
    portal.wait().await;
    assert!(matches!(portal.reconcile(true, 4, true), Change::Revoke));
    portal.wait().await;
    reaped(next);
    portal.wait().await;

    // The probe closes the read half before acknowledging on the test peer.
    let (mut socket, lost) = admit(&mut portal, 4).await;
    socket.write_all(b"1").unwrap();
    portal.wait().await;
    socket.write_all(b"X").unwrap();
    socket.read_exact(&mut reply).unwrap();
    assert_eq!(reply, *b"X");
    assert!(!portal.switch(STREAM));
    portal.wait().await;
    reaped(lost);
    assert_eq!(running(&portal.desktop), frontend);
    portal.shutdown().await.unwrap();
    reaped(frontend);
}

fn begin(portal: &mut Portal, epoch: u64) {
    assert!(matches!(
        portal.reconcile(true, epoch, false),
        Change::Start
    ));
    let command = portal.command(&env::current_exe().unwrap(), false);
    portal.backend = Process::broker(reexec(command, BROKER));
}

async fn admit(portal: &mut Portal, epoch: u64) -> (UnixStream, Pid) {
    begin(portal, epoch);
    portal.wait().await;
    let Change::Admit(mut socket) = portal.reconcile(true, epoch, false) else {
        panic!("did not receive a private peer")
    };
    let pid = read_pid(&mut socket);
    assert_eq!(pid, running(&portal.backend));
    // The child has reached the protocol barrier. Discard libtest's own
    // startup banner before allowing the probe to emit the readiness byte.
    let State::Admitted { control, .. } = &portal.state else {
        unreachable!()
    };
    loop {
        match (&**control).read(&mut [0; 256]) {
            Ok(0) => panic!("control socket closed"),
            Ok(_) => (),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
            Err(error) => panic!("{error}"),
        }
    }
    (socket, pid)
}

fn running(process: &Process) -> Pid {
    let Process::Running { child, .. } = process else {
        panic!("expected a supervised direct child")
    };
    Pid::from_raw(child.id().try_into().unwrap())
}

fn read_pid(socket: &mut UnixStream) -> Pid {
    socket.set_read_timeout(Some(LIMIT)).unwrap();
    let mut id = [0; 4];
    socket.read_exact(&mut id).unwrap();
    Pid::from_raw(i32::from_ne_bytes(id))
}

fn reaped(pid: Pid) {
    assert_eq!(waitpid(pid, Some(WaitPidFlag::WNOHANG)), Err(Errno::ECHILD));
}

fn ack() -> PathBuf {
    PathBuf::from(env::var_os("XDG_RUNTIME_DIR").unwrap()).join("frontend")
}

fn probe(ordinary: bool) {
    for key in [
        "WAYLAND_DEBUG",
        "DISPLAY",
        "XAUTHORITY",
        "NOTIFY_SOCKET",
        "YAMBARU_PORTAL",
    ] {
        assert!(env::var_os(key).is_none());
    }
    assert!(env::var("WAYLAND_DISPLAY").unwrap() == "cast-1");
    assert!(env::var("XDG_CURRENT_DESKTOP").unwrap() == "Yambaru");
    assert!(env::var("DBUS_SESSION_BUS_ADDRESS").unwrap() == "unix:path=/absent");
    let sockets = fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(|fd| fs::read_link(fd.unwrap().path()).ok())
        .filter(|path| path.as_os_str().as_encoded_bytes().starts_with(b"socket:"))
        .count();
    let mut socket = if ordinary {
        assert_eq!(sockets, 0);
        assert!(env::var_os("WAYLAND_SOCKET").is_none());
        assert!(env::var("XDG_DATA_DIRS").unwrap() == "/synthetic");
        UnixStream::connect(ack()).unwrap()
    } else {
        assert_eq!(sockets, 2);
        assert!(env::var_os("XDG_DATA_DIRS").is_none());
        let fd = env::var("WAYLAND_SOCKET").unwrap().parse().unwrap();
        assert!(fd >= 3);
        // SAFETY: Only this private re-exec adopts the single endpoint
        // transferred by connect. Neither libtest nor a real service uses it.
        unsafe { UnixStream::from_raw_fd(fd) }
    };
    socket.set_read_timeout(Some(LIMIT)).unwrap();
    socket.write_all(&std::process::id().to_ne_bytes()).unwrap();
    if !ordinary {
        let mut byte = [0];
        socket.read_exact(&mut byte).unwrap();
        let mut control = UnixStream::from(dup(io::stdout()).unwrap());
        control.write_all(&byte).unwrap();
        while socket.read_exact(&mut byte).is_ok() {
            if byte == *b"S" {
                control.set_nonblocking(true).unwrap();
                let mut id = [0; 4];
                control.read_exact(&mut id).unwrap();
                assert_eq!(u32::from_ne_bytes(id), STREAM);
                let error = control.read(&mut [0]).unwrap_err();
                assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
                socket.write_all(&byte).unwrap();
                continue;
            }
            if byte == *b"X" {
                control.shutdown(Shutdown::Read).unwrap();
                socket.write_all(&byte).unwrap();
                continue;
            }
            assert_eq!(byte, *b"?");
            let (mut client, server) = UnixStream::pair().unwrap();
            client.write_all(b"D").unwrap();
            let fds = [server.as_fd()];
            let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
            let mut ancillary = SendAncillaryBuffer::new(&mut space);
            assert!(ancillary.push(SendAncillaryMessage::ScmRights(&fds)));
            assert_eq!(
                sendmsg(
                    &control,
                    &[IoSlice::new(b"C")],
                    &mut ancillary,
                    SendFlags::empty()
                )
                .unwrap(),
                1
            );
        }
        return;
    }
    // Keep both direct children alive through settlement, without depending
    // on any other processes or on an external user session.
    let _ = socket.read(&mut [0]);
}
