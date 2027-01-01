use std::num::NonZeroU32;

use smithay::backend::input::{Axis, AxisSource};
use smithay::input::pointer::AxisFrame;

use super::pad::{calibration, filter};
use super::seat::{Control, Motion, Seat, VtKey};
use super::{
    BATCH, Config, Event, Gesture, GestureState, MouseProfile, Owner, Phase, Profile, Queue,
    ResolutionSource,
};
use crate::Trackpad;

const LEFT: Control = Control::Button(0x110);

#[test]
fn vt_keys_require_a_complete_chord_on_one_keyboard() {
    let mask = |keys: &[u32]| VtKey::mask(|code| keys.contains(&code));
    assert_eq!(mask(&[29, 56, 59, 68, 87, 88]), 0xe01);
    assert_eq!(mask(&[97, 100, 60, 69, 86]), 0x002);
    assert_eq!(mask(&[29, 100, 69, 86]), 0);
    assert_eq!(mask(&[29, 59]) | mask(&[56, 59]), 0);
    assert_eq!(mask(&[97, 56]) | mask(&[88]), 0);
}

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
        ..Profile::default()
    };
    config.pads.insert(
        "Pad".into(),
        Profile {
            drag: false,
            ..profile
        },
    );
    config.pads.insert("i2c-pad".into(), profile);
    seat.reload(config, Queue::Drained).unwrap();
    let mut invalid = Config::default();
    invalid.default.speed = f64::NAN;
    assert!(seat.reload(invalid, Queue::Drained).is_err());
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
fn queued_wheel_frames_keep_the_profile_that_produced_them_across_release_and_reload() {
    for frames in [1, BATCH - 1, 2 * BATCH] {
        let mut initial = Config::default();
        initial.mouse.natural_scroll = Some(false);
        let mut seat = Seat::new(initial);
        seat.control(3, LEFT, true, 1_000);
        let mut next = Config::default();
        next.mouse.natural_scroll = Some(true);
        seat.reload(next, Queue::Drained).unwrap();

        let mut input = 0..=frames;
        loop {
            let queue = Queue::drain(|| {
                let i = input.next()?;
                if i == 0 {
                    seat.control(3, LEFT, false, 2_000);
                } else {
                    let wheel = AxisFrame::new(i as u32 + 2)
                        .source(AxisSource::Wheel)
                        .value(Axis::Vertical, 15.)
                        .v120(Axis::Vertical, 120);
                    assert_eq!(seat.applied.mouse.natural_scroll, Some(false));
                    seat.axis(4, wheel);
                }
                Some(())
            });
            if queue == Queue::Drained {
                assert!(seat.settle());
                break;
            }
            // Reload between bounded turns after the button is already up.
            seat.reload(Config::default(), queue).unwrap();
            assert_eq!(seat.applied.mouse.natural_scroll, Some(false));
        }
        assert_eq!(
            seat.applied.mouse.natural_scroll,
            (frames < BATCH - 1).then_some(true)
        );
    }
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
        seat.reload(next, Queue::Drained).unwrap();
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
fn removing_a_pad_finishes_only_its_unstopped_finger_axes() {
    let mut seat = Seat::default();
    let finger = |time| AxisFrame::new(time).source(AxisSource::Finger);
    let vertical = finger(1).value(Axis::Vertical, 3.);
    seat.axis(1, vertical.value(Axis::Horizontal, -2.));
    seat.axis(2, vertical);
    seat.axis(1, finger(2).stop(Axis::Vertical));
    seat.axis(
        3,
        AxisFrame::new(2)
            .source(AxisSource::Wheel)
            .value(Axis::Vertical, 10.),
    );
    seat.reload(Config::default(), Queue::Drained).unwrap();

    let mut events = Vec::new();
    for id in [3, 1, 1] {
        seat.cancel(id, 3_000, &mut |event| events.push(event));
    }
    assert!(matches!(
        events.as_slice(),
        [Event::Axis { device: 1, frame }]
        if frame.stop == (true, false) && frame.source == Some(AxisSource::Finger)
    ));
    assert!(!seat.settle());

    seat.axis(2, finger(4).stop(Axis::Vertical));
    assert!(seat.settle());
    seat.cancel(2, 5_000, &mut |_| panic!("duplicate terminal scroll frame"));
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
        assert!(seat.take_consumed_gesture());
        assert!(!seat.take_consumed_gesture());
    }
    assert_eq!(seat.stats.swipes_3, 1);
    let reserved = seat.stats.last_gesture.unwrap();
    assert_eq!(
        (
            reserved.kind,
            reserved.fingers,
            reserved.owner,
            reserved.state
        ),
        (Gesture::Swipe, 3, None, GestureState::Ended)
    );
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
    let pinch = seat.stats.last_gesture.unwrap();
    assert_eq!(
        (pinch.kind, pinch.fingers, pinch.owner, pinch.state),
        (Gesture::Pinch, 2, Some(Owner::Client), GestureState::Active)
    );
    seat.reload(Config::default(), Queue::Drained).unwrap();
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
    let latest = seat.stats.last_gesture.unwrap();
    assert_eq!(
        (latest.kind, latest.state),
        (Gesture::Pinch, GestureState::Cancelled)
    );
}

