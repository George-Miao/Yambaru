use std::num::NonZeroU32;

use super::pad::{calibration, filter};
use super::seat::{Control, Motion, Seat};
use super::{Config, Event, Gesture, Owner, Phase, Profile, ResolutionSource};
use crate::Trackpad;

const LEFT: Control = Control::Button(0x110);

#[test]
fn deferred_profile_survives_cancel_and_replug_without_carrying_a_grab() {
    let mut seat = Seat::new(Config::default());
    let mut first = filter(40, 0.1);
    let raw = (2.75, -0.25);
    let before = seat.motion(1, 5_000, raw, Motion::Pad(&mut first), || (74.0, 10.0));
    assert!(matches!(before, Event::Motion { delta, .. } if delta.0 > 0.0 && delta.0 < 1.0));
    assert!(matches!(
        seat.control(1, LEFT, true, 6_100),
        Some(Event::Button { down: true, .. })
    ));

    let mut config = Config::default();
    let profile = Profile {
        tap: false,
        drag: true,
        speed: -0.3,
        resolution_x: NonZeroU32::new(80),
    };
    config.pads.insert(
        "Pad".into(),
        Profile {
            drag: false,
            ..profile
        },
    );
    config.pads.insert("i2c-pad".into(), profile);
    seat.reload(config).unwrap();
    let mut invalid = Config::default();
    invalid.default.speed = f64::NAN;
    assert!(seat.reload(invalid).is_err());
    assert!(seat.pending.is_some() && !seat.settle());
    let event = seat.motion(1, 6_100, raw, Motion::Pad(&mut first), || (74.0, 10.0));
    let mut reference = Trackpad::new(40.0).unwrap();
    reference.motion(5_000, raw.0, raw.1);
    let expected = reference.motion(6_100, raw.0, raw.1);
    assert!(
        matches!(event, Event::Motion { delta, raw: original, time_us: 6_100 }
        if delta == expected && original == raw)
    );

    let mut events = Vec::new();
    seat.cancel(1, 8_000, &mut |event| events.push(event));
    assert!(matches!(
        events.as_slice(),
        [Event::Button {
            down: false,
            cancelled: true,
            ..
        }]
    ));
    assert!(seat.settle());
    assert!(seat.pending.is_none() && !seat.busy());
    let selected = seat.applied.profile(Some("i2c-pad"), "Pad");
    assert_eq!(selected, profile);
    assert!(!seat.applied.profile(None, "Pad").drag);
    let (source, x) = calibration(Ok(35), selected);
    assert_eq!((source, x), (ResolutionSource::Override, Ok(80)));
    let mut second = filter(x.unwrap(), selected.speed);
    seat.control(2, LEFT, true, 9_001);
    // A queued release from the old event node cannot finish the new drag.
    assert!(seat.control(1, LEFT, false, 0).is_none());
    assert_eq!(seat.count(true), 1);
    let event = seat.motion(2, 9_001, raw, Motion::Pad(&mut second), || (74.0, 10.0));
    let mut rest = Trackpad::new(80.0).unwrap();
    rest.set_speed(-0.3).unwrap();
    assert!(
        matches!(event, Event::Motion { delta, .. } if delta == rest.motion(9_001, raw.0, raw.1))
    );
    // Native 3 -> 1 can produce a release timestamp of zero.
    assert!(matches!(
        seat.control(2, LEFT, false, 0),
        Some(Event::Button {
            down: false,
            cancelled: false,
            time: 0,
            ..
        })
    ));
    assert_eq!((seat.stats.presses, seat.stats.releases), (2, 2));
}

#[test]
fn a_resuming_pad_uses_the_applied_profile_until_the_other_device_releases() {
    let mut seat = Seat::default();
    seat.control(2, LEFT, true, 2_000);
    for speed in [0.5, 0.8] {
        let mut next = Config::default();
        next.default.speed = speed;
        next.default.drag = false;
        next.default.resolution_x = NonZeroU32::new(64);
        seat.reload(next).unwrap();
    }
    let mut events = Vec::new();
    seat.cancel(1, 3_000, &mut |event| events.push(event));
    assert!(events.is_empty());
    assert!(!seat.settle());
    let resumed = seat.applied.profile(None, "Pad");
    assert_eq!(resumed.speed, 0.1);
    assert!(resumed.drag);
    assert_eq!(
        calibration(Ok(32), resumed),
        (ResolutionSource::Device, Ok(32))
    );

    seat.control(2, LEFT, false, 4_000);
    assert!(seat.settle());
    let changed = seat.applied.profile(None, "Pad");
    assert_eq!(changed.speed, 0.8);
    assert!(!changed.drag);
    assert_eq!(
        calibration(Ok(32), changed),
        (ResolutionSource::Override, Ok(64))
    );
}

