use super::{
    Change, Click, ColorKey, Content, Control, Feedback, Grab, Role, Target, Transfer, View,
};
use crate::geometry::{Point, Rect, Scale, Size};
use crate::{Desktop, Placement, SavedOutput, Subscription, WindowId};

fn rect(x: i32, width: u32, height: u32) -> Rect {
    Rect {
        origin: Point { x, y: 0 },
        size: Size::new(width, height).unwrap(),
    }
}

fn preview(d: &mut Desktop, window: WindowId, name: &str) -> View {
    let output = d.connect(SavedOutput::new(name, None)).unwrap();
    let workspace = d.active(output).unwrap();
    d.subscribe(workspace, "docs", Subscription::Saved).unwrap();
    let slot = rect(0, 640, 480);
    View {
        target: Target {
            placement: Placement { window, workspace },
            output,
        },
        content: Content::Mapped,
        tab: None,
        slot,
        clip: slot,
        scale: Scale::new(180).unwrap(),
        color: ColorKey(2),
    }
}

fn pair() -> (Desktop, View, View) {
    let mut d = Desktop::new(5);
    let output = d.connect(SavedOutput::new("a", None)).unwrap();
    let workspace = d.active(output).unwrap();
    let window = d.open(workspace).unwrap();
    d.share(window, "docs").unwrap();
    let a = View {
        target: Target {
            placement: Placement { window, workspace },
            output,
        },
        content: Content::Mapped,
        tab: None,
        slot: rect(-50, 900, 500),
        clip: rect(0, 850, 500),
        scale: Scale::new(120).unwrap(),
        color: ColorKey(1),
    };
    let b = preview(&mut d, window, "b");
    (d, a, b)
}

fn assert_owner(control: &Control, view: View) {
    let window = view.target.placement.window;
    assert_eq!(control.owner(window), Some(view.target));
    assert_eq!(control.role(view.target), Some(Role::Owner));
    assert_eq!(
        control.feedback(window),
        Some(Feedback {
            target: view.target,
            size: view.slot.size,
            scale: view.scale,
            color: view.color,
        })
    );
}

#[test]
fn provisional_layout_configures_without_mapping_or_taking_input() {
    let (d, a, b) = pair();
    let window = a.target.placement.window;
    let initial = View {
        content: Content::Provisional,
        ..a
    };
    let preview = View {
        content: Content::Provisional,
        ..b
    };
    let mut control = Control::default();
    assert!(control.reconcile(&d, [preview, initial]).is_empty());
    let request = control.feedback(window).unwrap();
    assert_eq!(request.target, a.target);
    assert_eq!(request.size, a.slot.size);
    assert_eq!(control.owner(window), None);
    assert_eq!(control.outputs(window).next(), None);
    for target in [a.target, b.target] {
        assert_eq!(control.role(target), None);
        assert_eq!(control.view(target), None);
        assert_eq!(control.press(target, 1), Click::Reject);
        assert_eq!(control.keyboard(target), Transfer::Rejected);
        assert_eq!(control.begin_grab(target, Grab::Pointer), None);
    }
    assert_eq!(
        control.reconcile(&d, [a, preview]),
        [Change::Enter(window, a.target.output)]
    );
    assert_owner(&control, a);
    assert_eq!(control.feedback(window), Some(request));
    assert_eq!(control.press(b.target, 1), Click::Reject);
    let id = control.begin_grab(a.target, Grab::Modal).unwrap();
    assert_eq!(
        control.reconcile(&d, [initial, preview]),
        [
            Change::Cancelled(id),
            Change::Leave(window, a.target.output)
        ]
    );
    assert_eq!(control.owner(window), None);
    assert_eq!(control.outputs(window).next(), None);
    assert_eq!(control.feedback(window), Some(request));
    assert_eq!(
        control.reconcile(&d, [initial, b]),
        [Change::Enter(window, b.target.output)]
    );
    assert_owner(&control, b);
    assert_eq!(
        control.reconcile(&d, [a, b]),
        [Change::Enter(window, a.target.output)]
    );
    assert_owner(&control, b);
    assert_eq!(
        control.reconcile(&d, [a, preview]),
        [Change::Leave(window, b.target.output)]
    );
    assert_owner(&control, a);
    control.reconcile(&d, [initial]);
    control.reconcile(&d, []);
    assert_eq!(control.feedback(window), None);
}

