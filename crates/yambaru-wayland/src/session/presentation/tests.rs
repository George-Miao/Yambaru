use std::cell::Cell;
use std::future::poll_fn;
use std::io::{self, Write};
use std::os::unix::net::UnixStream;
use std::rc::Rc;
use std::time::{Duration, Instant};

use compio::runtime::Runtime;
use compio::time::timeout;
use protocol::{Event, Peer};
use wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind;
use yambaru_render::lease::{Commit, Lease, Output};
use yambaru_render::{Draw, Format, Layout, Plan, Renderer, Target};

use super::{Feedback, Queue, Stamp, Wake};
use crate::session::TestInput;

mod fenced;
mod primary;
mod protocol;

const LEFT: Output = Output {
    epoch: 2,
    connector: 3,
    generation: 4,
};
const RIGHT: Output = Output {
    connector: 5,
    ..LEFT
};
const PERIOD: Duration = Duration::from_millis(16);

fn target(output: Output, frame: u64) -> Target {
    Target {
        epoch: output.epoch,
        output: output.connector,
        generation: output.generation,
        frame,
        revision: frame + 3,
    }
}

fn stamp() -> Stamp {
    Stamp {
        time: Duration::new(1 << 33, 123),
        sequence: (1 << 35) + 7,
        flags: Kind::empty(),
        variable: false,
    }
}

#[test]
fn fallback_observes_a_short_gpu_frame_before_refresh_and_backs_off_on_stall() {
    let due = Instant::now();
    let submitted = due + Duration::from_micros(500);
    let ready = submitted + Duration::from_millis(2);
    let mut at = submitted;
    for _ in 0..16 {
        if at >= ready {
            break;
        }
        let next = super::recheck(at, submitted, PERIOD);
        assert!(next > at);
        at = next;
    }
    assert!(at >= ready, "excessive timer wakes");
    assert!(at < due + PERIOD, "missed despite a short GPU frame");

    let stalled = due + PERIOD * 8;
    assert!(super::recheck(stalled, submitted, PERIOD) >= stalled + PERIOD);
}

#[test]
fn coalescing_preserves_first_deadline_and_rejects_obsolete_ids() {
    let now = Instant::now();
    let mut queue = Queue::new(LEFT, PERIOD);
    let first = target(LEFT, 1);
    let latest = target(LEFT, 2);
    queue.schedule(first, now + PERIOD).unwrap();
    queue.schedule(latest, now + PERIOD * 2).unwrap();
    for stale in [
        target(RIGHT, 3),
        Target {
            generation: 9,
            ..target(LEFT, 3)
        },
        Target {
            epoch: 1,
            ..target(LEFT, 3)
        },
        Target {
            revision: 0,
            ..target(LEFT, 3)
        },
        first,
        latest,
    ] {
        assert!(queue.schedule(stale, now).is_err());
    }
    assert!(!queue.failed(first));
    assert_eq!(queue.due(now + PERIOD), Some((latest, now + PERIOD)));
    assert!(queue.failed(latest));
    assert!(queue.is_idle());
    queue.schedule(target(LEFT, 3), now + PERIOD).unwrap();
    let last = target(LEFT, 4);
    queue.schedule(last, now + PERIOD * 3).unwrap();
    assert_eq!(queue.due(now), None);
    assert_eq!(queue.deadline(), Some(now + PERIOD));
    assert_eq!(queue.due(now + PERIOD), Some((last, now + PERIOD)));
    queue.disconnect();
    assert!(queue.is_idle());
    assert!(queue.schedule(target(LEFT, 5), now).is_err());
}

#[test]
fn adaptive_feedback_uses_the_fastest_interval_only_where_the_protocol_supports_it() {
    for (version, adaptive) in [(1, 0), (2, 16_000_000)] {
        let mut peer = Peer::with_version(version);
        let head = peer.session.outputs[0].head.clone();
        peer.request(1).presented(
            &head,
            Stamp {
                variable: true,
                ..stamp()
            },
            PERIOD,
        );
        assert_eq!(
            peer.events(),
            [Event::Presented(1, 1 << 33, 123, adaptive, (1 << 35) + 7)]
        );
        peer.request(2).presented(&head, stamp(), PERIOD);
        assert_eq!(
            peer.events(),
            [Event::Presented(2, 1 << 33, 123, 16_000_000, (1 << 35) + 7)]
        );
    }
}