#[test]
fn latest_begin_survives_overlapping_devices_but_not_a_private_interval() {
    let mut seat = Seat::default();
    seat.gesture(1, Gesture::Pinch, 2, Phase::Begin, 1);
    seat.gesture(2, Gesture::Pinch, 4, Phase::Begin, 2);
    seat.cancel(1, 3_000, &mut drop);
    let active = seat.stats.last_gesture.unwrap();
    assert_eq!(
        (active.fingers, active.owner, active.state),
        (4, Some(Owner::Navigation), GestureState::Active)
    );
    seat.gesture(2, Gesture::Pinch, 2, Phase::End { cancelled: true }, 4);
    let latest = seat.stats.last_gesture.unwrap();
    assert_eq!((latest.fingers, latest.state), (4, GestureState::Cancelled));

    seat.measure(false);
    seat.gesture(2, Gesture::Swipe, 3, Phase::Begin, 5);
    seat.gesture(2, Gesture::Swipe, 3, Phase::End { cancelled: false }, 5);
    assert!(!seat.take_consumed_gesture());
    seat.gesture(1, Gesture::Hold, 2, Phase::Begin, 5);
    seat.cancel(1, 6_000, &mut drop);
    seat.measure(true);
    assert!(seat.stats.last_gesture.is_none());
    seat.gesture(1, Gesture::Swipe, 4, Phase::Begin, 7);
    seat.gesture(1, Gesture::Swipe, 4, Phase::End { cancelled: false }, 8);
    assert_eq!(seat.stats.last_gesture.unwrap().state, GestureState::Ended);
}

#[test]
fn shared_secondary_press_reports_overlap_and_only_the_last_physical_up() {
    let right = Control::Button(0x111);
    for (first_up, last_up) in [(1, 2), (2, 1)] {
        let mut seat = Seat::default();
        assert!(matches!(
            seat.control(1, right, true, 1_000),
            Some(Event::Button {
                device: 1,
                code: 0x111,
                down: true,
                ..
            })
        ));
        assert!(seat.control(1, right, true, 2_000).is_none());
        assert!(matches!(
            seat.control(2, right, true, 3_000),
            Some(Event::ButtonShared { code: 0x111 })
        ));
        assert_eq!(seat.count(true), 1);
        assert!(seat.control(first_up, right, false, 4_000).is_none());
        assert_eq!(seat.count(true), 1);
        assert!(matches!(
            seat.control(last_up, right, false, 5_000),
            Some(Event::Button {
                device, code: 0x111, down: false, time: 5, cancelled: false,
            }) if device == last_up
        ));
        assert!(!seat.busy());
    }
}

