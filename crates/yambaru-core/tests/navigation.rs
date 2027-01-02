use yambaru_core::control::{Click, Control};
use yambaru_core::navigation::{Action, Axis, Kind, Navigation, Preview, Sequence};
use yambaru_core::{Desktop, OutputId, SavedOutput, WorkspaceId};

// Three named workspaces followed by a real, unconsumed tail.
fn strip() -> (Desktop, OutputId, [WorkspaceId; 4]) {
    let mut desktop = Desktop::new(1);
    let output = desktop.connect(SavedOutput::new("panel", None)).unwrap();
    for name in ["mail", "work", "docs"] {
        let tail = *desktop.list(output).unwrap().last().unwrap();
        desktop.rename(tail, Some(name)).unwrap();
    }
    let ids: [_; 4] = desktop.list(output).unwrap().try_into().unwrap();
    desktop.activate(output, ids[1]).unwrap();
    (desktop, output, ids)
}

fn start(nav: &mut Navigation, desktop: &Desktop, output: OutputId) -> Sequence {
    nav.begin(desktop, output, 4, Kind::Swipe, Axis::Horizontal, true)
        .unwrap()
}

#[test]
fn diagonal_lock_retains_fractional_motion_and_never_commits_on_cancel() {
    let (d, output, [_, workspace, _, _]) = strip();
    let mut nav = Navigation::default();
    let seq = start(&mut nav, &d, output);
    nav.swipe(&d, seq, -11.75, 0.);
    assert_eq!(nav.preview(), None);
    nav.swipe(&d, seq, -0.25, -12.);
    assert_eq!(nav.preview(), None);
    nav.swipe(&d, seq, -0.5, 0.);
    nav.swipe(&d, seq, -124.5, -300.);
    assert_eq!(
        nav.preview(),
        Some(Preview::Pan {
            output,
            workspace,
            delta: 137
        })
    );
    assert_eq!(nav.end(&d, seq, true), None);
    assert_eq!(nav.preview(), None);
    assert_eq!(nav.end(&d, seq, false), None);
    assert_eq!(d.active(output), Some(workspace));

    let seq = start(&mut nav, &d, output);
    nav.swipe(&d, seq, -20., 1.);
    nav.swipe(&d, seq, 38., -260.);
    assert_eq!(
        nav.end(&d, seq, false),
        Some(Action::Pan {
            output,
            workspace,
            delta: -18
        })
    );
    assert_eq!(nav.end(&d, seq, false), None);
}

#[test]
fn a_reversal_can_cross_the_origin_but_release_moves_at_most_one_neighbor() {
    let (mut d, output, [previous, origin, next, _]) = strip();
    let mut nav = Navigation::default();
    let seq = start(&mut nav, &d, output);
    nav.swipe(&d, seq, 1., -120.);
    assert_eq!(
        nav.preview(),
        Some(Preview::Switch {
            output,
            origin,
            destination: next,
            axis: Axis::Vertical,
            delta: -120
        })
    );
    nav.swipe(&d, seq, 700., 120.);
    assert_eq!(nav.preview(), None);
    nav.swipe(&d, seq, 0., 96.);
    assert_eq!(
        nav.preview(),
        Some(Preview::Switch {
            output,
            origin,
            destination: previous,
            axis: Axis::Vertical,
            delta: 96
        })
    );
    assert_eq!(
        nav.end(&d, seq, false),
        Some(Action::Activate {
            output,
            workspace: previous
        })
    );
    assert_eq!(d.active(output), Some(origin));

    d.activate(output, previous).unwrap();
    let seq = start(&mut nav, &d, output);
    nav.swipe(&d, seq, 0., 300.);
    assert_eq!(nav.preview(), None);
    nav.swipe(&d, seq, 0., -2000.);
    assert_eq!(
        nav.end(&d, seq, false),
        Some(Action::Activate {
            output,
            workspace: origin
        })
    );
    let seq = start(&mut nav, &d, output);
    nav.swipe(&d, seq, 0., -95.99);
    assert_eq!(nav.end(&d, seq, false), None);
    let seq = start(&mut nav, &d, output);
    nav.swipe(&d, seq, 0., -96.);
    nav.swipe(&d, seq, 0., 220.);
    assert_eq!(nav.end(&d, seq, false), None);
}

