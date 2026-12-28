use std::cell::Cell;
use std::future::poll_fn;
use std::io;
use std::os::unix::net;
use std::pin::pin;
use std::time::Duration;

use compio::buf::BufResult;
use compio::io::AsyncReadExt;
use compio::net::UnixStream;
use compio::runtime::{CancelToken, Runtime};
use compio::time::timeout;
use futures_util::future::join;
use futures_util::poll;

use super::{Inbox, Turn, private_dir};
use crate::desktop::State;
use crate::native::{
    Lock, Mouse, PlacementEffect, PlacementOutput, PlacementWorkspace, Report, Seat, Setting,
};
use crate::protocol::{receive, send};
use crate::server::inbox::Answer;
use crate::{Command, Failure, Handle, Outcome, Reply, Request, Server, Source};

fn report(position: f64) -> Report {
    Report {
        active: true,
        lock: None,
        outputs: vec![],
        pads: vec![],
        seat: Seat {
            pointer: [position, 25.0],
            ..Seat::default()
        },
        keyboard: None,
        switches: None,
        mice: None,
    }
}

fn placed() -> Report {
    let mut sample = report(11.0);
    sample.seat.focus = Some(5);
    sample.seat.initial_placement = Some(PlacementEffect {
        output: PlacementOutput::Matched,
        workspace: PlacementWorkspace::New,
        floating: true,
    });
    sample
}

fn transition(handle: &Handle) {
    // The current head list was already empty. Neither entering protection
    // nor returning to an empty desktop advances the status cursor.
    handle.revoke_native();
    handle.publish_desktop(State::default());
}

// Poll the production driver one turn at a time. The callback runs after a
// successful sample has settled in its reply reservation and before the
// serving job gets another poll. There is no socket write until that poll.
fn reservation(redacted: bool) {
    Runtime::new().unwrap().block_on(async {
        let dir = private_dir();
        let path = dir.path().join("session");
        let server = Server::bind_at(&path).unwrap();
        let handle = server.handle();
        handle.publish_desktop(State::default());
        let before = handle.snapshot();
        let samples = Cell::new(0);
        let (stop, shutdown) = futures_channel::oneshot::channel();
        let mut driver = pin!(server.run_native(async { shutdown.await.unwrap() }, || {
            let index = samples.get();
            samples.set(index + 1);
            let mut sample = report(if index == 0 { 11.0 } else { 43.0 });
            if index == 1 || (redacted && index == 0) {
                sample.redact(Lock::Covering);
            }
            sample
        }));
        let run = poll_fn(|cx| {
            let previous = samples.get();
            let result = driver.as_mut().poll(cx);
            if previous == 0 && samples.get() == 1 {
                assert_eq!(handle.stats().settled, 1);
                transition(&handle);
                transition(&handle);
            }
            result
        });
        let check = async {
            let query = async |id| {
                let stream = UnixStream::connect(&path).await.unwrap();
                send(&stream, &Request::new(id, Command::Snapshot))
                    .await
                    .unwrap();
                receive(&stream).await.unwrap().unwrap()
            };
            let first = query(1).await;
            if redacted {
                assert_eq!(first.native.unwrap().lock, Some(Lock::Covering));
            } else {
                assert!(
                    first.native.is_none(),
                    "disclosed a reserved pre-lock report"
                );
                assert_eq!(first, Reply::error(1, Failure::Cancelled));
            }
            let locked = query(2).await;
            let mut expected = report(43.0);
            expected.redact(Lock::Covering);
            assert_eq!(locked.native.as_deref(), Some(&expected));
            transition(&handle);
            let restored = query(3).await;
            assert_eq!(restored.result, Outcome::Snapshot(before));
            assert_eq!(restored.native.as_deref(), Some(&report(43.0)));
            stop.send(()).unwrap();
        };
        let (result, ()) = timeout(Duration::from_secs(2), join(run, check))
            .await
            .unwrap();
        result.unwrap();
    });
}

#[test]
fn reserved_native_report_cannot_cross_a_lock_and_restoration() {
    reservation(false);
}

#[test]
fn redacted_reservations_survive_locker_and_output_changes() {
    reservation(true);
}