#[test]
fn real_feedback_is_distinct_from_pacing_and_one_shot_across_outputs() {
    let mut peer = Peer::new();
    let head = peer.session.outputs[0].head.clone();
    let token = peer.request(1);
    let active = token.clone();
    let secondary = token.clone();
    drop(token);
    assert!(peer.events().is_empty());
    peer.pace();
    assert_eq!(peer.events(), [Event::Paced(1)]);
    active.presented(&head, stamp(), PERIOD);
    secondary.presented(&head, stamp(), PERIOD);
    assert_eq!(
        peer.events(),
        [Event::Presented(1, 1 << 33, 123, 16_000_000, (1 << 35) + 7)]
    );
    drop(peer.request(2));
    let current = peer.request(3);
    let submitted = current.clone();
    drop(current);
    assert_eq!(peer.events(), [Event::Discarded(2)]);
    drop(submitted);
    assert_eq!(peer.events(), [Event::Discarded(3)]);
    let pending = peer.request(4);
    peer.destroy();
    assert!(peer.events().is_empty());
    pending.presented(&head, stamp(), PERIOD);
    assert_eq!(peer.events(), [Event::Discarded(4)]);
}

fn submit(
    queue: &mut Queue,
    renderer: &mut Renderer,
    target: Target,
    draws: &[Draw<'_>],
    feedback: Vec<Feedback>,
) {
    let now = Instant::now();
    queue.schedule(target, now).unwrap();
    materialize(queue, renderer, draws, feedback);
}

fn materialize(
    queue: &mut Queue,
    renderer: &mut Renderer,
    draws: &[Draw<'_>],
    feedback: Vec<Feedback>,
) {
    let (target, deadline) = queue.due(Instant::now()).unwrap();
    let frame = renderer
        .submit_sdr(Plan {
            target,
            deadline,
            draws,
            size: [2, 2],
            cursor: None,
            readback: false,
        })
        .unwrap();
    assert_eq!(frame.timings.thread, std::thread::current().id());
    queue.submit(frame, feedback).unwrap();
}

async fn drive(
    queue: &mut Queue,
    renderer: &mut Renderer,
    accept: impl Fn() -> io::Result<bool>,
) -> io::Result<()> {
    let stop = Instant::now() + Duration::from_secs(2);
    while !queue.is_idle() && queue.submitted().is_none() {
        let now = Instant::now();
        assert!(now < stop, "missed completion wake");
        let wake = queue
            .deadline()
            .unwrap_or(stop)
            .saturating_duration_since(now);
        if !wake.is_zero()
            && let Ok(result) = timeout(wake, poll_fn(|cx| queue.poll_ready(cx))).await
        {
            result?;
        }
        let mut called = false;
        let accepted = queue.dispatch(Instant::now(), |frame| {
            let mut padded = [0x5a; 24];
            assert!(frame.copy_xrgb8888(&mut padded, 12).unwrap());
            let red = if frame.target.output == RIGHT.connector {
                255
            } else {
                0
            };
            assert_eq!(padded[..4], [0, 0, red, 255]);
            assert_eq!(padded[8..12], [0x5a; 4]);
            called = true;
            accept()
        });
        renderer.retire().unwrap();
        let accepted = accepted?;
        if called {
            assert_eq!(accepted, queue.submitted());
            return Ok(());
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn overlap_serializes_back_buffer_access_and_retires_both_slots_on_disconnect() {
    let driver = std::env::var("VK_DRIVER_FILES").unwrap();
    assert!(driver.contains("lvp_icd") && !driver.contains(':'));
    Runtime::new().unwrap().block_on(async {
        let mut renderer = Renderer::new(None).unwrap();
        let mut peer = Peer::new();
        let output = peer.session.outputs[0].head.clone();
        let mut queue = Queue::new(LEFT, PERIOD);
        let first = target(LEFT, 1);
        let second = target(LEFT, 2);
        submit(&mut queue, &mut renderer, first, &[], vec![peer.request(1)]);
        drive(&mut queue, &mut renderer, || Ok(true)).await.unwrap();
        queue.allow_overlap();
        let now = Instant::now();
        queue.schedule(second, now).unwrap();
        let mut feedback = vec![peer.request(2)];
        assert!(
            queue
                .try_direct(second, now, &mut feedback, || panic!(
                    "second atomic commit"
                ))
                .is_err()
        );
        materialize(&mut queue, &mut renderer, &[], feedback);
        assert_eq!(queue.deadline(), None);
        assert_eq!(
            queue
                .dispatch(now + PERIOD, |_| panic!("overwrote front buffer"))
                .unwrap(),
            None
        );
        assert!(!queue.flipped(second, &output, stamp()));
        assert_eq!(queue.submitted_frame().unwrap().target, first);
        assert!(peer.events().is_empty());
        assert!(queue.flipped(first, &output, stamp()));
        assert_eq!(
            peer.events(),
            [Event::Presented(1, 1 << 33, 123, 16_000_000, (1 << 35) + 7)]
        );
        drive(&mut queue, &mut renderer, || Ok(false))
            .await
            .unwrap();
        assert_eq!(queue.submitted(), None);
        let retry = queue.deadline().unwrap();
        assert_eq!(
            queue
                .dispatch(retry - PERIOD, |_| panic!("early retry"))
                .unwrap(),
            None
        );
        assert_eq!(
            queue
                .dispatch(retry, |frame| {
                    assert_eq!(frame.target, second);
                    Ok(true)
                })
                .unwrap(),
            Some(second)
        );
        queue.allow_overlap();
        submit(
            &mut queue,
            &mut renderer,
            target(LEFT, 3),
            &[],
            vec![peer.request(3)],
        );
        queue.disconnect();
        assert!(!queue.flipped(second, &output, stamp()));
        assert_eq!(peer.events(), [Event::Discarded(2), Event::Discarded(3)]);
        drive(&mut queue, &mut renderer, || panic!("disconnected"))
            .await
            .unwrap();
        assert!(queue.is_idle());
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn stalled_output_does_not_block_acquire_input_timers_or_other_flips() {
    let driver = std::env::var("VK_DRIVER_FILES").unwrap();
    assert!(driver.contains("lvp_icd") && !driver.contains(':'));
    Runtime::new().unwrap().block_on(async {
        let mut renderer = Renderer::new(None).unwrap();
        assert!(renderer.device_name().contains("llvmpipe"));
        let mut peer = Peer::new();
        let right = peer.session.outputs[1].head.clone();
        let mut held = Queue::new(LEFT, PERIOD);
        let mut live = Queue::new(RIGHT, Duration::from_millis(1));
        let id = target(LEFT, 1);
        submit(&mut held, &mut renderer, id, &[], vec![peer.request(1)]);
        drive(&mut held, &mut renderer, || Ok(true)).await.unwrap();
        assert_eq!(held.submitted(), Some(id));
        let now = Instant::now();
        held.schedule(target(LEFT, 2), now).unwrap();
        held.schedule(target(LEFT, 3), now).unwrap();
        assert_eq!(held.deadline(), None);
        assert!(held.due(now).is_none());

        let commit = Commit {
            epoch: RIGHT.epoch,
            surface: 2,
            generation: 3,
            serial: 4,
        };
        let (wait, mut writer) = UnixStream::pair().unwrap();
        let released = Rc::new(Cell::new(0));
        let reports = released.clone();
        let lease = Lease::after(commit, wait.into(), move |id, result| {
            assert_eq!(id, commit);
            result.unwrap();
            reports.set(reports.get() + 1);
        });
        assert_eq!(
            lease.read(commit).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        let acquire = Wake::new(lease.acquire_fd().unwrap()).unwrap();
        let blocked = poll_fn(|cx| match held.poll_ready(cx) {
            std::task::Poll::Pending => acquire.poll_ready(cx),
            ready => ready,
        });
        assert!(timeout(Duration::from_millis(2), blocked).await.is_err());
        peer.session.input(TestInput::Motion(90., 100., 3));
        assert_eq!(peer.session.state.pointer.current_location().x, 90.);
        assert!(peer.events().is_empty());
        writer.write_all(&[1]).unwrap();
        timeout(Duration::from_secs(1), poll_fn(|cx| acquire.poll_ready(cx)))
            .await
            .unwrap()
            .unwrap();
        let read = lease.read(commit).unwrap();
        let texture = renderer
            .upload(
                Layout {
                    format: Format::Argb8888,
                    size: [1, 1],
                    stride: 4,
                    offset: 0,
                },
                &[0, 0, 255, 255],
            )
            .unwrap();
        drop(lease);
        assert_eq!(released.get(), 0);
        drop(read);
        assert_eq!(released.get(), 1);
        let draws = [Draw::new(&texture, [0, 0])];
        let feedback = peer.request(2);
        for serial in 1..=1000 {
            let target = target(RIGHT, serial);
            let requests = if serial == 1 {
                vec![feedback.clone()]
            } else {
                Vec::new()
            };
            submit(&mut live, &mut renderer, target, &draws, requests);
            if serial == 1 {
                drive(&mut live, &mut renderer, || Ok(false)).await.unwrap();
                assert!(live.submitted().is_none());
                assert!(live.deadline().is_some());
            }
            drive(&mut live, &mut renderer, || Ok(true)).await.unwrap();
            assert_eq!(live.submitted(), Some(target));
            assert!(!live.flipped(id, &right, stamp()));
            assert!(live.flipped(target, &right, stamp()));
            assert!(!live.flipped(target, &right, stamp()));
        }
        assert_eq!(
            peer.events(),
            [Event::Presented(2, 1 << 33, 123, 1_000_000, (1 << 35) + 7)]
        );
        assert!(held.failed(id));
        assert!(!held.failed(id));
        assert_eq!(peer.events(), [Event::Discarded(1)]);
        assert_eq!(held.due(Instant::now()).unwrap().0, target(LEFT, 3));
        // The right head is still eligible but has not snapshotted the sample
        // when the first output rejects it.
        let current = peer.request(5);
        materialize(&mut held, &mut renderer, &[], vec![current.clone()]);
        drive(&mut held, &mut renderer, || Ok(true)).await.unwrap();
        let later = target(RIGHT, 1001);
        live.schedule(later, Instant::now()).unwrap();
        assert!(held.failed(target(LEFT, 3)));
        assert!(peer.events().is_empty());
        materialize(&mut live, &mut renderer, &draws, vec![current]);
        drive(&mut live, &mut renderer, || Ok(true)).await.unwrap();
        assert!(!live.flipped(
            Target {
                generation: later.generation + 1,
                ..later
            },
            &right,
            stamp()
        ));
        assert!(live.flipped(later, &right, stamp()));
        assert_eq!(
            peer.events(),
            [Event::Presented(5, 1 << 33, 123, 1_000_000, (1 << 35) + 7)]
        );
        submit(
            &mut live,
            &mut renderer,
            target(RIGHT, 1002),
            &draws,
            vec![peer.request(3)],
        );
        let error = drive(&mut live, &mut renderer, || {
            Err(io::ErrorKind::PermissionDenied.into())
        })
        .await
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(live.is_idle());
        assert_eq!(peer.events(), [Event::Discarded(3)]);
        submit(
            &mut live,
            &mut renderer,
            target(RIGHT, 1003),
            &draws,
            vec![peer.request(4)],
        );
        live.disconnect();
        assert!(live.deadline().is_some());
        drive(&mut live, &mut renderer, || {
            panic!("presented after disconnect")
        })
        .await
        .unwrap();
        assert!(live.is_idle());
        assert_eq!(peer.events(), [Event::Discarded(4)]);
        assert_eq!(renderer.retire().unwrap(), 0);
        assert_eq!(released.get(), 1);
    });
}
