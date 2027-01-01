use std::io;
use std::task::{Context, Waker};
use std::time::Instant;

use wayland_protocols::wp::presentation_time::client::wp_presentation_feedback::Kind;
use yambaru_kms::FlipMode;

use super::{
    Event, LEFT, PERIOD, Peer, Queue, Renderer, Runtime, Target, drive, materialize, stamp, target,
};

#[test]
fn only_the_matching_direct_flip_presents_and_unblocks_the_next_plan() {
    let mut peer = Peer::new();
    let head = peer.session.outputs[0].head.clone();
    let mut queue = Queue::new(LEFT, PERIOD);
    let now = Instant::now();
    let id = target(LEFT, 1);
    let mut feedback = vec![peer.request(1)];
    let other = feedback[0].clone();
    queue.schedule(id, now).unwrap();
    assert_eq!(
        queue
            .try_direct(id, now, &mut feedback, || Ok(Some(FlipMode::Sync)))
            .unwrap(),
        Some(FlipMode::Sync)
    );
    assert!(feedback.is_empty());
    assert_eq!(queue.submitted(), Some(id));
    assert!(queue.submitted_frame().is_none());

    let next = target(LEFT, 3);
    let due = now + PERIOD;
    queue.schedule(target(LEFT, 2), due).unwrap();
    queue.schedule(next, due + PERIOD).unwrap();
    assert!(queue.due(due).is_none());
    assert_eq!(queue.deadline(), None);
    assert!(
        queue
            .poll_ready(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    assert_eq!(
        queue.dispatch(due, |_| panic!("resubmitted")).unwrap(),
        None
    );
    assert!(
        queue
            .try_direct(next, due, &mut feedback, || panic!("busy"))
            .is_err()
    );
    for stale in [
        Target {
            generation: id.generation + 1,
            ..id
        },
        Target {
            revision: id.revision + 1,
            ..id
        },
        next,
    ] {
        assert!(!queue.flipped(stale, &head, stamp()));
    }
    assert!(peer.events().is_empty());

    let mut flip = stamp();
    flip.flags = super::Kind::Vsync;
    assert!(queue.flipped(id, &head, flip));
    assert!(!queue.flipped(id, &head, flip));
    other.presented(&head, stamp(), PERIOD);
    assert_eq!(
        peer.events(),
        [Event::Presented(1, 1 << 33, 123, 16_000_000, (1 << 35) + 7)]
    );
    assert_eq!(peer.flags(), Kind::Vsync | Kind::ZeroCopy);
    assert_eq!(queue.due(due), Some((next, due)));
}

#[test]
fn async_still_waits_for_its_flip_and_does_not_promise_retrace() {
    let mut peer = Peer::new();
    let head = peer.session.outputs[0].head.clone();
    let mut queue = Queue::new(LEFT, PERIOD);
    let now = Instant::now();
    let first = target(LEFT, 1);
    let second = target(LEFT, 2);
    let mut feedback = vec![peer.request(1)];
    queue.schedule(first, now).unwrap();
    queue
        .try_direct(first, now, &mut feedback, || Ok(Some(FlipMode::Async)))
        .unwrap();
    queue.schedule(second, now).unwrap();
    assert!(queue.due(now).is_none());
    assert!(peer.events().is_empty());
    let mut flip = stamp();
    flip.flags = super::Kind::HwCompletion;
    flip.sequence = 0;
    assert!(queue.flipped(first, &head, flip));
    assert_eq!(queue.due(now), Some((second, now)));
    assert_eq!(
        peer.events(),
        [Event::Presented(1, 1 << 33, 123, 16_000_000, 0)]
    );
    assert_eq!(peer.flags(), Kind::HwCompletion | Kind::ZeroCopy);
}

#[test]
fn stale_and_rejected_submissions_leave_the_plan_and_requests_with_the_caller() {
    let mut peer = Peer::new();
    let mut queue = Queue::new(LEFT, PERIOD);
    let now = Instant::now();
    let old = target(LEFT, 1);
    let id = target(LEFT, 2);
    let mut feedback = vec![peer.request(1)];
    queue.schedule(old, now).unwrap();
    queue.schedule(id, now + PERIOD).unwrap();
    for (plan, deadline) in [(old, now), (id, now + PERIOD)] {
        let error = queue
            .try_direct(plan, deadline, &mut feedback, || panic!("obsolete plan"))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }
    let error = queue
        .try_direct(id, now, &mut feedback, || {
            Err(io::ErrorKind::BrokenPipe.into())
        })
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    assert_eq!(
        queue
            .try_direct(id, now, &mut feedback, || Ok(None))
            .unwrap(),
        None
    );
    assert_eq!(queue.due(now), Some((id, now)));
    assert_eq!(queue.submitted(), None);
    assert!(peer.events().is_empty());
    drop(feedback);
    assert_eq!(peer.events(), [Event::Discarded(1)]);
}

#[test]
fn failure_and_disconnect_discard_direct_feedback_without_fence_retirement() {
    let mut peer = Peer::new();
    let head = peer.session.outputs[0].head.clone();
    let mut queue = Queue::new(LEFT, PERIOD);
    let now = Instant::now();
    let first = target(LEFT, 1);
    let second = target(LEFT, 2);
    let last = target(LEFT, 3);
    let mut feedback = vec![peer.request(1)];
    queue.schedule(first, now).unwrap();
    assert_eq!(
        queue
            .try_direct(first, now, &mut feedback, || Ok(Some(FlipMode::Async)))
            .unwrap(),
        Some(FlipMode::Async)
    );
    queue.schedule(second, now).unwrap();
    assert!(!queue.failed(last));
    assert!(queue.failed(first));
    assert!(!queue.failed(first));
    assert!(!queue.flipped(first, &head, stamp()));
    assert_eq!(peer.events(), [Event::Discarded(1)]);
    assert_eq!(queue.due(now), Some((second, now)));

    feedback.push(peer.request(2));
    assert_eq!(
        queue
            .try_direct(second, now, &mut feedback, || Ok(Some(FlipMode::Sync)))
            .unwrap(),
        Some(FlipMode::Sync)
    );
    queue.schedule(last, now).unwrap();
    queue.disconnect();
    assert!(queue.is_idle());
    assert!(!queue.flipped(second, &head, stamp()));
    assert!(
        queue
            .try_direct(last, now, &mut feedback, || panic!("detached"))
            .is_err()
    );
    assert_eq!(peer.events(), [Event::Discarded(2)]);
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn refusal_composes_the_same_plan_without_zero_copy_feedback() {
    let driver = std::env::var("VK_DRIVER_FILES").unwrap();
    assert!(driver.contains("lvp_icd") && !driver.contains(':'));
    Runtime::new().unwrap().block_on(async {
        let mut renderer = Renderer::new(None).unwrap();
        assert!(renderer.device_name().contains("llvmpipe"));
        let mut peer = Peer::new();
        let head = peer.session.outputs[0].head.clone();
        let mut queue = Queue::new(LEFT, PERIOD);
        let now = Instant::now();
        let id = target(LEFT, 1);
        let mut feedback = vec![peer.request(1)];
        queue.schedule(id, now).unwrap();
        assert_eq!(
            queue
                .try_direct(id, now, &mut feedback, || Ok(None))
                .unwrap(),
            None
        );
        materialize(&mut queue, &mut renderer, &[], feedback);
        drive(&mut queue, &mut renderer, || Ok(true)).await.unwrap();
        assert_eq!(queue.submitted_frame().unwrap().target, id);
        assert!(queue.flipped(id, &head, stamp()));
        assert_eq!(
            peer.events(),
            [Event::Presented(1, 1 << 33, 123, 16_000_000, (1 << 35) + 7)]
        );
        assert!(!peer.flags().contains(Kind::ZeroCopy));
    });
}