#[test]
fn disconnect_after_button_handoff_cancels_from_the_remaining_mouse() {
    let mut seat = Seat::default();
    let right = Control::Button(0x111);
    seat.control(1, right, true, 1_000);
    seat.control(2, right, true, 2_000);
    assert!(seat.control(1, right, false, 3_000).is_none());
    seat.cancel(1, 4_000, &mut |_| {
        panic!("former holder released the button")
    });
    let mut events = Vec::new();
    seat.cancel(2, 5_000, &mut |event| events.push(event));
    assert!(matches!(
        events.as_slice(),
        [Event::Button {
            device: 2,
            code: 0x111,
            down: false,
            time: 5,
            cancelled: true,
        }]
    ));
    assert!(seat.control(2, right, false, 6_000).is_none());
    assert!(!seat.busy());
}

#[test]
fn cancelling_a_shared_button_revokes_a_transfer_but_preserves_other_keys() {
    let mut seat = Seat::default();
    let key = Control::Key(42);
    assert!(seat.control(1, LEFT, true, 5_000).is_some());
    assert!(seat.control(1, key, true, 5_000).is_some());
    assert!(matches!(
        seat.control(2, LEFT, true, 6_000),
        Some(Event::ButtonShared { code: 0x110 })
    ));
    assert!(seat.control(2, key, true, 6_000).is_none());
    assert_eq!((seat.count(true), seat.count(false)), (1, 1));
    let mut events = Vec::new();
    seat.cancel(1, 7_000, &mut |event| events.push(event));
    assert!(matches!(
        events.as_slice(),
        [
            Event::Button {
                device: 1,
                cancelled: true,
                down: false,
                ..
            },
            Event::KeyRevoked {
                device: 1,
                code: 42
            }
        ]
    ));
    assert_eq!((seat.count(true), seat.count(false)), (0, 1));
    assert!(seat.control(2, LEFT, false, 8_000).is_none());
    assert!(matches!(
        seat.control(2, key, false, 8_000),
        Some(Event::Key {
            device: 1,
            down: false,
            code: 42,
            cancelled: true,
            time: 8,
        })
    ));
    assert_eq!((seat.count(true), seat.count(false)), (0, 0));
}

#[test]
fn ordinary_owner_release_keeps_its_identity_until_the_last_holder_leaves() {
    let key = Control::Key(30);
    for cancel_last in [false, true] {
        let mut seat = Seat::default();
        assert!(matches!(
            seat.control(7, key, true, 1_000),
            Some(Event::Key {
                device: 7,
                down: true,
                cancelled: false,
                ..
            })
        ));
        for id in [7, 8, 9] {
            assert!(seat.control(id, key, true, 2_000).is_none());
        }
        seat.cancel(8, 3_000, &mut |_| panic!("non-owner released the key"));
        assert!(seat.control(7, key, false, 4_000).is_none());
        // An unrelated holder can leave after the origin's physical up
        // without revoking its still-live logical press.
        assert!(seat.control(8, key, true, 6_000).is_none());
        seat.cancel(8, 7_000, &mut |_| panic!("duplicate revoked origin"));
        assert_eq!(seat.count(false), 1);
        let mut edges = Vec::new();
        if cancel_last {
            seat.cancel(9, 8_000, &mut |event| edges.push(event));
        } else {
            edges.extend(seat.control(9, key, false, 8_000));
        }
        assert!(
            matches!(edges.as_slice(), [Event::Key{device:7,code:30,down:false,time:8,cancelled}] if *cancelled == cancel_last)
        );
        assert_eq!(seat.count(false), 0);
    }
}

