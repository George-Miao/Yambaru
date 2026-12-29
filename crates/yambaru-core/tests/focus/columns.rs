use std::num::NonZeroU32;

use yambaru_core::control::{Grab, Transfer};
use yambaru_core::layout::{ColumnEdit, Direction, Expansion, Mode, Target, Width};
use yambaru_core::scene::{Client, Neighbor};

use super::{head, mapped, neighbor, shared, strip};

#[test]
fn stack_follows_the_last_mapped_row_past_proposals_floats_and_suppression() {
    let (mut scene, [first, second, hidden, pending, float, last]) = strip();
    let area = head(last.output).area;
    let workspace = last.placement.workspace;
    scene
        .desktop_mut()
        .set_minimized(hidden.placement.window, true)
        .unwrap();
    let layout = scene.layout_mut(workspace).unwrap();
    assert!(layout.place(
        second.placement.window,
        Target {
            window: first.placement.window,
            direction: Direction::Down,
        }
    ));
    assert!(layout.toggle_floating(float.placement.window, area, area.size));
    let client = |id| {
        if id == pending.placement.window {
            Client::default()
        } else {
            mapped(id)
        }
    };
    scene.focus(last.placement).unwrap();
    scene.solve(head, client).unwrap();
    assert!(scene.control().view(first).is_none());
    let from = scene.control().lifetime(last).unwrap();
    assert!(scene.edit_column(from, ColumnEdit::StackLeft, |id| {
        client(id).geometry.is_some()
    }));
    scene.solve(head, client).unwrap();
    for (target, y, height) in [(first, 0, 134), (second, 134, 133), (last, 267, 133)] {
        let slot = scene.control().view(target).unwrap().slot;
        assert_eq!(slot.origin.x, 0);
        assert_eq!((slot.origin.y, slot.size.height()), (y, height));
    }
    assert_eq!(
        scene.desktop().focused(workspace),
        Some(last.placement.window)
    );
    assert!(scene.desktop().is_minimized(hidden.placement.window));
    assert!(
        scene
            .layout(workspace)
            .unwrap()
            .placement(float.placement.window)
            .unwrap()
            .float_bounds()
            .is_some()
    );
    assert!(!scene.edit_column(from, ColumnEdit::StackLeft, |_| true));
    assert!(scene.edit_column(from, ColumnEdit::Unstack, |_| true));
    scene.solve(head, client).unwrap();
    assert_eq!(scene.control().view(last).unwrap().slot.origin.x, 400);
    assert_eq!(scene.control().view(second).unwrap().slot.origin.y, 200);
}

#[test]
fn unstack_restores_the_controlling_copy_at_its_previous_width() {
    let (mut scene, first, home, copy) = shared();
    let window = copy.placement.window;
    let workspace = copy.placement.workspace;
    let source = scene.control().lifetime(copy).unwrap();
    let original = scene.control().view(home).unwrap().slot;
    assert!(!scene.edit_column(source, ColumnEdit::StackLeft, |_| true));
    assert_eq!(scene.control_mut().keyboard(copy), Transfer::Applied);
    scene.focus(copy.placement).unwrap();
    let layout = scene.layout_mut(workspace).unwrap();
    assert!(layout.set_width(window, Width::Logical(NonZeroU32::new(270).unwrap())));
    let grab = scene.control_mut().begin_grab(copy, Grab::Pointer).unwrap();
    assert!(!scene.edit_column(source, ColumnEdit::StackLeft, |_| true));
    scene.control_mut().end_grab(grab);
    assert!(!scene.edit_column(source, ColumnEdit::StackLeft, |id| id != window));
    assert!(!scene.edit_column(source, ColumnEdit::Unstack, |_| true));
    assert!(scene.edit_column(source, ColumnEdit::StackLeft, |_| true));
    scene.solve(head, mapped).unwrap();
    let grouped = scene.control().view(copy).unwrap().slot;
    assert_eq!((grouped.size.width(), grouped.size.height()), (400, 200));
    assert_eq!(scene.control().view(home).unwrap().slot, original);
    assert_eq!(scene.desktop().home(window), Some(home.placement.workspace));
    assert!(scene.desktop().tags(window).eq(["docs"]));
    for mode in [Mode::Master, Mode::Grid, Mode::Split, Mode::Monocle] {
        scene.layout_mut(workspace).unwrap().set_mode(mode);
        assert!(!scene.edit_column(source, ColumnEdit::Unstack, |_| true));
    }
    scene.layout_mut(workspace).unwrap().set_mode(Mode::Scroll);
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().view(copy).unwrap().slot, grouped);
    scene.desktop_mut().hide(first.placement).unwrap();
    assert!(!scene.edit_column(source, ColumnEdit::Unstack, |_| true));
    scene.desktop_mut().unhide(first.placement).unwrap();
    assert!(scene.edit_column(source, ColumnEdit::Unstack, |_| true));
    scene.solve(head, mapped).unwrap();
    let restored = scene.control().view(copy).unwrap().slot;
    assert_eq!(
        (
            restored.origin.x,
            restored.size.width(),
            restored.size.height()
        ),
        (400, 270, 400)
    );
    scene.desktop_mut().unshare(window, "docs").unwrap();
    scene.desktop_mut().share(window, "docs").unwrap();
    assert!(!scene.edit_column(source, ColumnEdit::StackLeft, |_| true));
}

