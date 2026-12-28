use std::cell::Cell;
use std::future::poll_fn;
use std::os::unix::net;
use std::path::Path;
use std::pin::pin;
use std::time::Duration;

use compio::io::AsyncReadExt;
use compio::net::UnixStream;
use compio::runtime::{CancelToken, Runtime};
use compio::time::timeout;
use futures_channel::oneshot;
use futures_util::future::join;
use futures_util::poll;
use local_event::Event;
use rustix::net::SendFlags;

use super::{Inbox, Turn, private_dir};
use crate::protocol::{receive, send};
use crate::{Client, Command, Failure, Outcome, Reply, Request, Server, Stats};

async fn query(path: &Path, request: Request) -> Reply {
    let mut client = Client::send(path, request).await.unwrap();
    client.next().await.unwrap().unwrap()
}

#[test]
fn ordinary_sessions_deny_lock_even_when_publishing_desktop_state() {
    Runtime::new().unwrap().block_on(async {
        let dir = private_dir();
        let path = dir.path().join("ipc");
        let server = Server::bind_at(&path).unwrap();
        let handle = server.handle();
        handle.publish_desktop(Default::default());
        let before = handle.snapshot();
        let (stop, shutdown) = oneshot::channel();
        let run = server.run(async { shutdown.await.unwrap() });
        let check = async {
            let reply = query(&path, Request::new(1, Command::Lock)).await;
            assert_eq!(reply, Reply::error(1, Failure::Unavailable));
            assert_eq!(handle.snapshot(), before);
            stop.send(()).unwrap();
        };
        let (result, ()) = timeout(Duration::from_secs(2), join(run, check))
            .await
            .unwrap();
        result.unwrap();
    });
}

#[test]
fn invalid_lock_frames_never_enter_protection() {
    Runtime::new().unwrap().block_on(async {
        let dir = private_dir();
        let path = dir.path().join("ipc");
        let server = Server::bind_at(&path).unwrap();
        let state = server.handle().snapshot();
        let (stop, shutdown) = oneshot::channel();
        let run = server.drive(
            async { shutdown.await.unwrap() },
            None,
            Some(&|| panic!("invalid admission")),
        );
        let check = async {
            let lock = Request::new(5, Command::Lock);
            for (request, error) in [
                (
                    Request {
                        version: lock.version + 1,
                        ..lock
                    },
                    Failure::UnsupportedVersion,
                ),
                (
                    Request {
                        epoch: Some(!state.epoch),
                        ..lock
                    },
                    Failure::StaleEpoch,
                ),
                (
                    Request {
                        expected_revision: Some(state.revision + 1),
                        ..lock
                    },
                    Failure::StaleRevision,
                ),
            ] {
                assert_eq!(query(&path, request).await, Reply::error(lock.id, error));
            }
            let stream = UnixStream::connect(&path).await.unwrap();
            let mut extra = serde_json::to_value(lock).unwrap();
            extra["path"] = "another-socket".into();
            send(&stream, &extra).await.unwrap();
            assert!(receive(&stream).await.unwrap().is_none());
            stop.send(()).unwrap();
        };
        let (result, ()) = timeout(Duration::from_secs(2), join(run, check))
            .await
            .unwrap();
        result.unwrap();
    });
}

#[test]
fn admission_is_not_a_receipt_and_waiters_do_not_block_other_requests() {
    Runtime::new().unwrap().block_on(async {
        let dir = private_dir();
        let path = dir.path().join("ipc");
        let mut server = Server::bind_at(&path).unwrap();
        server.jobs = 3;
        let handle = server.handle();
        let before = handle.snapshot();
        let count = Cell::new(0);
        let admitted = Event::new();
        let accept = || {
            count.set(count.get() + 1);
            admitted.notify_all();
            true
        };
        let (stop, shutdown) = oneshot::channel();
        let run = server.drive(async { shutdown.await.unwrap() }, None, Some(&accept));
        let check = async {
            // A previous presentation must never pre-authorize a new receipt.
            handle.lock_covered();
            let first = Client::send(&path, Request::new(1, Command::Lock))
                .await
                .unwrap();
            let second = UnixStream::connect(&path).await.unwrap();
            let mut request = Request::new(2, Command::Lock);
            request.epoch = Some(before.epoch);
            request.expected_revision = Some(before.revision);
            send(&second, &request).await.unwrap();
            while count.get() < 2 {
                admitted.listen().await;
            }
            let mut reply = pin!(receive(&second));
            let version = query(&path, Request::new(3, Command::Version)).await;
            assert!(matches!(version.result, Outcome::Version { .. }));
            assert!(poll!(reply.as_mut()).is_pending());
            assert_eq!(handle.stats().settled, 1);
            drop(first);
            handle.interrupt_lock();
            assert_eq!(
                reply.await.unwrap(),
                Some(Reply::error(2, Failure::Cancelled))
            );
            assert!(receive(&second).await.unwrap().is_none());

            let mut pending = Client::send(&path, Request::new(4, Command::Lock))
                .await
                .unwrap();
            while count.get() < 3 {
                admitted.listen().await;
            }
            stop.send(()).unwrap();
            assert_eq!(
                pending.next().await.unwrap(),
                Some(Reply::error(4, Failure::Cancelled))
            );
        };
        let (result, ()) = timeout(Duration::from_secs(2), join(run, check))
            .await
            .unwrap();
        result.unwrap();
        assert_eq!(handle.snapshot(), before);
        assert_eq!(
            handle.stats(),
            Stats {
                admitted: 4,
                settled: 4,
                cancelled: 3,
                active: 0
            }
        );
    });
}