#[test]
fn catching_a_slide_counts_only_the_part_beyond_the_origin_for_another_switch() {
    let (d, output, [previous, origin, next, _]) = strip();
    for (travel, delta, destination, commit) in [
        (-120., 180, previous, None),
        (-300., 0, previous, None),
        (-395.99, -96, next, None),
        (-396., -96, next, Some(next)),
        (95.99, 396, previous, None),
        (96., 396, previous, Some(previous)),
    ] {
        let mut nav = Navigation::default();
        let seq = start(&mut nav, &d, output);
        nav.swipe(&d, seq, 0., travel);
        nav.catch_slide(seq, Axis::Vertical, previous, 300.);
        assert_eq!(
            nav.preview(),
            Some(Preview::Switch {
                output,
                origin,
                destination,
                axis: Axis::Vertical,
                delta
            })
        );
        assert_eq!(
            nav.end(&d, seq, false),
            commit.map(|workspace| Action::Activate { output, workspace })
        );
    }
}

#[test]
fn vertical_pan_keeps_a_separate_horizontal_switch_threshold() {
    let (d, output, [_, origin, next, _]) = strip();
    let mut nav = Navigation::default();
    let begin = |nav: &mut Navigation| {
        nav.begin(&d, output, 3, Kind::Swipe, Axis::Vertical, true)
            .unwrap()
    };
    let seq = begin(&mut nav);
    assert_eq!(nav.swipe_origin(), Some(origin));
    nav.swipe(&d, seq, -1., -15.);
    nav.swipe(&d, seq, -200., -6.5);
    assert_eq!(
        nav.preview(),
        Some(Preview::Pan {
            output,
            workspace: origin,
            delta: 22
        })
    );
    assert_eq!(
        nav.end(&d, seq, false),
        Some(Action::Pan {
            output,
            workspace: origin,
            delta: 22
        })
    );
    assert_eq!(nav.swipe_origin(), None);

    for (dx, cancelled, commit) in [
        (-95.99, false, false),
        (-96., true, false),
        (-96., false, true),
    ] {
        let seq = begin(&mut nav);
        nav.swipe(&d, seq, dx, 2.);
        nav.swipe(&d, seq, 0., 140.);
        assert_eq!(
            nav.preview(),
            Some(Preview::Switch {
                output,
                origin,
                destination: next,
                axis: Axis::Horizontal,
                delta: -96,
            })
        );
        assert_eq!(
            nav.end(&d, seq, cancelled),
            commit.then_some(Action::Activate {
                output,
                workspace: next
            })
        );
    }
}

#[test]
fn compositor_button_chords_block_entry_until_the_last_release() {
    let (d, output, _) = strip();
    let mut control = Control::default();
    let mut nav = Navigation::default();
    control.consume(0x110);
    control.consume(0x5ff);
    assert_eq!(control.release(0x110), Click::Consume);
    assert_eq!(control.release(0x111), Click::Forward);
    assert_eq!(
        nav.begin(
            &d,
            output,
            4,
            Kind::Swipe,
            Axis::Horizontal,
            !control.has_consumed()
        ),
        None
    );
    assert!(!nav.overview(&d, output, !control.has_consumed()));
    assert_eq!(control.release(0x5ff), Click::Consume);
    assert!(nav.overview(&d, output, !control.has_consumed()));
}

