use std::thread;

use yambaru_harness::{Clock, Completion, FakeDisplay};

#[test]
fn late_completion_cannot_target_a_replugged_output() {
    let mut clock = Clock::default();
    let mut display = FakeDisplay::new(1);
    let old = display.plug(3).unwrap();
    let slow = display.submit(old, 20).unwrap();
    assert!(display.unplug(old));
    let new = display.plug(3).unwrap();
    assert!(!display.unplug(old));
    assert!(display.submit(old, 1).is_none());
    let fast = display.submit(new, 10).unwrap();
    let other = display.plug(4).unwrap();
    let tied = display.submit(other, 10).unwrap();

    clock.advance_to(9).unwrap();
    assert_eq!(display.poll(&clock), None);
    clock.advance_to(10).unwrap();
    assert_eq!(display.poll(&clock), Some(Completion::Ready(fast)));
    assert_eq!(display.poll(&clock), Some(Completion::Ready(tied)));
    assert_eq!(display.poll(&clock), None);
    clock.advance_to(20).unwrap();
    assert!(clock.advance_to(19).is_err());
    assert_eq!(display.poll(&clock), Some(Completion::Stale(slow)));
    assert_eq!(display.poll(&clock), None);
}

#[test]
fn submission_records_the_caller_and_rejects_other_sessions() {
    let mut display = FakeDisplay::new(2);
    let output = display.plug(3).unwrap();
    let previous = FakeDisplay::new(1).plug(3).unwrap();
    assert!(display.submit(previous, 0).is_none());
    let submit = thread::spawn(move || {
        display.submit(output, 0).unwrap();
        display
    });
    let caller = submit.thread().id();
    let mut display = submit.join().unwrap();
    let Some(Completion::Ready(frame)) = display.poll(&Clock::default()) else {
        panic!("an immediate submission should be ready");
    };
    assert_eq!(frame.submitter, caller);
}
