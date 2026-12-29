use std::os::fd::AsFd;
use std::os::unix::process::CommandExt;
use std::pin::pin;
use std::sync::mpsc::{SyncSender, sync_channel};

use futures_lite::future::poll_once;
use nix::sys::signal::{SIGSTOP, raise};
use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
use nix::unistd::Pid;
use rustix::net::sockopt::{Timeout, set_socket_send_buffer_size, set_socket_timeout};
use rustix::net::{RecvFlags, recv};

use super::*;

const FIRST: &str = "Display 1. Workspace 1. Window 2 focused.";
const SECOND: &str = "Overview. Workspace 2 selected.";
const LIMIT: Duration = Duration::from_secs(5);

#[test]
fn screen_reader_requires_packaged_support() {
    for path in [None, Some(""), Some("yambaru-announce"), Some("./announce")] {
        assert_eq!(
            package(path).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
    }
}

#[test]
fn private_packets_deduplicate_and_preserve_boundaries() {
    yambaru::Driver::Polling.runtime().unwrap().block_on(async {
        let mut channel = Channel::new();
        let peer = channel.open().unwrap();
        for value in [FIRST, FIRST, SECOND, SECOND, FIRST] {
            channel.say(value, unexpected);
        }
        for value in [FIRST, SECOND, FIRST] {
            packet(&peer, value, RecvFlags::DONTWAIT);
        }
        assert_eq!(receive(&peer), Err(Errno::AGAIN));
        channel.handle.revoke();
        assert_eq!(receive(&peer), Ok(0));
    });
}

#[test]
fn hidden_disconnects_even_with_an_outstanding_socket_reference() {
    yambaru::Driver::Polling.runtime().unwrap().block_on(async {
        let mut reader = Reader {
            program: Path::new("/synthetic/unused"),
            channel: Channel::new(),
        };
        let peer = reader.channel.open().unwrap();
        let _poll = socket(&reader.channel);
        reader.sync(Feedback::Pending);
        assert_eq!(receive(&peer), Err(Errno::AGAIN));
        reader.sync(Feedback::Hidden);
        assert_eq!(receive(&peer), Ok(0));
        assert!(poll_once(reader.wait()).await.is_none());
    });
}

fn packet(fd: impl AsFd, expected: &str, flags: RecvFlags) {
    let mut bytes = [0; 256];
    let (_, len) = recv(fd, &mut bytes[..], flags).unwrap();
    assert_eq!(&bytes[..len], expected.as_bytes());
}

fn receive(peer: &OwnedFd) -> rustix::io::Result<usize> {
    recv(peer, &mut [0; 1][..], RecvFlags::DONTWAIT).map(|(_, len)| len)
}

fn socket<T>(channel: &Channel<T>) -> Rc<PollFd<OwnedFd>> {
    let interval = channel.handle.0.borrow();
    let Interval::Open { socket, .. } = &*interval else {
        panic!("provider has no private connection")
    };
    socket.clone()
}

fn unexpected() -> Command {
    panic!("unexpected second launch")
}

const CASE: &str = "native::launch::reader::tests::reader_lifecycle";
const STALE: &str = "reader-cancelled-exec";
const STOP: &str = "reader-stopped";
const FAIL: &str = "reader-exited";

// Re-exec only this test binary. The probe acknowledges on the private
// socket itself and never initializes a bus or opens a display.
#[test]
#[ignore = "requires an isolated Linux runtime and private PID namespace"]
fn reader_lifecycle() {
    let role = env::args_os().next().unwrap();
    if role == STALE {
        raise(SIGSTOP).unwrap();
    } else if role == STOP || role == FAIL {
        let socket = io::stdin();
        set_socket_timeout(&socket, Timeout::Recv, Some(LIMIT)).unwrap();
        packet(&socket, FIRST, RecvFlags::empty());
        if role == STOP {
            packet(&socket, SECOND, RecvFlags::empty());
        }
        let id = std::process::id().to_ne_bytes();
        send(&socket, &id, SendFlags::NOSIGNAL).unwrap();
        if role == FAIL {
            std::process::exit(1);
        }
        raise(SIGSTOP).unwrap();
    } else {
        yambaru::Driver::Polling.runtime().unwrap().block_on(async {
            timeout(LIMIT, exercise()).await.expect("reader stalled");
        });
    }
}

fn probe(role: &str) -> Command {
    let mut command = Command::new(env::current_exe().unwrap());
    command
        .env_clear()
        .arg0(role)
        .args(["--ignored", "--exact", CASE]);
    if let Some(path) = env::var_os("LD_LIBRARY_PATH") {
        command.env("LD_LIBRARY_PATH", path);
    }
    command
}

async fn exercise() {
    let mut channel = Channel::new();
    channel.say(FIRST, || probe(FAIL));
    let dead = acknowledged(&channel).await;
    channel.wait().await;
    reaped(dead);
    channel.say(SECOND, unexpected);
    assert!(channel.task.is_none());
    assert!(poll_once(channel.wait()).await.is_none());
    channel.handle.revoke();

    // Revoke while exec is parked and the display loop still owns wait().
    // The late child must be retired even if the next interval is visible.
    let release = starting(&mut channel, STALE).await;
    let handle = channel.handle.clone();
    {
        let socket = socket(&channel);
        let mut wait = pin!(channel.wait());
        assert!(poll_once(wait.as_mut()).await.is_none());
        handle.revoke();
        assert_eq!(
            send(&*socket, b"!", SendFlags::DONTWAIT | SendFlags::NOSIGNAL),
            Err(Errno::PIPE)
        );
    }
    channel.say(SECOND, unexpected);
    release.send(()).unwrap();
    channel.wait().await;

    let pid = stopped(&mut channel).await;
    let socket = socket(&channel);
    set_socket_send_buffer_size(&*socket, 4096).unwrap();
    set_socket_timeout(&*socket, Timeout::Send, Some(LIMIT)).unwrap();
    for value in [FIRST, SECOND].into_iter().cycle().take(64) {
        channel.say(value, unexpected);
    }
    assert!(channel.blocked);
    assert!(poll_once(channel.wait()).await.is_none());
    handle.revoke();
    channel.wait().await;
    reaped(pid);

    let pid = stopped(&mut channel).await;
    channel.settle().await.unwrap();
    reaped(pid);
}

async fn starting(channel: &mut Channel<&str>, role: &'static str) -> SyncSender<()> {
    let (entered, ready) = async_channel::bounded(1);
    let (release, gate) = sync_channel(1);
    channel.say(FIRST, move || {
        entered.try_send(()).unwrap();
        gate.recv_timeout(LIMIT).unwrap();
        probe(role)
    });
    ready.recv().await.unwrap();
    assert!(poll_once(channel.wait()).await.is_none());
    release
}

async fn stopped(channel: &mut Channel<&str>) -> Pid {
    let release = starting(channel, STOP).await;
    channel.say(FIRST, unexpected);
    channel.say(SECOND, unexpected);
    release.send(()).unwrap();
    let pid = acknowledged(channel).await;
    let status = spawn_blocking(move || waitpid(pid, Some(WaitPidFlag::WUNTRACED)))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(status, WaitStatus::Stopped(pid, SIGSTOP));
    pid
}

async fn acknowledged(channel: &Channel<&str>) -> Pid {
    let socket = socket(channel);
    socket.read_ready().await.unwrap();
    let mut id = [0; 4];
    let (_, len) = recv(&*socket, &mut id[..], RecvFlags::DONTWAIT).unwrap();
    assert_eq!(len, id.len());
    Pid::from_raw(i32::from_ne_bytes(id))
}

fn reaped(pid: Pid) {
    assert_eq!(
        waitpid(pid, Some(WaitPidFlag::WNOHANG)),
        Err(nix::errno::Errno::ECHILD)
    );
}