#[test]
fn round_trip_moves_feedback_not_membership_or_home() {
    let (d, a, b) = pair();
    let window = a.target.placement.window;
    let mut control = Control::default();
    assert_eq!(
        control.reconcile(&d, [a, b, b]),
        [
            Change::Enter(window, a.target.output),
            Change::Enter(window, b.target.output),
        ]
    );
    assert_owner(&control, a);
    for (from, to) in [(a, b), (b, a)] {
        assert_eq!(control.role(to.target), Some(Role::Preview));
        assert_eq!(control.press(to.target, 1), Click::Consume);
        assert_eq!(control.press(to.target, 1), Click::Consume);
        assert_eq!(control.press(from.target, 1), Click::Consume);
        assert_eq!(control.press(to.target, 2), Click::Forward);
        assert_eq!(control.release(2), Click::Forward);
        assert_eq!(control.release(1), Click::Consume);
        assert_eq!(control.release(1), Click::Forward);
        assert!(control.reconcile(&d, [b, a]).is_empty());
        assert_owner(&control, to);
        assert_eq!(control.role(from.target), Some(Role::Preview));
        assert_eq!(
            control.outputs(window).collect::<Vec<_>>(),
            [a.target.output, b.target.output]
        );
        assert_eq!(d.home(window), Some(a.target.placement.workspace));
    }
}

#[test]
fn membership_requires_a_visible_current_output_and_nonempty_clip() {
    let (mut d, a, b) = pair();
    let window = a.target.placement.window;
    let mut control = Control::default();
    control.reconcile(&d, [a, b]);
    let mut clipped = a;
    clipped.clip = rect(850, 1, 500);
    assert_eq!(
        control.reconcile(&d, [clipped, b]),
        [Change::Leave(window, a.target.output)]
    );
    assert_owner(&control, b);
    assert_eq!(control.press(a.target, 1), Click::Reject);
    let mut wrong = a;
    wrong.target.output = b.target.output;
    clipped.clip = rect(0, 1, 1);
    clipped.scale = Scale::new(1).unwrap();
    assert!(control.reconcile(&d, [b, wrong, clipped]).is_empty());
    assert_owner(&control, b);
    d.unshare(window, "docs").unwrap();
    let changes = control.reconcile(&d, [a, b]);
    assert!(changes.contains(&Change::Leave(window, b.target.output)));
    assert_eq!(control.keyboard(b.target), Transfer::Rejected);
    assert_owner(&control, a);
    d.share(window, "docs").unwrap();
    control.reconcile(&d, [a, b]);
    d.hide(b.target.placement).unwrap();
    assert_eq!(
        control.reconcile(&d, [a, b]),
        [Change::Leave(window, b.target.output)]
    );
    d.set_sleeping(true);
    control.reconcile(&d, [a, b]);
    assert_eq!(control.owner(window), None);
    assert_eq!(control.feedback(window), None);
    assert_eq!(control.outputs(window).next(), None);
}

#[test]
fn visible_owner_then_home_then_recency_then_stable_workspace() {
    let (mut d, a, b) = pair();
    let window = a.target.placement.window;
    let c = preview(&mut d, window, "c");
    let e = preview(&mut d, window, "e");
    let mut control = Control::default();
    control.reconcile(&d, [e, c, b]);
    assert_owner(&control, b);
    control.reconcile(&d, [a, b, c, e]);
    assert_owner(&control, b);
    assert_eq!(control.keyboard(c.target), Transfer::Applied);
    assert_eq!(control.keyboard(e.target), Transfer::Applied);
    control.reconcile(&d, [b, c]);
    assert_owner(&control, c);
    control.reconcile(&d, [a, b, e]);
    assert_owner(&control, a);
    // Losing membership, unlike losing visibility, retires the old usage.
    d.unshare(window, "docs").unwrap();
    control.reconcile(&d, [a, b, c, e]);
    d.share(window, "docs").unwrap();
    control.reconcile(&d, [e, c, b]);
    assert_owner(&control, b);
}

