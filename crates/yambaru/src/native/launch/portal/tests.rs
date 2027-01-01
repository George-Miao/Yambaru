use std::fs;
use std::io::IoSlice;
use std::net::Shutdown;
use std::os::fd::{AsFd, BorrowedFd, FromRawFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;

use compio::time::timeout;
use futures_lite::future::poll_once;
use nix::errno::Errno;
use nix::sys::wait::{WaitPidFlag, waitpid};
use nix::unistd::Pid;
use rustix::io::{FdFlags, dup, fcntl_getfd, fcntl_setfd};
use rustix::net::{
    SendAncillaryBuffer, SendAncillaryMessage, SendFlags, SocketFlags, recv, send, sendmsg,
    socketpair,
};

use super::*;

const CASE: &str = "native::launch::portal::tests::portal_lifecycle";
const SESSION: &str = "portal-session-probe";
const BROKER: &str = "portal-peer-probe";
const FRONTEND: &str = "portal-frontend-probe";
const SHORTCUTS: &str = "portal-shortcuts-probe";
const STREAM: u32 = 0x7654_3210;
const LIMIT: Duration = Duration::from_secs(8);

#[test]
fn both_services_require_fixed_absolute_programs() {
    let capture = Some("/synthetic/broker");
    let shortcuts = Some("/synthetic/shortcuts");
    let frontend = Some("/synthetic/frontend");
    assert!(
        Programs::new(false, false, None, None, None)
            .unwrap()
            .is_none()
    );
    for (cast, keys) in [(true, false), (false, true), (true, true)] {
        let programs = Programs::new(
            cast,
            keys,
            capture.filter(|_| cast),
            shortcuts.filter(|_| keys),
            frontend,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            programs.capture,
            cast.then(|| Path::new("/synthetic/broker"))
        );
        assert_eq!(
            programs.shortcuts,
            keys.then(|| Path::new("/synthetic/shortcuts"))
        );
        assert_eq!(programs.frontend, Path::new("/synthetic/frontend"));

        let unsupported = |capture, shortcuts, frontend, feature| {
            let Err(error) = Programs::new(cast, keys, capture, shortcuts, frontend) else {
                panic!("accepted an unfixed portal executable")
            };
            assert_eq!(error.kind(), io::ErrorKind::Unsupported);
            assert_eq!(
                error.to_string(),
                format!("desktop.{feature} requires the packaged portal support")
            );
        };
        for bad in [None, Some(""), Some("portal"), Some("./portal")] {
            if cast {
                unsupported(bad, shortcuts, frontend, "screencast");
                unsupported(capture, shortcuts, bad, "screencast");
            }
            if keys {
                unsupported(capture, bad, frontend, "global_shortcuts");
                if !cast {
                    unsupported(capture, shortcuts, bad, "global_shortcuts");
                }
            }
        }
    }
}

#[test]
fn rejects_crossed_channels_and_ambiguous_grants() {
    let (mut sender, receiver) = UnixStream::pair().unwrap();
    let (grant, _peer) = packets();
    let (stream, _other) = UnixStream::pair().unwrap();
    for (kind, tag, fd) in [
        (Kind::Capture, b'G', grant.as_fd()),
        (Kind::Capture, b'C', grant.as_fd()),
        (Kind::Shortcuts, b'C', stream.as_fd()),
        (Kind::Shortcuts, b'G', stream.as_fd()),
    ] {
        offer(&sender, tag, &[fd]);
        assert!(receive(&receiver, kind).is_none());
    }
    sender.write_all(b"G").unwrap();
    assert!(receive(&receiver, Kind::Shortcuts).is_none());
    offer(&sender, b'G', &[grant.as_fd(), grant.as_fd()]);
    assert!(receive(&receiver, Kind::Shortcuts).is_none());
    let (blocking, _) = socketpair(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )
    .unwrap();
    offer(&sender, b'G', &[blocking.as_fd()]);
    assert!(receive(&receiver, Kind::Shortcuts).is_none());
}

// Only re-exec this test binary, never the installed services or a real bus.
#[test]
#[ignore = "requires a private Linux runtime and procfs"]
fn portal_lifecycle() {
    let role = env::args_os().next().unwrap();
    if role == BROKER || role == FRONTEND || role == SHORTCUTS {
        probe(role == FRONTEND, role == SHORTCUTS);
    } else if role == SESSION {
        yambaru::runtime().unwrap().block_on(async {
            timeout(LIMIT, exercise()).await.expect("portal stalled");
        });
    } else {
        let dir = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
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
            .env("YAMBARU_GLOBAL_SHORTCUTS", "stale")
            .env("YAMBARU_PORTAL", "stale")
            .env("YAMBARU_SHORTCUT_PORTAL", "stale");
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
    exercise_shortcuts(&listener).await;
    let mut portal = configured(true, false);
    assert!(matches!(
        capture(&mut portal).reconcile(false, 1, false),
        Change::None
    ));
    assert!(poll_once(portal.wait()).await.is_none());

    // A stop and immediate resume while exec was in flight must discard
    // the stale completion, even if the seat is ready again at admission.
    begin(&mut portal, 1);
    portal.wait().await;
    let stale = running(&capture(&mut portal).process);
    assert!(matches!(
        capture(&mut portal).reconcile(true, 2, false),
        Change::None
    ));
    portal.wait().await;
    reaped(stale);
    let State::Retry(deadline) = capture(&mut portal).state else {
        panic!("replacement started without backoff");
    };
    assert!(matches!(
        capture(&mut portal).reconcile(true, 2, false),
        Change::None
    ));
    portal.wait().await;
    assert!(Instant::now() >= deadline);

    let (mut socket, bad) = admit(&mut portal, 2).await;
    socket.write_all(b"0").unwrap();
    portal.wait().await;
    assert!(matches!(
        capture(&mut portal).reconcile(true, 2, true),
        Change::Revoke
    ));
    portal.wait().await;
    reaped(bad);
    portal.wait().await;

    let (mut socket, broker) = admit(&mut portal, 2).await;
    assert!(matches!(
        capture(&mut portal).reconcile(true, 2, true),
        Change::None
    ));
    assert!(!portal.needs_frontend());
    assert!(poll_once(portal.wait()).await.is_none());
    socket.write_all(b"1").unwrap();
    portal.wait().await;
    assert!(portal.needs_frontend());
    portal.shortcuts = Some(Broker::new(Kind::Shortcuts, Path::new("/unused")));
    assert!(portal.needs_frontend()); // The reverse startup order works too.
    portal.shortcuts = None;
    let command = portal.frontend_command(&env::current_exe().unwrap());
    portal.desktop = Process::frontend(reexec(command, FRONTEND));
    portal.wait().await;
    listener.accept_ready().await.unwrap();
    let (mut proof, _) = UnixListener::accept(&listener).unwrap();
    let frontend = read_pid(&mut proof);
    assert_eq!(frontend, running(&portal.desktop));

    // The existing ordinary frontend survives broker revocation. It is
    // never given a second launch, even after a new positive handshake.
    assert!(matches!(
        capture(&mut portal).reconcile(false, 3, false),
        Change::None
    ));
    portal.wait().await;
    reaped(broker);
    portal.wait().await;
    assert!(poll_once(portal.wait()).await.is_none());
    let (mut socket, next) = admit(&mut portal, 3).await;
    assert!(!capture(&mut portal).switch(STREAM));
    socket.write_all(b"1").unwrap();
    portal.wait().await;
    assert!(matches!(
        capture(&mut portal).reconcile(true, 3, true),
        Change::None
    ));
    assert!(!portal.needs_frontend());
    assert_eq!(running(&portal.desktop), frontend);

    assert!(capture(&mut portal).switch(STREAM));
    socket.write_all(b"S").unwrap();
    let mut reply = [0];
    socket.read_exact(&mut reply).unwrap();
    assert_eq!(reply, *b"S");

    // Only the active epoch may admit the child's private dialog socket.
    socket.write_all(b"?").unwrap();
    portal.wait().await;
    let Change::Chooser(mut dialog) = capture(&mut portal).reconcile(true, 3, true) else {
        panic!("no chooser")
    };
    let mut marker = [0];
    dialog.read_exact(&mut marker).unwrap();
    assert_eq!(marker, *b"D");
    assert!(matches!(
        capture(&mut portal).reconcile(true, 3, true),
        Change::None
    ));
    socket.write_all(b"?").unwrap();
    portal.wait().await;
    assert!(matches!(
        capture(&mut portal).reconcile(true, 4, true),
        Change::Revoke
    ));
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
    assert!(!capture(&mut portal).switch(STREAM));
    portal.wait().await;
    reaped(lost);
    assert_eq!(running(&portal.desktop), frontend);
    portal.shutdown().await.unwrap();
    reaped(frontend);
}

fn configured(cast: bool, shortcuts: bool) -> Portal {
    let programs = Programs::new(
        cast,
        shortcuts,
        Some("/broker"),
        Some("/shortcuts"),
        Some("/frontend"),
    )
    .unwrap()
    .unwrap();
    Portal::configured("cast-1", programs)
}

fn capture(portal: &mut Portal) -> &mut Broker {
    portal.capture.as_mut().unwrap()
}

fn shortcuts(portal: &mut Portal) -> &mut Broker {
    portal.shortcuts.as_mut().unwrap()
}

fn begin(portal: &mut Portal, epoch: u64) {
    assert!(matches!(
        capture(portal).reconcile(true, epoch, false),
        Change::Start
    ));
    let command = command(&portal.display, &env::current_exe().unwrap(), false);
    capture(portal).start(reexec(command, BROKER));
}

async fn admit(portal: &mut Portal, epoch: u64) -> (UnixStream, Pid) {
    begin(portal, epoch);
    portal.wait().await;
    let Change::Admit(mut socket) = capture(portal).reconcile(true, epoch, false) else {
        panic!("did not receive a private peer")
    };
    let pid = read_pid(&mut socket);
    assert_eq!(pid, running(&capture(portal).process));
    drain_banner(capture(portal));
    (socket, pid)
}

fn drain_banner(broker: &Broker) {
    // The child has reached the protocol barrier. Discard libtest's own
    // startup banner before allowing the probe to emit the readiness byte.
    let State::Started { control, .. } = &broker.state else {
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
}

async fn start_shortcuts(
    portal: &mut Portal,
    listener: &PollFd<UnixListener>,
) -> (UnixStream, Pid) {
    let command = shortcut_command(&env::current_exe().unwrap());
    assert!(command.get_args().next().is_none());
    shortcuts(portal).start(reexec(command, SHORTCUTS));
    portal.wait().await;
    listener.accept_ready().await.unwrap();
    let (mut proof, _) = UnixListener::accept(listener).unwrap();
    let pid = read_pid(&mut proof);
    assert_eq!(pid, running(&shortcuts(portal).process));
    drain_banner(shortcuts(portal));
    assert!(!portal.needs_frontend());
    (proof, pid)
}

fn check_epoch(proof: &mut UnixStream, epoch: u64) {
    proof.write_all(b"E").unwrap();
    let mut stamp = [0; 8];
    proof.read_exact(&mut stamp).unwrap();
    assert_eq!(u64::from_ne_bytes(stamp), epoch);
}

async fn exercise_shortcuts(listener: &PollFd<UnixListener>) {
    const EPOCH: u64 = 0xfedc_ba98_7654_3210;
    let mut session = Session::bind("portal-test", yambaru::Backend::Headless, || {}).unwrap();
    let mut portal = configured(false, true);
    assert!(portal.capture.is_none());
    let (mut proof, pid) = start_shortcuts(&mut portal, listener).await;
    assert!(shortcuts(&mut portal).publish(EPOCH).is_none());
    check_epoch(&mut proof, EPOCH);
    assert!(!portal.needs_frontend());
    proof.write_all(b"1").unwrap();
    portal.wait().await;
    assert!(portal.needs_frontend());
    proof.write_all(b"G").unwrap();
    portal.wait().await;
    let grant = shortcuts(&mut portal).publish(EPOCH).unwrap();
    assert!(fcntl_getfd(&grant).unwrap().contains(FdFlags::CLOEXEC));
    let mut stamp = [0; 8];
    let (_, len) = recv(&grant, &mut stamp[..], RecvFlags::DONTWAIT).unwrap();
    assert_eq!(len, stamp.len());
    assert_eq!(u64::from_ne_bytes(stamp), EPOCH);
    drop(grant);

    // A reload between wake and dispatch retires a queued offer. The live
    // broker gets only the new epoch, never a repeat or a raw input event.
    proof.write_all(b"G").unwrap();
    portal.wait().await;
    assert!(shortcuts(&mut portal).publish(EPOCH + 1).is_none());
    assert!(shortcuts(&mut portal).publish(EPOCH + 1).is_none());
    check_epoch(&mut proof, EPOCH + 1);
    assert_eq!(running(&shortcuts(&mut portal).process), pid);
    proof.write_all(b"X").unwrap();
    let mut reply = [0];
    proof.read_exact(&mut reply).unwrap();
    assert_eq!(reply, *b"X");
    assert!(shortcuts(&mut portal).publish(EPOCH + 2).is_none());
    assert!(!portal.needs_frontend());
    portal.revoke_exited(&mut session);
    portal.wait().await;
    reaped(pid);
    assert!(matches!(shortcuts(&mut portal).state, State::Retry(_)));
    portal.wait().await;
    let (mut proof, next) = start_shortcuts(&mut portal, listener).await;
    assert!(shortcuts(&mut portal).publish(EPOCH + 2).is_none());
    check_epoch(&mut proof, EPOCH + 2);
    proof.write_all(b"1").unwrap();
    portal.wait().await;
    assert!(portal.needs_frontend());

    // Losing the control socket is sufficient even when the child itself
    // stays alive. No further display turn is needed to retire the service.
    proof.write_all(b"L").unwrap();
    portal.wait().await;
    portal.revoke_exited(&mut session);
    assert!(!portal.needs_frontend());
    portal.wait().await;
    reaped(next);
    portal.settle(&mut session).await.unwrap();

    let mut portal = configured(true, true);
    let (mut proof, keys) = start_shortcuts(&mut portal, listener).await;
    assert!(shortcuts(&mut portal).publish(0).is_none());
    check_epoch(&mut proof, 0);
    proof.write_all(b"1").unwrap();
    portal.wait().await;
    // Capture has not started. It cannot hold the shortcut API hostage.
    assert!(portal.needs_frontend());
    let (mut socket, video) = admit(&mut portal, 1).await;
    socket.write_all(b"1").unwrap();
    portal.wait().await;
    assert!(portal.needs_frontend());
    assert!(matches!(
        capture(&mut portal).reconcile(false, 2, false),
        Change::None
    ));
    assert!(portal.needs_frontend());
    portal.wait().await;
    reaped(video);
    assert_eq!(running(&shortcuts(&mut portal).process), keys);
    assert!(shortcuts(&mut portal).publish(1).is_none());
    check_epoch(&mut proof, 1);
    portal.wait().await;
    let (mut socket, replacement) = admit(&mut portal, 2).await;
    socket.write_all(b"1").unwrap();
    portal.wait().await;
    assert!(portal.needs_frontend());
    assert_eq!(running(&shortcuts(&mut portal).process), keys);
    proof.write_all(b"D").unwrap();
    portal.settle(&mut session).await.unwrap();
    proof.read_exact(&mut reply).unwrap();
    assert_eq!(reply, *b"D");
    reaped(replacement);
    reaped(keys);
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

fn probe(ordinary: bool, shortcuts: bool) {
    for key in [
        "WAYLAND_DEBUG",
        "DISPLAY",
        "XAUTHORITY",
        "NOTIFY_SOCKET",
        "YAMBARU_PORTAL",
        "YAMBARU_SHORTCUT_PORTAL",
    ] {
        assert!(env::var_os(key).is_none());
    }
    assert!(env::var("DBUS_SESSION_BUS_ADDRESS").unwrap() == "unix:path=/absent");
    let sockets = fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(|fd| fs::read_link(fd.unwrap().path()).ok())
        .filter(|path| path.as_os_str().as_encoded_bytes().starts_with(b"socket:"))
        .count();
    if shortcuts {
        assert_eq!(sockets, 1);
        for (key, _) in env::vars_os() {
            assert!(
                key == "DBUS_SESSION_BUS_ADDRESS"
                    || key == "XDG_RUNTIME_DIR"
                    || key == "LD_LIBRARY_PATH"
            );
        }
        return probe_shortcuts();
    }
    assert!(env::var("WAYLAND_DISPLAY").unwrap() == "cast-1");
    assert!(env::var("XDG_CURRENT_DESKTOP").unwrap() == "Yambaru");
    let mut socket = if ordinary {
        assert_eq!(sockets, 0);
        assert!(env::var_os("WAYLAND_SOCKET").is_none());
        assert!(env::var("XDG_DATA_DIRS").unwrap() == "/synthetic");
        assert_eq!(env::var("YAMBARU_SCREENCAST").unwrap(), "1");
        assert!(env::var_os("YAMBARU_GLOBAL_SHORTCUTS").is_none());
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
            offer(&control, b'C', &[server.as_fd()]);
        }
        return;
    }
    // Keep both direct children alive through settlement, without depending
    // on any other processes or on an external user session.
    let _ = socket.read(&mut [0]);
}

fn probe_shortcuts() {
    let mut proof = UnixStream::connect(ack()).unwrap();
    proof.set_read_timeout(Some(LIMIT)).unwrap();
    proof.write_all(&std::process::id().to_ne_bytes()).unwrap();
    let mut control = UnixStream::from(dup(io::stdout()).unwrap());
    control.set_read_timeout(Some(LIMIT)).unwrap();
    let mut byte = [0];
    let mut stamp = [0; 8];
    while proof.read_exact(&mut byte).is_ok() {
        match byte[0] {
            b'1' => control.write_all(&byte).unwrap(),
            b'E' => {
                control.read_exact(&mut stamp).unwrap();
                let err = recv(&control, &mut [0][..], RecvFlags::DONTWAIT).unwrap_err();
                assert_eq!(err, rustix::io::Errno::AGAIN);
                proof.write_all(&stamp).unwrap();
            }
            b'G' => {
                let (client, grant) = packets();
                assert_eq!(send(&client, &stamp, SendFlags::empty()).unwrap(), 8);
                offer(&control, b'G', &[grant.as_fd()]);
            }
            b'X' => {
                control.shutdown(Shutdown::Read).unwrap();
                proof.write_all(&byte).unwrap();
            }
            b'L' => control.shutdown(Shutdown::Write).unwrap(),
            b'D' => {
                assert_eq!(control.read(&mut byte).unwrap(), 0);
                proof.write_all(b"D").unwrap();
                std::process::exit(0);
            }
            _ => panic!("unexpected probe command"),
        }
    }
}

fn packets() -> (OwnedFd, OwnedFd) {
    socketpair(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )
    .unwrap()
}

fn offer(control: &UnixStream, tag: u8, fds: &[BorrowedFd<'_>]) {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(2))];
    let mut ancillary = SendAncillaryBuffer::new(&mut space);
    assert!(ancillary.push(SendAncillaryMessage::ScmRights(fds)));
    assert_eq!(
        sendmsg(
            control,
            &[IoSlice::new(&[tag])],
            &mut ancillary,
            SendFlags::empty()
        )
        .unwrap(),
        1
    );
}