#[test]
fn disconnect_after_kernel_ups_revokes_pending_release_without_unbalancing_duplicate_keys() {
    let mut seat = Seat::default();
    let action = Control::Key(33);
    let letter = Control::Key(30);
    let witness = Control::Key(32);
    for key in [action, letter, witness] {
        assert!(matches!(
            seat.control(7, key, true, 1_000),
            Some(Event::Key {
                device: 7,
                down: true,
                ..
            })
        ));
    }
    for key in [action, letter] {
        assert!(seat.control(9, key, true, 2_000).is_none());
    }
    // Linux input_disconnect_device releases keys in code order before
    // disconnecting evdev. This dispatch has not observed close_restricted.
    assert!(seat.control(7, letter, false, 3_000).is_none());
    assert!(matches!(
        seat.control(7, witness, false, 3_000),
        Some(Event::Key {
            device: 7,
            code: 32,
            down: false,
            ..
        })
    ));
    assert!(seat.control(7, action, false, 3_000).is_none());
    assert_eq!(seat.count(false), 2);

    let mut cancelled = Vec::new();
    seat.cancel(7, 4_000, &mut |event| cancelled.push(event));
    assert!(matches!(
        cancelled.as_slice(),
        [
            Event::KeyRevoked {
                device: 7,
                code: 33
            },
            Event::KeyRevoked {
                device: 7,
                code: 30
            }
        ]
    ));
    seat.cancel(7, 5_000, &mut |_| panic!("revoked twice"));
    assert_eq!(seat.count(false), 2);
    for (key, expected) in [(action, 33), (letter, 30)] {
        assert!(
            matches!(seat.control(9, key, false, 6_000), Some(Event::Key {
            device:7,code,down:false,cancelled:true,time:6
        }) if code == expected)
        );
    }
    assert_eq!(seat.count(false), 0);
}

#[test]
fn a_repressed_origin_cannot_escape_revocation_by_becoming_a_duplicate() {
    let mut seat = Seat::default();
    let key = Control::Key(33);
    seat.control(7, key, true, 1_000);
    seat.control(9, key, true, 2_000);
    seat.control(7, key, false, 3_000);
    assert!(seat.control(7, key, true, 4_000).is_none());
    let mut events = Vec::new();
    seat.cancel(7, 5_000, &mut |event| events.push(event));
    assert!(matches!(
        events.as_slice(),
        [Event::KeyRevoked {
            device: 7,
            code: 33
        }]
    ));
    assert!(matches!(
        seat.control(9, key, false, 6_000),
        Some(Event::Key {
            device: 7,
            code: 33,
            down: false,
            cancelled: true,
            ..
        })
    ));
}

#[test]
fn mouse_and_pad_overrides_are_independent_and_reset_after_the_grab() {
    let mut config = Config::default();
    config.default.disable_while_typing = Some(false);
    config.mouse.left_handed = Some(true);
    config.mice.insert(
        "Mouse".into(),
        MouseProfile {
            left_handed: Some(false),
            natural_scroll: Some(true),
        },
    );
    config.mice.insert(
        "usb-path".into(),
        MouseProfile {
            left_handed: Some(true),
            natural_scroll: Some(false),
        },
    );
    let mut seat = Seat::new(config);
    seat.control(3, LEFT, true, 1_000);
    seat.reload(Config::default(), Queue::Drained).unwrap();
    assert_eq!(
        seat.applied
            .mouse_profile(Some("usb-path"), "Mouse")
            .natural_scroll,
        Some(false)
    );
    assert_eq!(
        seat.applied
            .mouse_profile(Some("other"), "Mouse")
            .natural_scroll,
        Some(true)
    );
    assert_eq!(
        seat.applied.mouse_profile(None, "Pointer").left_handed,
        Some(true)
    );
    let pad = seat.applied.profile(Some("usb-path"), "Mouse");
    assert_eq!(pad.disable_while_typing, Some(false));
    assert_eq!(pad.left_handed, None);
    seat.control(3, LEFT, false, 2_000);
    assert!(seat.settle());
    assert_eq!(
        seat.applied.mouse_profile(Some("usb-path"), "Mouse"),
        MouseProfile::default()
    );
    assert_eq!(seat.applied.profile(None, "Pad").disable_while_typing, None);
}