#[test]
fn losing_the_owner_revokes_only_old_placement_reservations() {
    Runtime::new().unwrap().block_on(async {
        let handle = Handle::new(1, 1);
        let inbox = Inbox::new(&handle, 1);
        let query = async |id| {
            let Answer::Ready(reply) = inbox
                .request(
                    Request::new(id, Command::Snapshot),
                    Source::Ipc {
                        pid: std::process::id(),
                        request_id: id,
                    },
                    None,
                )
                .await
            else {
                panic!("snapshot returned a lock receipt");
            };
            reply
        };
        let mut plain = pin!(query(1));
        assert!(poll!(plain.as_mut()).is_pending());
        inbox.dispatch(1, Some(&|| report(43.0)), None);
        assert!(!handle.placement_pending());

        let mut stale = pin!(query(2));
        assert!(poll!(stale.as_mut()).is_pending());
        inbox.dispatch(1, Some(&placed), None);
        assert!(handle.placement_pending());
        handle.revoke_placement();
        assert!(!handle.placement_pending());

        // An identical effect is eligible again before either writer runs.
        let mut fresh = pin!(query(3));
        assert!(poll!(fresh.as_mut()).is_pending());
        inbox.dispatch(1, Some(&placed), None);
        assert_eq!(stale.await, Reply::error(2, Failure::Cancelled));
        assert_eq!(plain.await.native.as_deref(), Some(&report(43.0)));
        assert!(handle.placement_pending());
        assert_eq!(fresh.await.native.as_deref(), Some(&placed()));
        assert!(!handle.placement_pending());

        {
            let mut abandoned = pin!(query(4));
            assert!(poll!(abandoned.as_mut()).is_pending());
            inbox.dispatch(1, Some(&placed), None);
            assert!(handle.placement_pending());
        }
        assert!(!handle.placement_pending());

        for (id, revoke) in [
            (5, Handle::revoke_native as fn(&Handle)),
            (6, Handle::close),
        ] {
            let mut request = pin!(query(id));
            assert!(poll!(request.as_mut()).is_pending());
            inbox.dispatch(1, Some(&placed), None);
            assert!(handle.placement_pending());
            revoke(&handle);
            assert!(!handle.placement_pending());
            assert_eq!(request.await, Reply::error(id, Failure::Cancelled));
        }
    });
}

enum Boundary {
    Protection,
    Placement,
    Desktop,
}

fn partial(sample: fn() -> Report, boundary: Boundary) {
    Runtime::new().unwrap().block_on(async {
        let dir = private_dir();
        let server = Server::bind_at(dir.path().join("session")).unwrap();
        let handle = server.handle();
        handle.publish_desktop(State::default());
        let (peer, socket) = net::UnixStream::pair().unwrap();
        rustix::net::sockopt::set_socket_send_buffer_size(&socket, 4096).unwrap();
        let stream = UnixStream::from_std(socket).unwrap();
        let mut peer = UnixStream::from_std(peer).unwrap();
        let inbox = Inbox::new(&handle, 1);
        let turn = Turn(Cell::new(1));
        let stop = CancelToken::new();
        let mut job = pin!(server.serve(stream, &inbox, &stop, &turn));
        let receipt = sample().seat.initial_placement.is_some();
        let interrupted = match boundary {
            Boundary::Protection => true,
            Boundary::Placement => receipt,
            Boundary::Desktop => false,
        };
        let sample = || {
            let mut sample = sample();
            let setting = Setting {
                requested: None,
                effective: None,
            };
            sample.mice = Some(
                (0..64)
                    .map(|id| Mouse {
                        id,
                        name: "x".repeat(250),
                        natural_scroll: setting,
                        left_handed: setting,
                    })
                    .collect(),
            );
            sample
        };
        let drive = poll_fn(|cx| {
            let result = job.as_mut().poll(cx);
            inbox.dispatch(1, Some(&sample), None);
            result
        });
        let check = async {
            send(&peer, &Request::new(1, Command::Snapshot))
                .await
                .unwrap();
            let size = peer.read_u32().await.unwrap() as usize;
            assert!(size > 16_000);
            assert_eq!(handle.placement_pending(), receipt);
            match boundary {
                Boundary::Protection => {
                    transition(&handle);
                    transition(&handle);
                }
                Boundary::Placement => handle.revoke_placement(),
                Boundary::Desktop => handle.reject_desktop(),
            }
            assert_eq!(handle.placement_pending(), receipt && !interrupted);
            let BufResult(result, bytes) = peer.read_exact(Vec::with_capacity(size)).await;
            if interrupted {
                assert!(bytes.len() < size, "completed a revoked native frame");
                assert_eq!(result.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
            } else {
                result.unwrap();
                let reply: Reply = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(reply.native.as_deref(), Some(&sample()));
                stop.clone().cancel();
            }
        };
        timeout(Duration::from_secs(2), async {
            let (result, ()) = join(drive, check).await;
            assert_eq!(result.is_err(), interrupted);
            assert!(!handle.placement_pending());
        })
        .await
        .unwrap();
    });
}

#[test]
fn partially_written_native_report_is_not_completed_after_restoration() {
    partial(|| report(11.0), Boundary::Protection);
    partial(placed, Boundary::Protection);
}

#[test]
fn losing_the_owner_interrupts_only_writers_with_placement() {
    partial(placed, Boundary::Placement);
    partial(|| report(11.0), Boundary::Placement);
}

#[test]
fn completed_placement_write_releases_the_owner_after_a_desktop_rejection() {
    partial(placed, Boundary::Desktop);
}
