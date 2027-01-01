use std::time::Duration;

use super::{Event, Motion, Timing};
use crate::geometry::{Point, Rect, Scale, Size};

fn rect(x: i32, y: i32, width: u32, height: u32) -> Rect {
    Rect {
        origin: Point { x, y },
        size: Size::new(width, height).unwrap(),
    }
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

#[test]
fn malformed_timings_cannot_extend_a_transition_or_wrap_to_instant() {
    for bad in [
        Timing::new(2001, 0, 0, 0, 0),
        Timing::new(0, u16::MAX, 0, 0, 0),
        Timing::new(0, 0, 2001, 0, 0),
        Timing::new(0, 0, 0, 2001, 0),
        Timing::new(0, 0, 0, 0, 2001),
    ] {
        assert!(bad.is_none());
    }

    let timing = Timing::new(2000, 0, 0, 0, 0).unwrap();
    let slot = rect(-1, 3, 1, 1);
    let motion = Motion::open(slot, ms(100), timing);
    let first = motion.sample(ms(0));
    assert_eq!(first.event, Event::Open);
    assert_eq!((first.opacity, first.progress), (0.0, 0.0));
    assert_eq!(first.elapsed, Duration::ZERO);
    assert!(first.active);
    let last = motion.sample(ms(2100) - Duration::from_nanos(1));
    assert!(last.active && last.progress < 1.0);
    let end = motion.sample(ms(2100));
    assert_eq!(end.event, Event::Stable);
    assert_eq!((end.opacity, end.progress), (1.0, 1.0));
    assert!(!end.active);
    assert_eq!(motion.sample(Duration::MAX), end);
}

#[test]
fn repeated_layout_does_not_restart_motion_or_shift_the_deadline() {
    let timing = Timing::new(0, 200, 80, 0, 0).unwrap();
    let start = rect(0, 5, 101, 33);
    let goal = rect(240, 5, 101, 33);
    let mut motion = Motion::open(start, ms(0), timing);
    let shown = motion.sample(ms(0));
    assert!(!shown.active);
    assert_eq!(shown.opacity, 1.0);
    motion.retarget(shown, goal, ms(101), timing);
    for (elapsed, x) in [(0, 0), (50, 38), (100, 120), (150, 203)] {
        let now = ms(101 + elapsed);
        motion.retarget(shown, goal, now, timing);
        let sample = motion.sample(now);
        assert_eq!(sample.event, Event::Move);
        assert_eq!(sample.elapsed, ms(elapsed));
        assert_eq!(sample.progress, elapsed as f32 / 200.0);
        assert_eq!(sample.slot, rect(x, 5, 101, 33));
    }
    let end = motion.sample(ms(301));
    assert_eq!(end.slot, goal);
    assert!(!end.active);
    motion.retarget(shown, goal, ms(400), timing);
    assert_eq!(motion.sample(ms(400)), end);
}

#[test]
fn interrupted_resize_and_reversal_use_shown_edges_and_opacity_not_queued_ones() {
    let timing = Timing::new(100, 20, 80, 60, 40).unwrap();
    let first = rect(-10, 0, 73, 1);
    let goal = rect(90, -8, 123, 3);
    let mut motion = Motion::open(first, ms(10), timing);
    let shown = motion.sample(ms(60));
    assert_eq!(shown.opacity, 0.5);
    motion.retarget(shown, first, ms(70), timing);
    assert_eq!(motion.sample(ms(70)).event, Event::Open);
    motion.retarget(shown, goal, ms(90), timing);
    assert_eq!(motion.sample(ms(90)).opacity, 0.5);
    let shown = motion.sample(ms(130));
    assert_eq!(shown.event, Event::Resize);
    assert_eq!(shown.slot, rect(40, -4, 98, 2));
    assert_eq!(shown.opacity, 0.75);
    assert_eq!(motion.sample(ms(170)).slot, goal);
    motion.retarget(shown, first, ms(180), timing);
    let reversed = motion.sample(ms(180));
    assert_eq!(reversed.slot, shown.slot);
    assert_eq!(reversed.opacity, shown.opacity);
    assert_eq!(motion.sample(ms(220)).opacity, 0.875);
    let end = motion.sample(ms(260));
    assert_eq!(end.slot, first);
    assert!(!end.active);
}

#[test]
fn close_freezes_the_last_shown_pose_and_can_reverse_before_expiry() {
    let timing = Timing::new(100, 100, 100, 60, 100).unwrap();
    let first = rect(0, 0, 100, 100);
    let mut motion = Motion::open(first, ms(0), timing);
    motion.close(motion.sample(ms(0)), ms(10), timing);
    let hidden = motion.sample(ms(10));
    assert!(!hidden.active);
    assert_eq!(hidden.opacity, 0.0);
    motion.retarget(hidden, first, ms(20), timing);
    let shown = motion.sample(ms(70));
    motion.retarget(shown, rect(200, 0, 100, 100), ms(70), timing);
    let shown = motion.sample(ms(120));
    motion.close(shown, ms(180), timing);
    let fading = motion.sample(ms(210));
    assert_eq!(fading.event, Event::Close);
    assert_eq!(fading.slot, rect(100, 0, 100, 100));
    assert_eq!(fading.opacity, 0.375);
    motion.close(fading, ms(210), timing);
    let closed = motion.sample(ms(240));
    assert!(!closed.active);
    assert_eq!(closed.opacity, 0.0);
    motion.retarget(fading, fading.slot, ms(240), timing);
    assert_eq!(motion.sample(ms(240)).opacity, fading.opacity);
    assert_eq!(motion.sample(ms(290)).opacity, 0.6875);
    assert_eq!(motion.sample(ms(340)).opacity, 1.0);
}

#[test]
fn release_spring_is_time_based_and_local_to_the_directly_tracked_placement() {
    let timing = Timing::new(0, 200, 200, 0, 200).unwrap();
    let start = rect(0, 7, 10, 11);
    let end = rect(1000, 7, 10, 11);
    let direct = Motion::track(start);
    let shown = direct.sample(ms(0));
    let mut release = direct;
    release.settle(shown, end, ms(0), timing);
    assert_eq!(release.sample(ms(0)).slot, start);
    let mid = release.sample(ms(100));
    assert_eq!(mid.event, Event::Settle);
    assert_eq!(mid.slot.origin.x, 911);
    release.retarget(mid, end, ms(100), timing);
    assert_eq!(release.sample(ms(100)), mid);
    let mut x = 0;
    for time in 0..200 {
        let sample = release.sample(ms(time));
        assert!(sample.active && (x..=1000).contains(&sample.slot.origin.x));
        x = sample.slot.origin.x;
    }
    let settled = release.sample(ms(200));
    assert!(!settled.active);
    assert_eq!(settled.slot, end);
    assert_eq!(direct.sample(ms(200)), shown);
}

#[test]
fn reduced_motion_snaps_even_during_an_unchanged_destination_or_exit() {
    let start = rect(-40, 31, 20, 1);
    let end = rect(200, 7, 10, 11);
    let mut motion = Motion::open(start, ms(0), Timing::REDUCED);
    assert_eq!(motion.sample(ms(0)), Motion::track(start).sample(ms(0)));
    motion.retarget(motion.sample(ms(0)), end, ms(0), Timing::default());
    let mid = motion.sample(ms(20));
    assert!(mid.active);
    motion.retarget(mid, end, ms(20), Timing::REDUCED);
    let snapped = motion.sample(ms(20));
    assert_eq!(snapped.slot, end);
    assert!(!snapped.active);
    motion.settle(snapped, start, ms(20), Timing::REDUCED);
    let snapped = motion.sample(ms(20));
    assert_eq!(snapped.slot, start);
    assert!(!snapped.active);
    motion.close(snapped, ms(20), Timing::default());
    motion.close(motion.sample(ms(30)), ms(30), Timing::REDUCED);
    let gone = motion.sample(ms(30));
    assert_eq!(gone.opacity, 0.0);
    assert!(!gone.active);
}

#[test]
fn nonbinary_smoothstep_rounds_ties_up_in_both_directions() {
    let timing = Timing::new(0, 200, 200, 0, 0).unwrap();
    let mut left = Motion::track(rect(-125, 125, 1, 1));
    let mut right = Motion::track(rect(-124, 125, 1, 1));
    left.retarget(left.sample(ms(0)), rect(0, 0, 1, 1), ms(0), timing);
    right.retarget(right.sample(ms(0)), rect(1, 0, 3, 3), ms(0), timing);

    // Smoothstep(1/10) = 7/250, so the shared edge advances exactly 3.5.
    for (time, x, y) in [
        (ms(20) - Duration::from_nanos(1), -122, 122),
        (ms(20), -121, 122),
        (ms(20) + Duration::from_nanos(1), -121, 121),
    ] {
        let a = left.sample(time).slot;
        let b = right.sample(time).slot;
        assert_eq!(a, rect(x, y, 1, 1));
        assert_eq!(a.right(), i64::from(b.origin.x));
        assert_eq!(a.origin.y, b.origin.y);
        assert!(!a.contains(b.origin));
        assert!(b.contains(b.origin));
    }
}

#[test]
fn signed_edges_stay_shared_and_one_unit_wide_across_the_entire_scene() {
    let timing = Timing::new(0, 2000, 2000, 0, 2000).unwrap();
    let scale = Scale::new(180).unwrap();
    let lo = i32::MIN;
    let hi = i32::MAX;
    let wide = hi as u32;
    let mut left = Motion::track(rect(lo, lo, 1, 1));
    let mut right = Motion::track(rect(lo + 1, lo, 1, 1));
    left.retarget(left.sample(ms(0)), rect(hi - 1, hi, 1, 1), ms(0), timing);
    right.retarget(right.sample(ms(0)), rect(hi, hi, wide, wide), ms(0), timing);
    for time in 0..=2000 {
        let a = left.sample(ms(time)).slot;
        let b = right.sample(ms(time)).slot;
        assert_eq!(a.size, Size::new(1, 1).unwrap());
        assert_eq!(a.right(), i64::from(b.origin.x));
        assert_eq!(a.origin.y, b.origin.y);
        assert_eq!(scale.pixels(a).right, scale.pixels(b).left);
    }
    assert_eq!(left.sample(ms(1000)).slot.origin, Point { x: -1, y: 0 });
    let last = ms(2000) - Duration::from_nanos(1);
    assert_eq!(right.sample(last).slot.right(), i64::from(hi) * 2);
    let start = rect(lo + 1, lo, 1, 1);
    right.retarget(right.sample(ms(2000)), start, ms(2000), timing);
    assert_eq!(right.sample(ms(2000) + last).slot, start);
}

#[test]
fn fullscreen_takes_over_an_unfinished_maximize_with_the_same_destination() {
    let target = rect(0, 0, 640, 480);
    let mut motion = Motion::track(rect(0, 0, 320, 480));
    let timing = Timing::new(0, 200, 200, 0, 0).unwrap();
    motion.retarget(motion.sample(ms(0)), target, ms(0), timing);
    let shown = motion.sample(ms(50));
    motion = Motion::expand(shown, target, ms(100), timing);
    let first = motion.sample(ms(100));
    assert_eq!(first.slot, shown.slot);
    assert_eq!(first.event, Event::Expand);
    motion.retarget(first, target, ms(190), timing);
    assert!(motion.sample(ms(190)).slot.size.width() > shown.slot.size.width());
    assert_eq!(motion.sample(ms(300)).slot, target);
    assert!(!motion.sample(ms(300)).active);
}

#[test]
fn default_motion_matches_wall_time_at_the_displayed_edges() {
    let timing = Timing::default();
    let start = rect(-1000, 0, 320, 480);
    let target = rect(0, 0, 320, 480);
    let mut motion = Motion::track(start);
    motion.retarget(motion.sample(ms(0)), target, ms(5), timing);
    // Critical response of a unit mass at k=800. At 120 Hz the first
    // samples are small; skipping frames does not change the trajectory.
    for (elapsed, x) in [
        (8, -978),
        (16, -924),
        (50, -587),
        (100, -226),
        (200, -23),
        (325, -1),
    ] {
        let s = motion.sample(ms(5 + elapsed));
        assert_eq!(s.slot, rect(x, 0, 320, 480));
        assert!(s.active);
    }
    assert!(!motion.sample(ms(331)).active);
    let wide = rect(0, 0, 1320, 480);
    let mut resize = Motion::track(target);
    resize.retarget(resize.sample(ms(0)), wide, ms(20), timing);
    let grow = resize.sample(ms(120));
    assert_eq!(grow.slot.size.width(), 1094);
    let reverse = Motion::expand(grow, target, ms(145), timing);
    assert_eq!(reverse.sample(ms(145)).slot, grow.slot);
    assert_eq!(reverse.sample(ms(245)).slot.size.width(), 495);
    assert_eq!(reverse.sample(ms(471)).slot, target);
}

#[test]
fn independent_duration_overrides_do_not_replace_other_curves() {
    let timing = Timing::configured(None, Some(0), None, None, None).unwrap();
    let slot = rect(0, 0, 100, 180);
    let mut window = Motion::open(slot, ms(0), timing);
    assert_eq!(window.sample(ms(75)).opacity, 0.96875);
    let full = window.sample(ms(150));
    assert!(!full.active);
    window.close(full, ms(150), timing);
    assert_eq!(window.sample(ms(225)).opacity, 0.25);
    assert_eq!(window.sample(ms(300)).opacity, 0.);
    assert_eq!(timing.workspace(false).phase(ms(0)), 1.);
    let landing = timing.workspace(true);
    assert_eq!((480. * landing.phase(ms(50))).round(), 225.);
    assert!(landing.phase(ms(291)) < 1.);
    assert_eq!(landing.phase(ms(292)), 1.);
}
