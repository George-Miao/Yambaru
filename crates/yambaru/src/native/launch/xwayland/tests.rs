use std::env;
use std::io::{Read, Write};
use std::os::fd::FromRawFd;
use std::os::unix::net::UnixStream;

use futures_lite::future::poll_once;
use nix::errno::Errno;
use nix::sys::signal::{SIGTERM, SigHandler};
use nix::sys::wait::{WaitPidFlag, waitpid};
use nix::unistd::Pid;
use rustix::io::fcntl_getfd;

use super::*;

const CASE: &str = "native::launch::xwayland::tests::satellite_lifecycle";
const PROBE: &str = "listener-probe";
const LIMIT: Duration = Duration::from_secs(8);

#[test]
fn satellite_never_uses_the_callers_search_path() {
    for path in [
        None,
        Some("xwayland-satellite"),
        Some("./xwayland-satellite"),
    ] {
        assert_eq!(
            package(path).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
    }
}

// Only the test binary receives these synthetic sockets. No X server or
// application is started, and the test runner's process state is untouched.
#[test]
#[ignore = "requires a private Linux runtime and procfs"]
fn satellite_lifecycle() {
    if env::args_os().next().unwrap() == PROBE {
        return probe();
    }
    yambaru::Driver::Polling.runtime().unwrap().block_on(async {
        timeout(LIMIT, exercise())
            .await
            .expect("satellite supervision stalled");
    });
}

async fn exercise() {
    let dir = tempfile::tempdir().unwrap();
    let mut bridge = fixture(dir.path()).unwrap();
    bridge.sync(true);
    assert!(poll_once(bridge.wait()).await.is_none());

    // A client arriving during suspension remains queued. Locking again in
    // the readiness turn must still prevent exec, without a wake loop.
    bridge.sync(false);
    let file = connect(&bridge, 1);
    assert!(poll_once(bridge.wait()).await.is_none());
    bridge.sync(true);
    bridge.wait().await.unwrap();
    bridge.sync(false);
    assert!(poll_once(bridge.wait()).await.is_none());
    bridge.sync(true);
    bridge.wait().await.unwrap();
    // The fixture's executable is absent. Cancellation cannot lose the
    // deadline, and retry must not require a second connect.
    let State::Retry(deadline) = bridge.state else {
        panic!("failed exec did not back off");
    };
    match poll_once(bridge.wait()).await {
        Some(result) => result.unwrap(),
        None => bridge.wait().await.unwrap(),
    }
    assert!(Instant::now() >= deadline);
    bridge.wait().await.unwrap();
    let local = connect(&bridge, 0);
    start_probe(&mut bridge);
    assert!(!bridge.independent(std::process::id()));
    bridge.wait().await.unwrap();
    let pid = handshake(&local, &file).await;
    assert!(!bridge.independent(pid.as_raw() as u32));
    assert!(bridge.independent(std::process::id()));
    for listener in bridge.display.listeners() {
        assert!(fcntl_getfd(listener).unwrap().contains(FdFlags::CLOEXEC));
    }
    // A second connection must not start a competing server. The supervisor
    // still has to reap this child if the desktop locks before its exit.
    let next = connect(&bridge, 0);
    bridge.sync(true);
    assert!(poll_once(bridge.wait()).await.is_none());
    bridge.sync(false);
    (&*local).write_all(b"x").unwrap();
    bridge.wait().await.unwrap();
    reaped(pid);
    assert_eq!(bridge.delay, FIRST_RETRY * 2);
    bridge.wait().await.unwrap();

    // A new client on the other transport can activate the same reservation
    // after a clean exit. Shutdown wins the race with consuming the exec
    // result; the child ignores TERM and must still be killed and reaped.
    assert!(poll_once(bridge.wait()).await.is_none());
    bridge.sync(true);
    bridge.wait().await.unwrap();
    let file = connect(&bridge, 1);
    start_probe(&mut bridge);
    let pid = handshake(&next, &file).await;
    let authority = bridge.display.authority().to_owned();
    bridge.settle().await.unwrap();
    reaped(pid);
    assert!(!authority.exists());
}

fn connect(bridge: &Xwayland, index: usize) -> PollFd<UnixStream> {
    let addr = bridge.display.listeners()[index].local_addr().unwrap();
    let stream = UnixStream::connect_addr(&addr).unwrap();
    stream.set_read_timeout(Some(LIMIT)).unwrap();
    PollFd::new(stream).unwrap()
}

fn start_probe(bridge: &mut Xwayland) {
    assert!(matches!(bridge.state, State::Requested));
    let mut command = bridge.command(&env::current_exe().unwrap());
    command
        .arg0(PROBE)
        .args(["--ignored", "--exact", CASE, "--nocapture", "--"]);
    if let Some(path) = env::var_os("LD_LIBRARY_PATH") {
        command.env("LD_LIBRARY_PATH", path);
    }
    bridge.start(command);
}

async fn handshake(local: &PollFd<UnixStream>, file: &PollFd<UnixStream>) -> Pid {
    let mut pids = [0; 2];
    for (stream, pid) in [local, file].into_iter().zip(&mut pids) {
        stream.read_ready().await.unwrap();
        let mut bytes = [0; 4];
        (&**stream).read_exact(&mut bytes).unwrap();
        *pid = i32::from_ne_bytes(bytes);
    }
    assert_eq!(pids[0], pids[1]);
    Pid::from_raw(pids[0])
}

fn reaped(pid: Pid) {
    assert_eq!(waitpid(pid, Some(WaitPidFlag::WNOHANG)), Err(Errno::ECHILD));
}

fn probe() {
    // SAFETY: This only changes the isolated re-exec's disposition. No
    // handler is installed, including on the libtest coordinator thread.
    unsafe { nix::sys::signal::signal(SIGTERM, SigHandler::SigIgn) }.unwrap();
    for key in [
        "DISPLAY",
        "XAUTHORITY",
        "WAYLAND_SOCKET",
        "WAYLAND_DEBUG",
        "NOTIFY_SOCKET",
        "DBUS_SESSION_BUS_ADDRESS",
        "PATH",
        "HOME",
    ] {
        assert!(env::var_os(key).is_none());
    }
    assert!(env::var("WAYLAND_DISPLAY").unwrap() == "bridge-test");
    let mut args = env::args().skip_while(|arg| arg != "--").skip(1);
    assert!(args.next().unwrap().starts_with(':'));
    let fds: [i32; 2] = std::array::from_fn(|_| {
        assert!(args.next().unwrap() == "-listenfd");
        args.next().unwrap().parse().unwrap()
    });
    assert!(fds[0] >= 3 && fds[1] >= 3 && fds[0] != fds[1]);
    assert!(args.by_ref().take(3).eq(["-nolisten", "tcp", "-auth"]));
    let authority = PathBuf::from(args.next().unwrap());
    assert!(authority.parent().unwrap() == Path::new(&env::var_os("XDG_RUNTIME_DIR").unwrap()));
    assert!(args.next().is_none());
    let [mut local, _file] = fds.map(|fd| {
        // SAFETY: This is the private re-exec above. Each distinct listener
        // is owned by the probe and adopted exactly once after exec.
        let listener = unsafe { UnixListener::from_raw_fd(fd) };
        listener.set_nonblocking(true).unwrap();
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(LIMIT)).unwrap();
        stream.write_all(&std::process::id().to_ne_bytes()).unwrap();
        stream
    });
    let mut byte = [0];
    local.read_exact(&mut byte).unwrap();
    assert_eq!(&byte, b"x");
}