#[test]
fn switching_placements_on_one_output_does_not_leave_it() {
    let (mut d, a, b) = pair();
    let mut control = Control::default();
    control.reconcile(&d, [a, b]);
    d.disconnect(b.target.output).unwrap();
    control.reconcile(&d, [a]);
    let mut hosted = b;
    hosted.target.output = a.target.output;
    d.activate(a.target.output, b.target.placement.workspace)
        .unwrap();
    assert!(control.reconcile(&d, [a, hosted]).is_empty());
    assert_owner(&control, hosted);
    assert_eq!(control.role(a.target), None);
    assert_eq!(control.role(b.target), None);
}

#[test]
fn each_grab_defers_both_routes_and_ignores_old_completions() {
    let (d, a, b) = pair();
    let mut control = Control::default();
    control.reconcile(&d, [a, b]);
    for kind in [Grab::Pointer, Grab::Drag, Grab::Modal] {
        assert_eq!(control.begin_grab(b.target, kind), None);
        let first = control.begin_grab(a.target, kind).unwrap();
        assert_eq!(control.keyboard(b.target), Transfer::Deferred);
        assert_owner(&control, a);
        assert_eq!(control.end_grab(first), Some(Transfer::Applied));
        assert_owner(&control, b);
        assert_eq!(control.keyboard(a.target), Transfer::Applied);
        let second = control.begin_grab(a.target, kind).unwrap();
        assert_eq!(control.press(b.target, 1), Click::Consume);
        assert_eq!(control.release(1), Click::Consume);
        assert_eq!(control.end_grab(first), None);
        assert_owner(&control, a);
        assert_eq!(control.end_grab(second), Some(Transfer::Applied));
        assert_owner(&control, b);
        assert_eq!(control.keyboard(a.target), Transfer::Applied);
    }
}

#[test]
fn a_rejoined_placement_inherits_neither_pending_approval_nor_capture() {
    let (mut d, a, b) = pair();
    let window = b.target.placement.window;
    let mut control = Control::default();
    control.reconcile(&d, [a, b]);
    let old = control.lifetime(b.target).unwrap();
    let first = control.begin_grab(a.target, Grab::Drag).unwrap();
    assert_eq!(control.press(b.target, 1), Click::Consume);
    d.unshare(window, "docs").unwrap();
    d.share(window, "docs").unwrap();
    assert!(control.reconcile(&d, [a, b]).is_empty());
    let rejoined = control.lifetime(b.target).unwrap();
    assert_ne!(rejoined, old);
    assert!(!old.same_membership(rejoined));
    assert_eq!(control.pending(), None);
    assert_eq!(control.end_grab(first), None);
    assert_owner(&control, a);
    assert_eq!(control.release(1), Click::Consume);
    assert_eq!(control.press(b.target, 1), Click::Consume);
    let second = control.begin_grab(b.target, Grab::Modal).unwrap();
    d.unshare(window, "docs").unwrap();
    d.share(window, "docs").unwrap();
    assert_eq!(control.reconcile(&d, [a, b]), [Change::Cancelled(second)]);
    assert_eq!(control.end_grab(second), None);
    assert_owner(&control, a);
    assert_eq!(control.release(1), Click::Consume);
    assert_eq!(control.release(1), Click::Forward);
}

#[test]
fn a_background_press_cannot_leak_or_transfer_when_a_preview_appears() {
    let (d, a, b) = pair();
    let mut control = Control::default();
    control.consume(1);
    control.reconcile(&d, [a, b]);
    assert_eq!(control.press(b.target, 1), Click::Consume);
    assert_owner(&control, a);
    assert_eq!(control.press(a.target, 2), Click::Forward);
    assert_eq!(control.release(2), Click::Forward);
    assert_eq!(control.release(1), Click::Consume);
    assert_eq!(control.press(a.target, 1), Click::Forward);
    assert_eq!(control.release(1), Click::Forward);
}