#[test]
fn capture_and_foreign_sequences_cannot_steal_a_live_decision() {
    let (mut d, output, [_, workspace, _, _]) = strip();
    let other = d.connect(SavedOutput::new("dock", None)).unwrap();
    let mut nav = Navigation::default();
    assert_eq!(
        nav.begin(&d, output, 4, Kind::Swipe, Axis::Horizontal, false),
        None
    );
    assert!(!nav.overview(&d, output, false));
    let late = start(&mut nav, &d, output);
    nav.remove_device(4);
    assert_eq!(nav.sequence(), None);
    let seq = start(&mut nav, &d, output);
    assert_eq!(
        nav.begin(&d, other, 2, Kind::Swipe, Axis::Vertical, true),
        None
    );
    assert_eq!(
        nav.begin(&d, output, 4, Kind::Pinch, Axis::Horizontal, true),
        None
    );
    assert!(!nav.overview(&d, output, true));
    nav.swipe(&d, late, 0., 140.);
    nav.pinch(&d, seq, 0.4);
    nav.remove_device(2);
    assert_eq!(nav.end(&d, late, true), None);
    assert_eq!(nav.sequence(), Some(seq));
    nav.swipe(&d, seq, -20., 0.);
    assert_eq!(
        nav.end(&d, seq, false),
        Some(Action::Pan {
            output,
            workspace,
            delta: 20
        })
    );
}

#[test]
fn output_generation_origin_and_neighbor_changes_invalidate_the_gesture() {
    let (mut d, output, [a, b, c, _]) = strip();
    let mut nav = Navigation::default();
    let seq = start(&mut nav, &d, output);
    nav.swipe(&d, seq, 0., -160.);
    d.move_before(c, b).unwrap();
    assert_eq!(nav.end(&d, seq, false), None);
    assert_eq!(nav.preview(), None);
    let seq = start(&mut nav, &d, output);
    nav.swipe(&d, seq, -90., 0.);
    d.activate(output, a).unwrap();
    nav.reconcile(&d);
    d.activate(output, b).unwrap();
    assert_eq!(nav.end(&d, seq, false), None);

    let seq = start(&mut nav, &d, output);
    nav.swipe(&d, seq, 0., 200.);
    d.disconnect(output).unwrap();
    let fresh = d.connect(SavedOutput::new("panel", None)).unwrap();
    assert_ne!(output, fresh);
    assert_eq!(d.active(fresh), Some(b));
    assert_eq!(nav.end(&d, seq, false), None);
    assert_eq!(
        nav.begin(&d, output, 4, Kind::Swipe, Axis::Horizontal, true),
        None
    );
    assert!(!nav.active());
}

#[test]
fn pinch_is_reversible_and_uses_the_keyboard_selection_path() {
    let (d, output, [previous, origin, next, tail]) = strip();
    let mut nav = Navigation::default();
    for (scale, cancelled) in [(0.9, false), (0.55, true)] {
        let seq = nav
            .begin(&d, output, 7, Kind::Pinch, Axis::Horizontal, true)
            .unwrap();
        nav.pinch(&d, seq, 0.5);
        nav.pinch(&d, seq, scale);
        assert_eq!(nav.end(&d, seq, cancelled), None);
        assert!(!nav.active());
    }
    let seq = nav
        .begin(&d, output, 7, Kind::Pinch, Axis::Horizontal, true)
        .unwrap();
    nav.pinch(&d, seq, 0.8);
    assert_eq!(nav.end(&d, seq, false), None);
    assert_eq!(nav.sequence(), None);
    assert_eq!(
        nav.preview(),
        Some(Preview::Overview {
            output,
            origin,
            previous: Some(previous),
            selected: origin,
            next: Some(next)
        })
    );
    assert_eq!(nav.confirm(&d, Some(tail)), None);
    nav.browse(&d, 17.5);
    nav.browse(&d, 30.5);
    assert_eq!(
        nav.preview(),
        Some(Preview::Overview {
            output,
            origin,
            previous: Some(origin),
            selected: next,
            next: Some(tail)
        })
    );
    nav.remove_device(7);
    assert_eq!(nav.confirm(&d, None), None);
    assert_eq!(d.active(output), Some(origin));

    assert!(nav.overview(&d, output, true));
    nav.browse(&d, 180.);
    assert_eq!(
        nav.preview(),
        Some(Preview::Overview {
            output,
            origin,
            previous: Some(next),
            selected: tail,
            next: None
        })
    );
    nav.browse(&d, -48.);
    assert_eq!(
        nav.confirm(&d, None),
        Some(Action::Activate {
            output,
            workspace: next
        })
    );
    assert_eq!(nav.confirm(&d, None), None);
    assert!(nav.overview(&d, output, true));
    nav.browse(&d, 48.);
    assert_eq!(
        nav.confirm(&d, Some(tail)),
        Some(Action::Activate {
            output,
            workspace: tail
        })
    );
    assert_eq!(d.active(output), Some(origin));
}

