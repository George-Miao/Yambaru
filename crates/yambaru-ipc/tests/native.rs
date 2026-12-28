use std::cell::{Cell, RefCell};
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use compio::runtime::Runtime;
use compio::time::timeout;
use futures_channel::oneshot;
use futures_util::future::join;
use yambaru_ipc::native::{
    Acceleration, Encoding, Format, MAX_OUTPUTS, Output, Pad, Report, ResolutionSource, Seat,
    Signal, SignalFailure, SignalPolicy,
};
use yambaru_ipc::{Client, Command, Failure, Outcome, Reply, Request, Server};

async fn query(path: &Path, command: Command, revision: u64) -> Reply {
    let mut request = Request::new(1, command);
    request.expected_revision = Some(revision);
    let mut client = Client::send(path, request).await.unwrap();
    client.next().await.unwrap().unwrap()
}

fn pad(id: u64) -> Pad {
    Pad {
        id,
        name: "Internal Touchpad".into(),
        drag_requested: true,
        native_drag: true,
        tap_requested: true,
        tap: true,
        tap_drag: false,
        drag_lock: false,
        acceleration: Acceleration::Yambaru,
        speed: 0.1,
        resolution_x: Some(42),
        resolution_source: ResolutionSource::Device,
        fallback_reason: None,
    }
}

const SDR: Signal = Signal {
    requested: SignalPolicy::Sdr,
    target: Encoding::Sdr,
    presented: None,
    format: None,
    sdr_white_nits: 203,
    peak_nits: None,
    link_bpc: None,
    fallback_reason: None,
    errno: None,
};

const PRESENTED_SDR: Signal = Signal {
    presented: Some(Encoding::Sdr),
    format: Some(Format::Xr24),
    ..SDR
};

fn output(generation: u64) -> Output {
    Output {
        generation,
        driver: "vkms".into(),
        connector: "Virtual-1".into(),
        width: 1280,
        height: 720,
        refresh_mhz: 60_000,
        scale: 1.0,
        signal: SDR,
        presented_frame: None,
    }
}

#[test]
fn explicit_queries_sample_local_state_without_publishing_motion_revisions() {
    Runtime::new().unwrap().block_on(async {
        let dir = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let path = dir.path().join("session");
        let server = Server::bind_at(&path).unwrap();
        let handle = server.handle();
        let state = RefCell::new(Report {
            active: true,
            outputs: vec![output(1)],
            pads: vec![pad(5)],
            seat: Seat::default(),
        });
        let samples = Cell::new(0);
        let (stop, shutdown) = oneshot::channel();
        let run = server.run_native(async { shutdown.await.unwrap() }, || {
            samples.set(samples.get() + 1);
            state.borrow().clone()
        });
        let check = async {
            let mut events = Client::send(&path, Request::new(2, Command::Subscribe))
                .await
                .unwrap();
            let initial = events.next().await.unwrap().unwrap();
            assert_eq!(initial.result, Outcome::Snapshot(handle.snapshot()));
            assert!(initial.native.is_none());
            let before = query(&path, Command::Snapshot, 0).await;
            assert_eq!(before.native.as_deref(), Some(&*state.borrow()));
            {
                let mut current = state.borrow_mut();
                current.outputs[0].presented_frame = Some(8);
                current.outputs[0].signal = PRESENTED_SDR;
                current.seat = Seat {
                    pointer: [145.5, 260.25],
                    focus: Some(27),
                    motions: 3,
                    pad_motions: 2,
                    gain_applications: 2,
                    presses: 1,
                    buttons_down: 1,
                    grabbed: true,
                    drag: true,
                    last_press_us: Some(1_234_567),
                    first_motion_after_press_us: Some(1_234_567),
                    ..Seat::default()
                };
            }
            let during = query(&path, Command::Snapshot, 0).await;
            assert_eq!(during.native.as_deref(), Some(&*state.borrow()));
            assert_eq!(before.native.unwrap().outputs[0].presented_frame, None);
            assert_eq!(before.result, during.result);
            {
                let mut current = state.borrow_mut();
                current.active = false;
                current.outputs.clear();
                current.pads.clear();
                current.seat.buttons_down = 0;
                current.seat.grabbed = false;
                current.seat.drag = false;
                current.seat.releases += 1;
            }
            let suspended = query(&path, Command::Snapshot, 0).await;
            assert_eq!(suspended.native.as_deref(), Some(&*state.borrow()));
            assert!(suspended.native.unwrap().outputs.is_empty());
            {
                let mut current = state.borrow_mut();
                current.active = true;
                current.outputs.push(output(2));
                current.pads.push(Pad {
                    acceleration: Acceleration::Libinput,
                    resolution_x: None,
                    resolution_source: ResolutionSource::Unavailable,
                    fallback_reason: Some("missing X axis".into()),
                    ..pad(6)
                });
            }
            let resumed = query(&path, Command::Snapshot, 0).await;
            assert_eq!(resumed.native.as_deref(), Some(&*state.borrow()));
            assert_eq!(resumed.native.unwrap().outputs, [output(2)]);
            let applied = query(&path, Command::TestAction, 0).await;
            assert!(applied.native.is_none());
            let Outcome::Applied(change) = applied.result else {
                panic!("expected an action receipt")
            };
            assert_eq!(change.state.revision, 1);
            let event = events.next().await.unwrap().unwrap();
            assert_eq!(event.result, Outcome::Delta(change));
            assert!(event.native.is_none());
            let stale = query(&path, Command::Snapshot, 0).await;
            assert_eq!(
                stale.result,
                Outcome::Error {
                    error: Failure::StaleRevision
                }
            );
            assert!(stale.native.is_none());
            assert_eq!(samples.get(), 4);
            // Reject oversized provider data before serialization. A failure
            // must still settle the request and leave room for the next one.
            state.borrow_mut().pads = (0..65).map(pad).collect();
            let oversized = query(&path, Command::Snapshot, 1).await;
            assert_eq!(
                oversized.result,
                Outcome::Error {
                    error: Failure::Exhausted
                }
            );
            assert!(oversized.native.is_none());
            state.borrow_mut().pads.clear();
            let after = query(&path, Command::Snapshot, 1).await;
            assert_eq!(after.native.as_deref(), Some(&*state.borrow()));
            stop.send(()).unwrap();
        };
        let (result, ()) = timeout(Duration::from_secs(3), join(run, check))
            .await
            .unwrap();
        result.unwrap();
        assert_eq!(handle.stats().admitted, handle.stats().settled);
    });
}

