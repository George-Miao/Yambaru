mod desktop;
mod lock;
mod pick;
mod privacy;
mod reload;

use std::fs::Permissions;
use std::future::pending;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net;

use compio::runtime::{Runtime, spawn};
use futures_channel::oneshot;
use futures_util::future::join;
use rustix::net::SendFlags;

use super::*;
use crate::{Client, Request, Stats};

fn private_dir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
        .unwrap()
}

fn exercise(check: impl AsyncFnOnce(&Path, Handle, oneshot::Sender<()>)) -> Stats {
    Runtime::new().unwrap().block_on(async {
        let dir = private_dir();
        let path = dir.path().join("ipc");
        let server = Server::bind_at(&path).unwrap();
        let handle = server.handle();
        let (stop, shutdown) = oneshot::channel();
        let run = server.run(async { shutdown.await.unwrap() });
        let (result, ()) = timeout(
            Duration::from_secs(6),
            join(run, check(&path, handle.clone(), stop)),
        )
        .await
        .unwrap();
        result.unwrap();
        handle.stats()
    })
}

async fn query(path: &Path, request: Request) -> Reply {
    let mut client = Client::send(path, request).await.unwrap();
    client.next().await.unwrap().unwrap()
}

// Force even a small receipt to suspend until the peer starts reading.
fn blocked() -> (UnixStream, UnixStream, usize) {
    let (peer, socket) = net::UnixStream::pair().unwrap();
    rustix::net::sockopt::set_socket_send_buffer_size(&socket, 4096).unwrap();
    let mut padding = 0;
    loop {
        match rustix::net::send(&socket, &[0; 1024], SendFlags::DONTWAIT) {
            Ok(written) => padding += written,
            Err(rustix::io::Errno::AGAIN) => break,
            Err(error) => panic!("filling send queue: {error}"),
        }
    }
    (
        UnixStream::from_std(socket).unwrap(),
        UnixStream::from_std(peer).unwrap(),
        padding,
    )
}

#[test]
fn lag_recovers_on_one_slot_and_shutdown_bypasses_job_capacity() {
    Runtime::new().unwrap().block_on(async {
        let dir = private_dir();
        let path = dir.path().join("ipc");
        let mut server = Server::bind_at(&path).unwrap();
        server.jobs = 1;
        server.slots = 1;
        server.handle = Handle::new(5, 1);
        let handle = server.handle();
        let (stop, shutdown) = oneshot::channel();
        let run = server.run(async { shutdown.await.unwrap() });
        let check = async {
            let mut events = Client::send(&path, Request::new(2, Command::Subscribe)).await.unwrap();
            let initial = events.next().await.unwrap().unwrap();
            assert_eq!(initial.result, Outcome::Snapshot(handle.snapshot()));
            // No yield: both changes publish before the writer can consume one.
            handle.binding();
            handle.binding();
            let reset = events.next().await.unwrap().unwrap();
            assert_eq!(reset.result, Outcome::Snapshot(handle.snapshot()));
            assert_eq!(handle.snapshot().revision, 2);
            handle.binding();
            assert!(matches!(events.next().await.unwrap().unwrap().result, Outcome::Delta(change) if change.state.revision == 3));
            let mut busy = Client::send(&path, Request::new(4, Command::TestAction)).await.unwrap();
            assert_eq!(busy.next().await.unwrap(), Some(Reply::error(4, Failure::Busy)));
            assert_eq!(handle.stats().active, 1);
            stop.send(()).unwrap();
            assert!(events.next().await.unwrap().is_none());
        };
        let (result, ()) = timeout(Duration::from_secs(3), join(run, check)).await.unwrap();
        result.unwrap();
        handle.binding();
        assert_eq!(handle.snapshot().revision, 3);
        assert_eq!(handle.stats(), Stats { admitted: 1, settled: 1, cancelled: 0, active: 0 });
    });
}

#[test]
fn failed_reply_write_cannot_undo_or_repeat_a_commit() {
    Runtime::new().unwrap().block_on(async {
        let dir = private_dir();
        let server = Server::bind_at(dir.path().join("ipc")).unwrap();
        let (mut peer, stream) = net::UnixStream::pair().unwrap();
        let request = br#"{"version":1,"id":7,"command":"test-action"}"#;
        peer.write_all(&(request.len() as u32).to_be_bytes())
            .unwrap();
        peer.write_all(request).unwrap();
        drop(peer);

        let inbox = Inbox::new(&server.handle, 1);
        let turn = Turn(Cell::new(1));
        let stop = CancelToken::new();
        let stream = UnixStream::from_std(stream).unwrap();
        let mut job = pin!(server.serve(stream, &inbox, &stop, &turn));
        let drive = poll_fn(|cx| {
            let result = job.as_mut().poll(cx);
            inbox.dispatch(1, None, None);
            result
        });
        let err = timeout(Duration::from_secs(2), drive)
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
        assert_eq!(server.handle.snapshot().counter, 1);
        assert_eq!(
            server.handle.stats(),
            Stats {
                admitted: 1,
                settled: 1,
                cancelled: 0,
                active: 0
            }
        );
    });
}

#[test]
fn cancelling_the_server_task_reclaims_an_idle_subscription() {
    Runtime::new().unwrap().block_on(async {
        let dir = private_dir();
        let path = dir.path().join("ipc");
        let server = Server::bind_at(&path).unwrap();
        let handle = server.handle();
        let job = spawn(server.run(pending()));
        let mut subscriber = Client::send(&path, Request::new(1, Command::Subscribe))
            .await
            .unwrap();
        let first = timeout(Duration::from_secs(2), subscriber.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(first.result, Outcome::Snapshot(handle.snapshot()));
        assert_eq!(handle.stats().active, 1);
        assert!(job.cancel().await.is_none());
        // JoinHandle::cancel marks the task cancelled. Its future is dropped by
        // the executor on the next turn; EOF is the observable cleanup barrier.
        assert!(
            timeout(Duration::from_secs(2), subscriber.next())
                .await
                .unwrap()
                .unwrap()
                .is_none()
        );
        assert_eq!(
            handle.stats(),
            Stats {
                admitted: 1,
                settled: 1,
                cancelled: 0,
                active: 0
            }
        );
        assert!(!path.exists());
    });
}
