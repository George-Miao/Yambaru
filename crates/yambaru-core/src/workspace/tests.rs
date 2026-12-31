use super::{Desktop, Error, SavedOutput, Subscription};
use crate::geometry::{Point, Rect, Size};
use crate::{OutputId, Placement, WindowId, WorkspaceId};

fn panel(d: &mut Desktop, alias: &str) -> (OutputId, WorkspaceId) {
    let output = d
        .connect(SavedOutput::new("same-edid", Some(alias)))
        .unwrap();
    (output, d.active(output).unwrap())
}

fn tail(d: &Desktop, output: OutputId) -> WorkspaceId {
    *d.list(output).unwrap().last().unwrap()
}

fn at(window: WindowId, workspace: WorkspaceId) -> Placement {
    Placement { window, workspace }
}

#[test]
fn overlapping_reasons_preserve_order_focus_and_local_suppression() {
    let mut d = Desktop::new(7);
    let (_, a) = panel(&mut d, "a");
    let (_, b) = panel(&mut d, "b");
    d.rename(a, Some("home")).unwrap();
    let first = d.open(a).unwrap();
    let local = d.open(b).unwrap();
    let last = d.open(a).unwrap();
    for tag in ["docs", "work"] {
        d.share(last, tag).unwrap();
        d.share(first, tag).unwrap();
        d.subscribe(b, tag, Subscription::Saved).unwrap();
    }
    let p = at(first, b);
    d.focus(at(last, b)).unwrap();
    d.focus(p).unwrap();
    d.move_home(first, b).unwrap();
    d.unsubscribe(b, "docs").unwrap();
    d.unshare(first, "work").unwrap();
    assert_eq!(d.members(b).collect::<Vec<_>>(), [local, first, last]);
    assert_eq!(d.focused(b), Some(first));
    d.hide(p).unwrap();
    d.move_home(first, a).unwrap();
    assert!(!d.is_member(p));
    d.share(first, "work").unwrap();
    assert_eq!(d.members(b).collect::<Vec<_>>(), [local, last, first]);
    assert_eq!(d.eligible(b).collect::<Vec<_>>(), [local, last]);
    assert!(d.is_visible(at(first, a)));
    assert_eq!(d.focus(p), Err(Error::Suppressed(p)));
    assert_eq!(d.focused(b), Some(last));
    d.set_minimized(first, true).unwrap();
    d.set_hidden(first, true).unwrap();
    d.unhide(p).unwrap();
    d.set_minimized(first, false).unwrap();
    assert!(!d.visible().any(|v| v.window == first));
    d.set_hidden(first, false).unwrap();
    assert!(d.is_visible(p));
    d.close(last).unwrap();
    assert_eq!(d.focused(b), Some(local));
    assert!(!d.is_member(at(last, a)));
    assert!(!d.is_member(at(last, b)));
}

#[test]
fn candidate_suppression_survives_membership_loss_but_not_slot_reuse() {
    let mut d = Desktop::new(12);
    let (output, home) = panel(&mut d, "panel");
    let window = d.open(home).unwrap();
    let workspace = tail(&d, output);
    let p = at(window, workspace);
    d.subscribe(workspace, "mail", Subscription::Temporary)
        .unwrap();
    d.share(window, "mail").unwrap();
    d.hide(p).unwrap();
    d.unshare(window, "mail").unwrap();
    assert!(!d.is_member(p));
    assert!(!d.allows(p));
    d.unhide(p).unwrap();
    assert!(d.allows(p));
    d.set_hidden(window, true).unwrap();
    assert!(!d.allows(p));
    d.set_hidden(window, false).unwrap();
    d.set_minimized(window, true).unwrap();
    assert!(!d.allows(p));
    d.set_minimized(window, false).unwrap();
    d.set_sleeping(true);
    assert!(d.sleeping());
    assert!(d.allows(p));
    d.close(window).unwrap();
    let replacement = d.open(workspace).unwrap();
    assert_eq!(replacement.slot(), window.slot());
    assert_eq!(tail(&d, output).slot(), home.slot());
    assert!(!d.allows(p));
    assert!(!d.allows(at(replacement, home)));
    assert!(d.allows(at(replacement, workspace)));
}