#[test]
fn fast_start_uses_only_nonzero_motion_from_the_pressing_device() {
    let mut seat = Seat::default();
    let time = 7_456_789;
    seat.control(1, LEFT, true, time);
    let mouse = seat.motion(2, time - 5, (1.0, 3.0), Motion::Mouse, || (5.0, 6.0));
    assert!(matches!(
        mouse,
        Event::Motion {
            delta: (5.0, 6.0),
            raw: (1.0, 3.0),
            ..
        }
    ));
    let profile = Profile::default();
    assert_eq!(
        calibration(Err("missing"), profile),
        (ResolutionSource::Unavailable, Err("missing"))
    );
    let fallback = seat.motion(3, time + 20, (0.5, 2.0), Motion::Fallback, || (2.0, 4.0));
    assert!(matches!(
        fallback,
        Event::Motion {
            delta: (2.0, 4.0),
            ..
        }
    ));
    assert_eq!(
        calibration(Ok(23), profile),
        (ResolutionSource::Device, Ok(23))
    );
    let mut pad = filter(23, 0.1);
    seat.motion(1, time - 1, (0.0, 0.0), Motion::Pad(&mut pad), || {
        (0.0, 0.0)
    });
    assert_eq!(seat.stats.first_motion_after_press_us, None);
    for t in [time, time + 2_000] {
        seat.motion(1, t, (0.125, 0.0), Motion::Pad(&mut pad), || (2.0, 4.0));
    }
    seat.control(1, LEFT, false, time + 5_000);
    let stats = seat.stats;
    assert_eq!(stats.last_press_us, Some(time));
    assert_eq!(stats.first_motion_after_press_us, Some(time));
    assert_eq!(
        (stats.motions, stats.pad_motions, stats.gain_applications),
        (5, 4, 3)
    );
}

#[test]
fn residual_swipes_are_consumed_and_other_sequences_keep_their_owner() {
    let mut seat = Seat::default();
    let update = Phase::Update {
        delta: (3.25, 0.0),
        scale: 1.15,
        rotation: -2.0,
    };
    for phase in [Phase::Begin, update, Phase::End { cancelled: false }] {
        assert!(seat.gesture(1, Gesture::Swipe, 3, phase, 1).is_none());
    }
    assert_eq!(seat.stats.swipes_3, 1);
    assert_eq!(seat.stats.presses, 0);
    assert!(!seat.busy());
    for phase in [Phase::Begin, update] {
        assert!(matches!(
            seat.gesture(1, Gesture::Swipe, 4, phase, 2),
            Some(Event::Gesture {
                owner: Owner::Navigation,
                ..
            })
        ));
        assert!(
            matches!(seat.gesture(2, Gesture::Pinch, 2, phase, 3), Some(Event::Gesture { owner: Owner::Client, phase: p, .. }) if p == phase)
        );
    }
    assert_eq!(seat.stats.swipes_4, 1);
    seat.reload(Config::default()).unwrap();
    let mut events = Vec::new();
    seat.cancel(2, 4_000, &mut |event| events.push(event));
    assert!(matches!(
        events.as_slice(),
        [Event::Gesture {
            owner: Owner::Client,
            phase: Phase::End { cancelled: true },
            ..
        }]
    ));
    assert!(seat.gesture(2, Gesture::Pinch, 2, update, 5).is_none());
    assert!(!seat.settle());
    seat.gesture(1, Gesture::Swipe, 4, Phase::End { cancelled: false }, 6);
    assert!(seat.settle());
}

#[test]
fn cancelling_a_shared_button_revokes_a_transfer_but_preserves_other_keys() {
    let mut seat = Seat::default();
    let key = Control::Key(42);
    for control in [LEFT, key] {
        assert!(seat.control(1, control, true, 5_000).is_some());
        assert!(seat.control(2, control, true, 6_000).is_none());
    }
    assert_eq!((seat.count(true), seat.count(false)), (1, 1));
    let mut events = Vec::new();
    seat.cancel(1, 7_000, &mut |event| events.push(event));
    assert!(matches!(
        events.as_slice(),
        [Event::Button {
            cancelled: true,
            down: false,
            ..
        }]
    ));
    assert!(seat.control(2, LEFT, false, 8_000).is_none());
    assert!(matches!(
        seat.control(2, key, false, 8_000),
        Some(Event::Key {
            down: false,
            code: 42,
            ..
        })
    ));
    assert_eq!((seat.count(true), seat.count(false)), (0, 0));
}