#[test]
fn numbered_cards_keep_their_ordinal_when_browsed_and_retire_with_the_session() {
    let (d, output, [first, origin, next, tail]) = strip();
    let mut nav = Navigation::default();
    assert!(nav.overview(&d, output, true));
    let shown = nav.labels().unwrap();
    assert_eq!(shown.selected(), 2);
    assert_eq!(nav.jump(&d, shown, 22, 4), None);
    assert_eq!(nav.jump(&d, shown, 22, 1), Some(first));
    nav.browse(&d, 40.);
    nav.step(&d, shown, true);
    nav.browse(&d, 9.);
    let advanced = nav.labels().unwrap();
    assert_eq!(advanced.selected(), 3);
    assert_eq!(nav.jump(&d, shown, 22, 2), None);
    assert_eq!(nav.jump(&d, advanced, 22, 1), None);
    assert_eq!(nav.jump(&d, advanced, 22, 2), Some(origin));
    assert_eq!(nav.jump(&d, advanced, 22, 4), Some(tail));
    assert_eq!(d.active(output), Some(origin));
    nav.step(&d, shown, false);
    let card = nav.jump(&d, nav.labels().unwrap(), 22, 3).unwrap();
    assert_eq!(
        nav.confirm(&d, Some(card)),
        Some(Action::Activate {
            output,
            workspace: next
        })
    );
    assert_eq!(nav.labels(), None);

    let pinch = nav
        .begin(&d, output, 8, Kind::Pinch, Axis::Horizontal, true)
        .unwrap();
    nav.pinch(&d, pinch, 0.5);
    nav.end(&d, pinch, false);
    assert_eq!(nav.jump(&d, shown, 22, 1), None);
    let current = nav.labels().unwrap();
    nav.step(&d, shown, true);
    assert_eq!(nav.labels(), Some(current));
    assert_eq!(nav.jump(&d, current, 22, 2), Some(origin));
    assert_eq!(
        nav.confirm(&d, Some(origin)),
        Some(Action::Activate {
            output,
            workspace: origin
        })
    );
    assert!(!nav.active());
    assert!(nav.overview(&d, output, true));
    assert_eq!(nav.jump(&d, current, 22, 3), None);
}