#[test]
fn temporary_matches_never_pin_a_tail_or_a_former_destination() {
    let mut d = Desktop::new(8);
    let (o, a) = panel(&mut d, "a");
    let w = d.open(a).unwrap();
    let b = tail(&d, o);
    d.subscribe(b, "docs", Subscription::Temporary).unwrap();
    d.share(w, "docs").unwrap();
    assert!(d.is_member(at(w, b)));
    assert_eq!(d.list(o).unwrap(), [a, b]);
    d.subscribe(b, "docs", Subscription::Saved).unwrap();
    let c = tail(&d, o);
    d.rename(c, Some("three")).unwrap();
    let empty = tail(&d, o);
    d.activate(o, b).unwrap();
    d.activate(o, c).unwrap();
    d.move_before(c, a).unwrap();
    assert_eq!(d.list(o).unwrap(), [c, a, b, empty]);
    assert_eq!(d.active(o), Some(c));
    assert_eq!(d.previous(o), Some(b));
    d.subscribe(b, "docs", Subscription::Temporary).unwrap();
    assert_eq!(d.previous(o), Some(a));
    assert!(!d.is_member(at(w, b)));
    d.rename(c, None).unwrap();
    assert_eq!(d.active(o), Some(a));
    d.unshare(w, "docs").unwrap();
    d.close(w).unwrap();
    assert_eq!(d.list(o).unwrap(), [empty]);
    assert_eq!(d.active(o), Some(empty));
    assert_eq!(d.previous(o), None);
}

fn request(x: i32) -> Rect {
    Rect {
        origin: Point { x, y: 10 },
        size: Size::new(300, 200).unwrap(),
    }
}

#[test]
fn summoning_preserves_shared_join_order_local_hides_and_the_empty_tail() {
    let mut d = Desktop::new(17);
    let (head, home) = panel(&mut d, "panel");
    let (dock, other) = panel(&mut d, "dock");
    let a = d.open(home).unwrap();
    let b = d.open(home).unwrap();
    d.share(a, "mail").unwrap();
    d.subscribe(other, "mail", Subscription::Temporary).unwrap();
    let copy = at(a, other);
    let joined = d.joined(copy);
    d.hide(copy).unwrap();
    d.stash(b, request(42));
    d.stash(a, request(15));
    assert_eq!(d.visible().next(), None);
    assert_eq!(d.summon(other, false, None), Some(at(b, other)));
    assert_eq!(d.visible().collect::<Vec<_>>(), [at(b, other)]);
    assert_eq!(d.summon(other, true, None), None);
    assert_eq!(d.summoned(), Some(at(b, other)));
    d.unhide(copy).unwrap();
    assert_eq!(d.summon(other, true, None), Some(copy));
    assert_eq!(d.members(other).collect::<Vec<_>>(), [a]);
    assert_eq!(d.joined(copy), joined);
    assert_eq!(d.home(a), Some(home));
    assert_eq!(d.list(dock).unwrap(), [other]);
    d.set_minimized(a, true).unwrap();
    assert!(!d.is_minimized(a));
    assert_eq!(d.summoned(), None);
    assert_eq!(d.summon(home, false, None), Some(at(a, home)));
    let next = tail(&d, head);
    d.activate(head, next).unwrap();
    assert_eq!(d.summoned(), None);
    assert_eq!(d.summon(next, false, None), Some(at(a, next)));
    assert_eq!(d.list(head).unwrap(), [home, next]);
    d.release_scratchpad();
    assert_eq!(d.joined(copy), joined);
    assert_eq!(d.visible().collect::<Vec<_>>(), [copy]);
    assert!(d.tags(a).eq(["mail"]));
    assert!(!d.is_member(at(a, next)));
    assert_eq!(d.summon(other, true, None), Some(at(b, other)));
    d.disconnect(dock).unwrap();
    assert_eq!(d.summoned(), None);
    assert_eq!(d.summon(next, false, None), Some(at(b, next)));
    d.close(b).unwrap();
    let replacement = d.open(home).unwrap();
    assert!(!d.has_scratchpads());
    assert!(!d.is_scratchpad(replacement));
    assert_eq!(d.summon(next, false, None), None);
}