#[test]
fn targetless_button_suppression_ends_on_full_seat_cancellation() {
    let (d, a, b) = pair();
    let mut control = Control::default();
    control.reconcile(&d, [a, b]);
    assert_eq!(control.press(b.target, 1), Click::Consume);
    control.reconcile(&d, []);
    assert!(control.consumed(1));
    assert!(!control.consumed(2));
    control.clear_consumed();
    control.reconcile(&d, [a]);
    assert_eq!(control.press(a.target, 1), Click::Forward);
    assert_eq!(control.release(1), Click::Forward);
}

#[test]
fn deferred_requests_do_not_revive_when_the_destination_returns() {
    let (mut d, a, b) = pair();
    let mut control = Control::default();
    control.reconcile(&d, [a, b]);
    let grab = control.begin_grab(a.target, Grab::Modal).unwrap();
    assert_eq!(control.keyboard(b.target), Transfer::Deferred);
    assert_eq!(control.pending(), Some(b.target));
    d.hide(b.target.placement).unwrap();
    control.reconcile(&d, [a, b]);
    assert_eq!(control.pending(), None);
    d.unhide(b.target.placement).unwrap();
    control.reconcile(&d, [a, b]);
    assert_eq!(control.end_grab(grab), None);
    assert_owner(&control, a);
}

#[test]
fn unplug_cancels_before_fallback_and_keeps_the_release_across_zero_outputs() {
    let (mut d, a, b) = pair();
    let window = a.target.placement.window;
    let c = preview(&mut d, window, "c");
    let mut control = Control::default();
    control.reconcile(&d, [a, b, c]);
    assert_eq!(control.press(b.target, 1), Click::Consume);
    let id = control.begin_grab(b.target, Grab::Drag).unwrap();
    assert_eq!(control.keyboard(c.target), Transfer::Deferred);
    d.disconnect(b.target.output).unwrap();
    assert_eq!(
        control.reconcile(&d, [a, b, c]),
        [
            Change::Cancelled(id),
            Change::Leave(window, b.target.output)
        ]
    );
    assert_eq!(control.end_grab(id), None);
    assert_owner(&control, a);
    d.disconnect(c.target.output).unwrap();
    d.disconnect(a.target.output).unwrap();
    control.reconcile(&d, [a, b, c]);
    assert_eq!(control.feedback(window), None);
    assert_eq!(control.outputs(window).next(), None);
    let mut restored = a;
    restored.target.output = d.connect(SavedOutput::new("a", None)).unwrap();
    assert_eq!(restored.target.output.slot(), a.target.output.slot());
    assert_eq!(
        control.reconcile(&d, [restored, a]),
        [Change::Enter(window, restored.target.output)]
    );
    assert_owner(&control, restored);
    assert_eq!(control.keyboard(a.target), Transfer::Rejected);
    assert_eq!(control.press(restored.target, 1), Click::Consume);
    assert_eq!(control.release(1), Click::Consume);
    assert_eq!(control.press(restored.target, 1), Click::Forward);
}

#[test]
fn close_retires_the_window_not_the_consumed_button() {
    let (mut d, a, b) = pair();
    let window = a.target.placement.window;
    let mut control = Control::default();
    control.reconcile(&d, [a, b]);
    assert_eq!(control.press(b.target, 1), Click::Consume);
    let grab = control.begin_grab(b.target, Grab::Pointer).unwrap();
    d.close(window).unwrap();
    let mut replacement = b;
    replacement.target.placement.window = d.open(b.target.placement.workspace).unwrap();
    assert_eq!(replacement.target.placement.window.slot(), window.slot());
    let changes = control.reconcile(&d, [replacement, a, b]);
    assert_eq!(changes.first(), Some(&Change::Cancelled(grab)));
    assert!(changes.contains(&Change::Leave(window, a.target.output)));
    assert!(changes.contains(&Change::Leave(window, b.target.output)));
    assert!(!control.windows.contains_key(&window));
    assert_owner(&control, replacement);
    assert_eq!(control.keyboard(b.target), Transfer::Rejected);
    assert_eq!(control.press(replacement.target, 1), Click::Consume);
    assert_eq!(control.release(1), Click::Consume);
    assert_eq!(control.release(1), Click::Forward);
}
