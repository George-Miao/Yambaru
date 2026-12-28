use std::path::Path;
use std::pin::pin;
use std::time::Duration;

use compio::net::UnixStream;
use compio::runtime::Runtime;
use compio::time::timeout;
use futures_channel::oneshot;
use futures_util::future::join;
use futures_util::poll;

use super::private_dir;
use crate::protocol::{receive, send};
use crate::{Client, Command, Failure, Handle, Outcome, Reply, Request, Server, Stats};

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

#[test]
fn reload_requires_an_idle_worker_and_valid_envelope() {
    exercise(async |path, handle, stop| {
        let request = Request::new(1, Command::Reload);
        let state = handle.snapshot();
        assert_eq!(
            query(path, request).await,
            Reply::error(1, Failure::Unavailable)
        );
        {
            let mut idle = pin!(handle.next_reload());
            assert!(poll!(idle.as_mut()).is_pending());
            for (request, error) in [
                (
                    Request {
                        version: request.version + 1,
                        ..request
                    },
                    Failure::UnsupportedVersion,
                ),
                (
                    Request {
                        epoch: Some(!state.epoch),
                        ..request
                    },
                    Failure::StaleEpoch,
                ),
                (
                    Request {
                        expected_revision: Some(state.revision + 1),
                        ..request
                    },
                    Failure::StaleRevision,
                ),
            ] {
                assert_eq!(query(path, request).await, Reply::error(1, error));
            }
            let peer = UnixStream::connect(path).await.unwrap();
            let mut extra = serde_json::to_value(request).unwrap();
            extra["path"] = "not-a-profile".into();
            send(&peer, &extra).await.unwrap();
            assert!(receive(&peer).await.unwrap().is_none());
            assert!(poll!(idle.as_mut()).is_pending());
        }
        // Signal readiness won the idle race. This caller cannot be credited
        // with the resulting load, nor queued to run after it.
        assert_eq!(query(path, request).await, Reply::error(1, Failure::Busy));
        let mut idle = pin!(handle.next_reload());
        assert!(poll!(idle.as_mut()).is_pending());
        let mut peer = Client::send(path, request).await.unwrap();
        idle.await.unavailable();
        assert_eq!(
            peer.next().await.unwrap(),
            Some(Reply::error(1, Failure::Unavailable))
        );
        stop.send(()).unwrap();
    });
}

#[test]
fn only_the_matched_completion_replies_and_other_connections_keep_working() {
    exercise(async |path, handle, stop| {
        let state = handle.snapshot();
        let request = Request {
            epoch: Some(state.epoch),
            ..Request::new(5, Command::Reload)
        };
        let mut idle = pin!(handle.next_reload());
        assert!(poll!(idle.as_mut()).is_pending());
        let mut client = Client::send(path, request).await.unwrap();
        let load = idle.await;
        let mut reply = pin!(client.next());
        assert!(load.pending());
        assert_eq!(query(path, request).await, Reply::error(5, Failure::Busy));
        assert_eq!(
            query(path, Request::new(6, Command::Snapshot)).await.result,
            Outcome::Snapshot(state)
        );
        assert!(poll!(reply.as_mut()).is_pending());
        load.rejected();
        let mut idle = pin!(handle.next_reload());
        assert!(poll!(idle.as_mut()).is_pending());
        assert_eq!(
            reply.await.unwrap(),
            Some(Reply::error(5, Failure::Rejected))
        );

        // Reuse the connection-local id, not the previous decision.
        let mut another = Client::send(path, request).await.unwrap();
        let load = idle.await;
        assert!(load.pending());
        load.applied();
        assert_eq!(
            another.next().await.unwrap(),
            Some(Reply::new(5, Outcome::Reloaded { epoch: state.epoch }))
        );
        assert!(another.next().await.unwrap().is_none());
        assert_eq!(handle.snapshot(), state);
        stop.send(()).unwrap();
    });
}

#[test]
fn eof_precedes_worker_progress_and_shutdown_cancels_an_outstanding_load() {
    let stats = exercise(async |path, handle, stop| {
        let mut idle = pin!(handle.next_reload());
        assert!(poll!(idle.as_mut()).is_pending());
        let peer = UnixStream::connect(path).await.unwrap();
        let request = Request::new(7, Command::Reload);
        send(&peer, &request).await.unwrap();
        let load = idle.await;
        assert!(load.pending());
        // No poll of the serving job between withdrawal and the final check.
        rustix::net::shutdown(&peer, rustix::net::Shutdown::Write).unwrap();
        assert!(!load.pending());
        drop(load);
        drop(peer);

        let mut idle = pin!(handle.next_reload());
        assert!(poll!(idle.as_mut()).is_pending());
        let mut next = Client::send(path, request).await.unwrap();
        let load = idle.await;
        assert!(load.pending());
        stop.send(()).unwrap();
        assert_eq!(
            next.next().await.unwrap(),
            Some(Reply::error(7, Failure::Cancelled))
        );
        assert!(!load.pending());
    });
    assert_eq!(
        stats,
        Stats {
            admitted: 2,
            settled: 2,
            cancelled: 2,
            active: 0
        }
    );
}

#[test]
fn timed_out_worker_cannot_authorize_another_reload() {
    exercise(async |path, handle, stop| {
        let request = Request::new(8, Command::Reload);
        let mut idle = pin!(handle.next_reload());
        assert!(poll!(idle.as_mut()).is_pending());
        let mut client = Client::send(path, request).await.unwrap();
        let old = idle.await;
        assert_eq!(
            client.next().await.unwrap(),
            Some(Reply::error(8, Failure::Cancelled))
        );
        assert!(!old.pending());
        assert_eq!(query(path, request).await, Reply::error(8, Failure::Busy));
        drop(old);
        let mut idle = pin!(handle.next_reload());
        assert!(poll!(idle.as_mut()).is_pending());
        let mut client = Client::send(path, request).await.unwrap();
        drop(idle.await);
        assert_eq!(
            client.next().await.unwrap(),
            Some(Reply::error(8, Failure::Cancelled))
        );
        stop.send(()).unwrap();
    });
}