#[test]
fn sticky_membership_does_not_consume_the_tail_or_overwrite_other_reasons() {
    let mut d = Desktop::new(29);
    let (output, home) = panel(&mut d, "left");
    let id = d.open(home).unwrap();
    let other = tail(&d, output);
    d.subscribe(other, "mail", Subscription::Temporary).unwrap();
    d.share(id, "mail").unwrap();
    let copy = at(id, other);
    let joined = d.joined(copy);
    d.focus(copy).unwrap();
    d.hide(copy).unwrap();
    d.set_sticky(at(id, home), Some(request(15))).unwrap();
    assert_eq!(d.members(other).collect::<Vec<_>>(), [id]);
    assert_eq!(d.list(output).unwrap(), [home, other]);
    assert!(d.is_sticky(copy));
    assert_eq!(d.sticky_seed(copy), None);
    assert!(!d.allows(copy));
    d.unhide(copy).unwrap();
    d.unshare(id, "mail").unwrap();
    assert_eq!(d.joined(copy), joined);
    assert_eq!(d.focused(other), Some(id));

    let peer = d.open(other).unwrap();
    let next = tail(&d, output);
    assert_eq!(d.list(output).unwrap(), [home, other, next]);
    assert_eq!(d.sticky_seed(at(id, next)), Some(request(15)));
    d.share(id, "mail").unwrap();
    d.set_sticky(at(id, next), None).unwrap();
    assert_eq!(d.home(id), Some(home));
    assert_eq!(d.joined(copy), joined);
    assert_eq!(d.members(other).collect::<Vec<_>>(), [id, peer]);
    assert_eq!(d.members(next).next(), None);
    d.set_sticky(copy, Some(request(21))).unwrap();
    d.close(peer).unwrap();
    assert_eq!(d.list(output).unwrap(), [home, next]);
    d.move_home(id, next).unwrap();
    let end = tail(&d, output);
    assert_eq!(d.list(output).unwrap(), [next, end]);
    assert_eq!(d.members(next).collect::<Vec<_>>(), [id]);
    d.close(id).unwrap();
    assert_eq!(d.list(output).unwrap(), [end]);
    assert!(d.members(end).next().is_none());
    let replacement = d.open(end).unwrap();
    assert_eq!(replacement.slot(), id.slot());
    assert!(!d.is_sticky(at(replacement, end)));
    assert!(d.members(tail(&d, output)).next().is_none());
}

#[test]
fn scratch_workspace_uses_host_stickies_without_retaining_temporary_copies_or_pads() {
    let mut d = Desktop::new(31);
    let (left, a) = panel(&mut d, "left");
    let (right, b) = panel(&mut d, "right");
    let first = d.open(a).unwrap();
    let second = d.open(b).unwrap();
    let pad = d.open(b).unwrap();
    d.set_sticky(at(first, a), Some(request(5))).unwrap();
    d.set_sticky(at(second, b), Some(request(40))).unwrap();
    d.stash(pad, request(20));
    let end = tail(&d, right);
    let unused = d.toggle_scratch_workspace(right).unwrap();
    assert_eq!(d.sticky_seed(at(second, unused)), Some(request(40)));
    assert_eq!(d.summon(unused, false, None), Some(at(pad, unused)));
    d.subscribe(unused, "shared", Subscription::Temporary)
        .unwrap();
    d.share(first, "shared").unwrap();
    d.activate(right, b).unwrap();
    assert_eq!(d.summoned(), None);
    assert!(d.is_scratchpad(pad));
    assert_eq!(d.list(right).unwrap(), [b, end]);
    d.unshare(first, "shared").unwrap();

    let scratch = d.toggle_scratch_workspace(right).unwrap();
    let resident = d.open(scratch).unwrap();
    d.focus(at(resident, scratch)).unwrap();
    assert_eq!(d.list(right).unwrap(), [b, scratch, end]);
    d.disconnect(right).unwrap();
    assert_eq!(d.active(left), Some(a));
    assert!(d.members(scratch).eq([resident, first]));
    let (right, active) = panel(&mut d, "right");
    assert_eq!(active, scratch);
    assert!(d.members(scratch).eq([resident, second]));
    assert_eq!(d.focused(scratch), Some(resident));
    d.close(resident).unwrap();
    assert_eq!(d.active(right), Some(b));
    assert!(!d.is_member(at(second, scratch)));
    assert!(d.members(tail(&d, right)).eq([second]));
}