#[test]
fn snapshots_keep_independent_flip_histories_and_reject_partial_head_lists() {
    Runtime::new().unwrap().block_on(async {
        let dir = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let path = dir.path().join("session");
        let server = Server::bind_at(&path).unwrap();
        let handle = server.handle();
        let heads = RefCell::new(vec![
            Output {
                connector: "Virtual-2".into(),
                signal: PRESENTED_SDR,
                presented_frame: Some(13),
                ..output(1)
            },
            Output {
                signal: Signal {
                    requested: SignalPolicy::Auto,
                    target: Encoding::Pq,
                    presented: Some(Encoding::Pq),
                    format: Some(Format::Xr30),
                    peak_nits: Some(1000),
                    sdr_white_nits: 230,
                    ..SDR
                },
                presented_frame: Some(7),
                ..output(2)
            },
        ]);
        let (stop, shutdown) = oneshot::channel();
        let run = server.run_native(async { shutdown.await.unwrap() }, || Report {
            active: true,
            outputs: heads.borrow().clone(),
            pads: Vec::new(),
            seat: Seat::default(),
        });
        let check = async {
            let mut events = Client::send(&path, Request::new(2, Command::Subscribe))
                .await
                .unwrap();
            let initial = events.next().await.unwrap().unwrap();
            assert!(initial.native.is_none());
            let both = query(&path, Command::Snapshot, 0).await.native.unwrap();
            assert_eq!(both.outputs, *heads.borrow());

            // A flip alone does not prove that the expected properties latched.
            // Preserve the frame receipt but report no encoding or depth until
            // the fresh SDR fallback is confirmed.
            {
                let mut current = heads.borrow_mut();
                current[1].presented_frame = Some(8);
                current[1].signal = Signal {
                    requested: SignalPolicy::Auto,
                    fallback_reason: Some(SignalFailure::Verification),
                    sdr_white_nits: 230,
                    ..SDR
                };
            }
            let unverified = query(&path, Command::Snapshot, 0).await.native.unwrap();
            assert_eq!(unverified.outputs[0], both.outputs[0]);
            let pending = &unverified.outputs[1];
            assert_eq!(pending.presented_frame, Some(8));
            assert_eq!(pending.signal.presented, None);
            assert_eq!(pending.signal.format, None);
            assert_eq!(pending.signal.link_bpc, None);
            assert_eq!(
                pending.signal.fallback_reason,
                Some(SignalFailure::Verification)
            );
            {
                let mut current = heads.borrow_mut();
                current[1].presented_frame = Some(9);
                current[1].signal.presented = Some(Encoding::Sdr);
                current[1].signal.format = Some(Format::Xr24);
            }
            let restored = query(&path, Command::Snapshot, 0).await.native.unwrap();
            assert_eq!(restored.outputs[1].signal.requested, SignalPolicy::Auto);
            assert_eq!(restored.outputs[1].signal.presented, Some(Encoding::Sdr));
            assert_eq!(
                restored.outputs[1].signal.fallback_reason,
                Some(SignalFailure::Verification)
            );
            assert_eq!(both.outputs[1].signal.presented, Some(Encoding::Pq));
            assert_eq!(both.outputs[1].signal.link_bpc, None);

            // Replace only Virtual-1. Virtual-2 keeps its completed frame;
            // the new generation must not inherit the old generation's flip.
            heads.borrow_mut()[1] = output(3);
            let changed = query(&path, Command::Snapshot, 0).await.native.unwrap();
            assert_eq!(changed.outputs[0], both.outputs[0]);
            assert_eq!(changed.outputs[1], output(3));
            heads.borrow_mut().remove(0);
            let single = query(&path, Command::Snapshot, 0).await.native.unwrap();
            assert_eq!(single.outputs, [output(3)]);

            *heads.borrow_mut() = (0..=MAX_OUTPUTS)
                .map(|i| Output {
                    connector: format!("Virtual-{}", i + 1),
                    ..output(i as u64 + 4)
                })
                .collect();
            let overflow = query(&path, Command::Snapshot, 0).await;
            assert_eq!(
                overflow.result,
                Outcome::Error {
                    error: Failure::Exhausted
                }
            );
            assert!(overflow.native.is_none());
            heads.borrow_mut().pop();
            let full = query(&path, Command::Snapshot, 0).await.native.unwrap();
            assert_eq!(full.outputs, *heads.borrow());

            let applied = query(&path, Command::TestAction, 0).await;
            assert!(matches!(applied.result, Outcome::Applied(_)));
            let event = events.next().await.unwrap().unwrap();
            assert!(matches!(event.result, Outcome::Delta(change) if change.state.revision == 1));
            assert!(event.native.is_none());
            stop.send(()).unwrap();
        };
        let (result, ()) = timeout(Duration::from_secs(3), join(run, check))
            .await
            .unwrap();
        result.unwrap();
        assert_eq!(handle.stats().admitted, handle.stats().settled);
    });
}