#[test]
fn withdrawal_before_delivery_cancels_only_the_confirmed_batch() {
    Runtime::new().unwrap().block_on(async {
        let dir = private_dir();
        let path = dir.path().join("ipc");
        let server = Server::bind_at(&path).unwrap();
        let handle = server.handle();
        let count = Cell::new(0);
        let admit = || {
            count.set(count.get() + 1);
            true
        };
        let (stop, shutdown) = oneshot::channel();
        let mut driver = pin!(server.drive(async { shutdown.await.unwrap() }, None, Some(&admit)));
        let run = poll_fn(|cx| {
            let previous = count.get();
            let result = driver.as_mut().poll(cx);
            if previous != count.get() {
                // The inbox has admitted a request but the client job has
                // not yet consumed its ticket. No timer or peer race.
                assert!(handle.lock_pending());
                match count.get() {
                    1 => {
                        handle.lock_covered();
                        assert!(handle.lock_pending());
                        handle.revoke_lock_receipts();
                        handle.lock_covered();
                    }
                    2 => {
                        handle.lock_covered();
                        handle.interrupt_lock();
                    }
                    3 => {
                        handle.revoke_lock_receipts();
                        assert!(handle.lock_pending());
                        handle.lock_covered();
                        handle.lock_covered();
                    }
                    _ => unreachable!(),
                }
            }
            result
        });
        let check = async {
            for id in [1, 2] {
                let reply = query(&path, Request::new(id, Command::Lock)).await;
                assert_eq!(reply, Reply::error(id, Failure::Cancelled));
            }
            let reply = query(&path, Request::new(3, Command::Lock)).await;
            let epoch = handle.snapshot().epoch;
            assert_eq!(reply, Reply::new(3, Outcome::Locked { epoch }));
            stop.send(()).unwrap();
        };
        let (result, ()) = timeout(Duration::from_secs(2), join(run, check))
            .await
            .unwrap();
        result.unwrap();
        assert_eq!(
            handle.stats(),
            Stats {
                admitted: 3,
                settled: 3,
                cancelled: 2,
                active: 0
            }
        );
    });
}

#[test]
fn a_blocked_confirmation_cannot_complete_after_coverage_is_lost() {
    Runtime::new().unwrap().block_on(async {
        let dir = private_dir();
        let server = Server::bind_at(dir.path().join("session")).unwrap();
        let handle = server.handle();
        let (peer, socket) = net::UnixStream::pair().unwrap();
        rustix::net::sockopt::set_socket_send_buffer_size(&socket, 4096).unwrap();
        // Fill the server's send queue so even a tiny acknowledgement has
        // to wait for the peer. The request travels in the other direction.
        let mut padding = 0;
        loop {
            match rustix::net::send(&socket, &[0; 1024], SendFlags::DONTWAIT) {
                Ok(written) => padding += written,
                Err(rustix::io::Errno::AGAIN) => break,
                Err(error) => panic!("filling send queue: {error}"),
            }
        }
        let stream = UnixStream::from_std(socket).unwrap();
        let mut peer = UnixStream::from_std(peer).unwrap();
        let inbox = Inbox::new(&handle, 1);
        let turn = Turn(Cell::new(1));
        let stop = CancelToken::new();
        let mut job = pin!(server.serve(stream, &inbox, &stop, &turn));
        let (withdraw, withdrawn) = oneshot::channel();
        let mut withdraw = Some(withdraw);
        let drive = poll_fn(|cx| {
            let result = job.as_mut().poll(cx);
            if result.is_pending() {
                inbox.dispatch(1, None, Some(&|| true));
                if handle.stats().settled == 0 {
                    handle.lock_covered();
                } else if let Some(withdraw) = withdraw.take() {
                    assert!(handle.lock_pending());
                    handle.revoke_lock_receipts();
                    withdraw.send(()).unwrap();
                }
            }
            result
        });
        let check = async {
            send(&peer, &Request::new(1, Command::Lock)).await.unwrap();
            withdrawn.await.unwrap();
            peer.read_exact(Vec::<u8>::with_capacity(padding))
                .await
                .0
                .unwrap();
            assert!(receive(&peer).await.unwrap().is_none());
        };
        let (result, ()) = timeout(Duration::from_secs(2), join(drive, check))
            .await
            .unwrap();
        assert!(result.is_err());
        assert!(!handle.lock_pending());
    });
}

#[test]
fn a_missing_presentation_times_out_without_an_acknowledgement() {
    Runtime::new().unwrap().block_on(async {
        let dir = private_dir();
        let path = dir.path().join("ipc");
        let mut server = Server::bind_at(&path).unwrap();
        server.jobs = 1;
        let handle = server.handle();
        let (stop, shutdown) = oneshot::channel();
        let (admitted, waiting) = oneshot::channel();
        let notify = Cell::new(Some(admitted));
        let accept = || {
            notify.take().unwrap().send(()).unwrap();
            true
        };
        let run = server.drive(async { shutdown.await.unwrap() }, None, Some(&accept));
        let check = async {
            let mut pending = Client::send(&path, Request::new(1, Command::Lock))
                .await
                .unwrap();
            waiting.await.unwrap();
            let busy = query(&path, Request::new(2, Command::Lock)).await;
            assert_eq!(busy, Reply::error(2, Failure::Busy));
            assert_eq!(
                pending.next().await.unwrap(),
                Some(Reply::error(1, Failure::Cancelled))
            );
            stop.send(()).unwrap();
        };
        let (result, ()) = timeout(Duration::from_secs(6), join(run, check))
            .await
            .unwrap();
        result.unwrap();
        assert_eq!(
            handle.stats(),
            Stats {
                admitted: 1,
                settled: 1,
                cancelled: 1,
                active: 0
            }
        );
    });
}