#[test]
fn sticky_copies_follow_the_current_host_and_resume_only_on_the_matching_display() {
    let mut d = Desktop::new(30);
    let (left, a) = panel(&mut d, "left");
    let (right, b) = panel(&mut d, "right");
    let first = d.open(a).unwrap();
    let second = d.open(b).unwrap();
    let named = tail(&d, right);
    d.rename(named, Some("work")).unwrap();
    d.set_sticky(at(first, a), Some(request(5))).unwrap();
    d.set_sticky(at(second, b), Some(request(40))).unwrap();
    let copy = at(second, named);
    let initial = d.joined(copy).unwrap();
    d.move_workspace(named, right, 0).unwrap();
    assert_eq!(d.joined(copy), Some(initial));
    d.move_workspace(named, left, 0).unwrap();
    assert_eq!(d.members(named).collect::<Vec<_>>(), [first]);
    d.move_workspace(named, right, 0).unwrap();
    assert!(d.joined(copy).unwrap() > initial);
    d.disconnect(right).unwrap();
    assert_eq!(d.members(named).collect::<Vec<_>>(), [first]);
    assert_eq!(d.home(second), Some(b));
    assert!(!d.is_sticky(at(second, b)));
    assert_eq!(d.members(b).collect::<Vec<_>>(), [second, first]);
    let (replug, _) = panel(&mut d, "right");
    assert_ne!(right, replug);
    assert_eq!(d.members(named).collect::<Vec<_>>(), [second]);
    assert_eq!(d.sticky_seed(copy), Some(request(40)));
    assert_eq!(d.members(tail(&d, left)).collect::<Vec<_>>(), [first]);
    d.disconnect(replug).unwrap();
    d.disconnect(left).unwrap();
    assert_eq!(d.members(named).next(), None);
    assert_eq!(d.set_sticky(at(first, a), None), Err(Error::WrongOutput(a)));
    let (borrowed, _) = panel(&mut d, "loan");
    assert_eq!(d.output(named), Some(borrowed));
    assert_eq!(d.members(named).next(), None);
    d.close(second).unwrap();
    let (fresh, _) = panel(&mut d, "right");
    assert_eq!(d.output(named), Some(fresh));
    assert_eq!(d.members(named).next(), None);
    assert_eq!(d.members(tail(&d, fresh)).next(), None);
    let (returned, _) = panel(&mut d, "left");
    assert_eq!(d.members(tail(&d, returned)).collect::<Vec<_>>(), [first]);
}

#[test]
fn replug_reclaims_only_unmoved_destinations_in_order() {
    let mut d = Desktop::new(9);
    let (left, a) = panel(&mut d, "left");
    let (right, b) = panel(&mut d, "right");
    d.open(a).unwrap();
    let w = d.open(b).unwrap();
    let c = tail(&d, right);
    d.rename(c, Some("three")).unwrap();
    let x = tail(&d, right);
    d.subscribe(x, "inbox", Subscription::Saved).unwrap();
    d.move_before(x, b).unwrap();
    d.activate(right, x).unwrap();
    let empty = tail(&d, left);
    d.disconnect(right).unwrap();
    assert_eq!(d.list(left).unwrap(), [a, x, b, c, empty]);
    assert_eq!(d.active(left), Some(a));
    assert_eq!(d.output(b), Some(left));
    d.move_workspace(c, left, 0).unwrap();
    let (new, active) = panel(&mut d, "right");
    assert_eq!(active, x);
    assert_eq!(d.list(new).unwrap(), [x, b, tail(&d, new)]);
    assert_eq!(d.previous(new), Some(b));
    assert_eq!(d.list(left).unwrap(), [c, a, empty]);
    assert_eq!(d.home(w), Some(b));
    assert_eq!(d.affinity(c), d.saved(left));
    assert_eq!(new.slot(), right.slot());
    assert_ne!(new.generation(), right.generation());
    assert_eq!(d.disconnect(right), Err(Error::Output(right)));
    assert_eq!(d.output(b), Some(new));
    d.move_workspace(b, left, 1).unwrap();
    assert_eq!(d.output(b), Some(left));
    assert_eq!(d.previous(new), None);
    assert_eq!(d.list(left).unwrap(), [c, b, a, empty]);
}