#[test]
fn multi_digit_jumps_require_the_full_visible_number_on_one_page() {
    let (mut d, output, [_, origin, _, _]) = strip();
    for index in 4..=11 {
        let tail = *d.list(output).unwrap().last().unwrap();
        d.rename(tail, Some(&format!("desk{index}"))).unwrap();
    }
    let list = d.list(output).unwrap();
    let (ninth, tenth, eleventh, last) = (list[8], list[9], list[10], list[11]);
    let mut nav = Navigation::default();
    assert!(nav.overview(&d, output, true));
    nav.browse(&d, 8. * 48.);
    let keys = nav.labels().unwrap();
    assert_eq!(keys.selected(), 10);
    assert_eq!(nav.jump(&d, keys, 22, 0), None);
    assert_eq!(nav.jump(&d, keys, 22, 9), Some(ninth));
    assert_eq!(nav.jump(&d, keys, 22, 1), None);
    assert_eq!(nav.jump(&d, keys, 23, 0), None);
    assert_eq!(nav.jump(&d, keys, 22, 1), None);
    nav.remove_device(22);
    assert_eq!(nav.jump(&d, keys, 22, 0), None);
    assert_eq!(nav.jump(&d, keys, 22, 1), None);
    nav.remove_device(23);
    assert_eq!(nav.jump(&d, keys, 22, 0), Some(tenth));
    assert_eq!(nav.jump(&d, keys, 22, 1), None);
    assert_eq!(nav.jump(&d, keys, 22, 1), Some(eleventh));
    assert_eq!(nav.jump(&d, keys, 22, 1), None);
    assert_eq!(nav.jump(&d, keys, 22, 2), None);
    assert_eq!(nav.jump(&d, keys, 22, 1), None);
    nav.step(&d, keys, true);
    let keys = nav.labels().unwrap();
    assert_eq!(nav.jump(&d, keys, 22, 2), None);
    assert_eq!(nav.jump(&d, keys, 22, 1), None);
    assert_eq!(nav.jump(&d, keys, 22, 2), Some(last));
    assert_eq!(d.active(output), Some(origin));
    nav.step(&d, keys, true);
    nav.step(&d, keys, true);
    assert_eq!(nav.labels().unwrap().selected(), 12);
    nav.browse(&d, -576.);
    nav.step(&d, keys, false);
    assert_eq!(nav.labels().unwrap().selected(), 1);

    // Consuming a distant tail changes neither current neighborhood, but
    // continuing to use the old label table could silently change a key.
    let shown = nav.labels().unwrap();
    d.rename(last, Some("extra")).unwrap();
    assert_eq!(nav.jump(&d, shown, 22, 2), None);
    assert!(!nav.active());
}

#[test]
fn escape_and_retired_overview_cards_never_activate_replacements() {
    let (mut d, output, [_, origin, next, tail]) = strip();
    let mut nav = Navigation::default();
    assert!(nav.overview(&d, output, true));
    nav.browse(&d, 48.);
    nav.cancel();
    assert_eq!(nav.confirm(&d, Some(next)), None);
    assert_eq!(d.active(output), Some(origin));

    // Change the *browsed* neighborhood without changing the origin's.
    assert!(nav.overview(&d, output, true));
    nav.browse(&d, 96.);
    d.rename(tail, Some("new")).unwrap();
    assert_eq!(nav.confirm(&d, Some(tail)), None);
    assert!(!nav.active());
    assert!(nav.overview(&d, output, true));
    nav.browse(&d, 96.);
    d.rename(tail, None).unwrap();
    let replacement = *d.list(output).unwrap().last().unwrap();
    d.rename(replacement, Some("replacement")).unwrap();
    assert_eq!(nav.confirm(&d, None), None);
    assert!(!nav.active());
    assert_eq!(d.active(output), Some(origin));
}

#[test]
fn extreme_displacement_saturates_and_invalid_input_cannot_publish() {
    let (d, output, [_, workspace, _, _]) = strip();
    let mut nav = Navigation::default();
    let seq = start(&mut nav, &d, output);
    nav.swipe(&d, seq, -f64::MAX, 0.);
    nav.swipe(&d, seq, -f64::MAX, 0.);
    assert_eq!(
        nav.preview(),
        Some(Preview::Pan {
            output,
            workspace,
            delta: i32::MAX
        })
    );
    nav.swipe(&d, seq, 0., f64::NAN);
    assert_eq!(nav.end(&d, seq, false), None);
    let seq = nav
        .begin(&d, output, 4, Kind::Pinch, Axis::Horizontal, true)
        .unwrap();
    nav.pinch(&d, seq, f64::NEG_INFINITY);
    assert_eq!(nav.end(&d, seq, false), None);
    assert!(!nav.active());
    assert!(nav.overview(&d, output, true));
    nav.browse(&d, f64::MAX);
    nav.browse(&d, f64::INFINITY);
    assert_eq!(nav.confirm(&d, None), None);
}
