use yambaru_core::control::{Grab, Transfer};
use yambaru_core::layout::{Direction, Mode, SplitEdit};
use yambaru_core::scene::{Client, Neighbor};

use super::{Size, head, mapped, neighbor, shared, strip};

#[test]
fn split_edits_require_the_live_owner_and_change_only_the_controlling_copy() {
    let (mut scene, first, home, copy) = shared();
    let p = copy.placement;
    scene.layout_mut(p.workspace).unwrap().set_mode(Mode::Split);
    scene.solve(head, mapped).unwrap();
    let from = scene.control().lifetime(copy).unwrap();
    let other = scene.control().view(home).unwrap();
    assert!(!scene.edit_split(from, SplitEdit::Rotate, |_| true));
    assert_eq!(scene.control_mut().keyboard(copy), Transfer::Applied);
    scene.focus(p).unwrap();
    let grab = scene.control_mut().begin_grab(copy, Grab::Pointer).unwrap();
    assert!(!scene.edit_split(from, SplitEdit::Rotate, |_| true));
    scene.control_mut().end_grab(grab);
    assert!(!scene.edit_split(from, SplitEdit::CycleRatio, |id| id != p.window));
    assert!(scene.edit_split(from, SplitEdit::Rotate, |_| true));
    assert!(scene.edit_split(from, SplitEdit::CycleRatio, |_| true));
    scene.solve(head, mapped).unwrap();
    let view = scene.control().view(copy).unwrap();
    assert_eq!(view.slot.origin.y, 133);
    assert_eq!(view.slot.size.height(), 267);
    assert_eq!(view.slot.size.width(), 800);
    assert_eq!(
        neighbor(&scene, copy, Direction::Up),
        Some(Neighbor::Visible(first))
    );
    assert_eq!(scene.control().view(home), Some(other));
    assert_eq!(
        scene.desktop().home(p.window),
        Some(home.placement.workspace)
    );
    assert_eq!(scene.desktop().focused(p.workspace), Some(p.window));
    scene.desktop_mut().unshare(p.window, "docs").unwrap();
    scene.desktop_mut().share(p.window, "docs").unwrap();
    assert!(!scene.edit_split(from, SplitEdit::Rotate, |_| true));
}

#[test]
fn a_mapped_sibling_with_no_cell_does_not_take_the_visible_split_shortcut() {
    let (mut scene, [a, b, c]) = strip();
    scene
        .layout_mut(b.placement.workspace)
        .unwrap()
        .set_mode(Mode::Split);
    scene.focus(b.placement).unwrap();
    scene.solve(head, mapped).unwrap();
    let from = scene.control().lifetime(b).unwrap();
    assert!(scene.edit_split(from, SplitEdit::Rotate, |_| true));
    let narrow = |output| {
        let mut spec = head(output);
        spec.area.size = Size::new(2, 8).unwrap();
        spec
    };
    scene.solve(narrow, mapped).unwrap();
    assert_eq!(scene.control().view(b).unwrap().slot.origin.x, 1);
    assert!(scene.control().view(c).is_none());
    assert!(scene.edit_split(from, SplitEdit::Rotate, |_| true));
    scene.solve(narrow, mapped).unwrap();
    assert_eq!(
        scene.control().view(a).unwrap().slot.size,
        Size::new(2, 4).unwrap()
    );
    assert_eq!(scene.control().view(b).unwrap().slot.origin.y, 4);
    assert_eq!(scene.control().view(c).unwrap().slot.origin.x, 1);
}
#[test]
fn a_provisional_sibling_does_not_take_a_shortcut_and_minimized_forks_recover() {
    let (mut scene, [a, b, c]) = strip();
    let p = b.placement;
    scene.layout_mut(p.workspace).unwrap().set_mode(Mode::Split);
    scene.focus(p).unwrap();
    let pending = |id| {
        if id == c.placement.window {
            Client::default()
        } else {
            mapped(id)
        }
    };
    scene.solve(head, pending).unwrap();
    let from = scene.control().lifetime(b).unwrap();
    assert!(scene.edit_split(from, SplitEdit::Rotate, |id| pending(id).geometry.is_some()));
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().view(a).unwrap().slot.size.height(), 200);
    assert_eq!(scene.control().view(b).unwrap().slot.origin.y, 200);
    assert_eq!(scene.control().view(c).unwrap().slot.origin.y, 300);
    let before = scene.control().view(c).unwrap();
    let last = scene.control().lifetime(c).unwrap();
    assert!(scene.minimize(last));
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().view(b).unwrap().slot.size.height(), 200);
    assert!(!scene.edit_split(last, SplitEdit::Rotate, |_| true));
    assert_eq!(scene.restore_minimized(p.workspace), Some(c.placement));
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().view(c), Some(before));
    scene.layout_mut(p.workspace).unwrap().set_mode(Mode::Grid);
    assert!(!scene.edit_split(from, SplitEdit::Rotate, |_| true));
}