#[test]
fn first_head_back_recovers_its_previous_workspace_before_guests() {
    let mut d = Desktop::new(21);
    let (left, a) = panel(&mut d, "left");
    let (right, b) = panel(&mut d, "right");
    d.open(a).unwrap();
    let next_a = tail(&d, left);
    d.open(next_a).unwrap();
    d.open(b).unwrap();
    let next_b = tail(&d, right);
    d.open(next_b).unwrap();
    d.activate(left, next_a).unwrap();
    d.activate(right, next_b).unwrap();
    d.disconnect(left).unwrap();
    d.disconnect(right).unwrap();

    let (left, active) = panel(&mut d, "left");
    assert_eq!(active, next_a);
    assert_eq!(d.output(b), Some(left));
    assert_eq!(d.previous(left), Some(a));
    let (right, active) = panel(&mut d, "right");
    assert_eq!(active, next_b);
    assert_eq!(d.previous(right), Some(b));
    assert_eq!(d.previous(left), Some(a));
}

#[test]
fn last_head_loss_keeps_the_session_editable_until_resume() {
    let mut d = Desktop::new(10);
    let (left, a) = panel(&mut d, "left");
    let (right, b) = panel(&mut d, "right");
    let first = d.open(a).unwrap();
    d.open(b).unwrap();
    let empty = tail(&d, right);
    d.set_sleeping(true);
    assert_eq!(d.visible().next(), None);
    assert!(!d.is_visible(at(first, a)));
    d.disconnect(left).unwrap();
    d.disconnect(right).unwrap();
    assert_eq!(d.output(a), None);
    assert_eq!(d.outputs().next(), None);
    assert_eq!(d.home(first), Some(a));
    let second = d.open(empty).unwrap();
    let (new_left, active) = panel(&mut d, "left");
    assert_eq!(active, a);
    assert_eq!(d.visible().next(), None);
    d.set_sleeping(false);
    assert_eq!(d.visible().collect::<Vec<_>>(), [at(first, a)]);
    let (new_right, active) = panel(&mut d, "right");
    assert_eq!(active, b);
    assert_eq!(d.output(a), Some(new_left));
    assert_eq!(d.list(new_right).unwrap(), [b, empty, tail(&d, new_right)]);
    assert_eq!(d.home(second), Some(empty));
}

#[test]
fn invalid_requests_cannot_consume_destinations_or_retarget_reused_slots() {
    let mut d = Desktop::new(11);
    let (o, a) = panel(&mut d, "a");
    assert_eq!(
        d.connect(d.saved(o).unwrap().clone()),
        Err(Error::DuplicateOutput)
    );
    let old = d.open(a).unwrap();
    d.close(old).unwrap();
    let b = tail(&d, o);
    let w = d.open(b).unwrap();
    let empty = tail(&d, o);
    assert_eq!(w.slot(), old.slot());
    assert_ne!(w.generation(), old.generation());
    assert_eq!(empty.slot(), a.slot());
    assert_ne!(empty.generation(), a.generation());
    assert_eq!(d.open(a), Err(Error::Workspace(a)));
    assert_eq!(d.move_home(old, empty), Err(Error::Window(old)));
    let foreign = WindowId::new(12, w.slot(), w.generation());
    assert_eq!(d.close(foreign), Err(Error::Window(foreign)));
    assert_eq!(d.rename(empty, Some(" ")), Err(Error::EmptyLabel));
    assert_eq!(d.move_workspace(b, o, 1), Err(Error::Index(1)));
    assert_eq!(d.move_workspace(empty, o, 0), Err(Error::Tail));
    assert_eq!(d.list(o).unwrap(), [b, empty]);
    assert_eq!(d.visible().collect::<Vec<_>>(), [at(w, b)]);
}