#[test]
fn suppressed_tabs_do_not_accept_preview_or_keyboard_input_and_restore_locally() {
    let (mut scene, [a, b, c]) = strip();
    let workspace = a.placement.workspace;
    let id = b.placement.window;
    scene.focus(b.placement).unwrap();
    let owner = scene.control().lifetime(b).unwrap();
    assert!(scene.edit_column(owner, ColumnEdit::StackLeft, |_| true));
    scene.solve(head, mapped).unwrap();
    assert!(scene.edit_column(owner, ColumnEdit::ToggleTabs, |_| true));
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().view(a), None);
    assert_eq!(scene.control_mut().keyboard(a), Transfer::Rejected);
    let preview = scene
        .preview(b.output, workspace, head(b.output), None, mapped)
        .unwrap()
        .unwrap();
    assert!(preview.iter().map(|v| v.target).eq([b, c]));
    assert_eq!(preview[0].tab, Some((2, 2)));
    assert!(scene.minimize(owner));
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().view(a).unwrap().tab, None);
    assert_eq!(scene.control().view(b), None);
    assert_eq!(neighbor(&scene, a, Direction::Down), None);
    assert_eq!(scene.restore_minimized(workspace), Some(b.placement));
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().view(b).unwrap().tab, Some((2, 2)));
    assert!(!scene.desktop().is_minimized(id));

    let Some(Neighbor::Reveal(request)) = neighbor(&scene, b, Direction::Up) else {
        panic!("the inactive tab requires a new solve")
    };
    assert!(scene.reveal(&request));
    scene.desktop_mut().close(a.placement.window).unwrap();
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.revealed(request), None);
    assert_eq!(scene.control().view(b).unwrap().tab, None);
    assert_eq!(scene.control().view(c).unwrap().slot.origin.x, 400);
}

#[test]
fn a_group_edit_never_rearranges_the_layer_below_a_float_or_expansion() {
    let (mut scene, [_, last]) = strip();
    let from = scene.control().lifetime(last).unwrap();
    let area = head(last.output).area;
    let p = last.placement;
    let before = scene.control().view(last).unwrap().slot;
    for state in [Expansion::Maximized, Expansion::Fullscreen] {
        assert!(
            scene
                .layout_mut(p.workspace)
                .unwrap()
                .expand(Some((p.window, state)))
        );
        assert!(!scene.edit_column(from, ColumnEdit::StackLeft, |_| true));
    }
    scene.layout_mut(p.workspace).unwrap().expand(None);
    assert!(
        scene
            .layout_mut(p.workspace)
            .unwrap()
            .toggle_always_on_top(p.window, area, area.size)
    );
    assert!(!scene.edit_column(from, ColumnEdit::StackLeft, |_| true));
    assert!(
        scene
            .layout_mut(p.workspace)
            .unwrap()
            .toggle_always_on_top(p.window, area, area.size)
    );
    assert!(scene.stash(from, area, area.size));
    scene.toggle_scratchpad(p.workspace, false).unwrap();
    scene.solve(head, mapped).unwrap();
    let from = scene.control().lifetime(last).unwrap();
    assert!(!scene.edit_column(from, ColumnEdit::StackLeft, |_| true));
    assert!(scene.stash(from, area, area.size));
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().view(last).unwrap().slot, before);
}
