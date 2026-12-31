use yambaru_core::control::{Grab, Transfer};
use yambaru_core::geometry::Size;
use yambaru_core::layout::MasterEdit::{CycleWidth, DecreaseCount, IncreaseCount};
use yambaru_core::layout::{Expansion, Limits, Mode};
use yambaru_core::scene::Client;

use super::{head, mapped, shared, strip};

#[test]
fn master_count_stops_at_a_real_stack_and_recovers_after_closes() {
    for mode in [Mode::Master, Mode::Deck] {
        let (mut scene, [a, b, c, d]) = strip();
        scene
            .layout_mut(a.placement.workspace)
            .unwrap()
            .set_mode(mode);
        scene.solve(head, mapped).unwrap();
        let from = scene.control().lifetime(a).unwrap();
        assert!(
            !scene.edit_master(from, DecreaseCount, head(from.target().output).area, |_| {
                true
            })
        );
        assert!(
            scene.edit_master(from, IncreaseCount, head(from.target().output).area, |_| {
                true
            })
        );
        assert!(
            scene.edit_master(from, IncreaseCount, head(from.target().output).area, |_| {
                true
            })
        );
        assert!(
            !scene.edit_master(from, IncreaseCount, head(from.target().output).area, |_| {
                true
            })
        );
        scene.solve(head, mapped).unwrap();
        assert_eq!(scene.control().view(c).unwrap().slot.origin.x, 0);
        assert_eq!(scene.control().view(d).unwrap().slot.origin.x, 400);

        scene.desktop_mut().close(d.placement.window).unwrap();
        scene.desktop_mut().close(c.placement.window).unwrap();
        scene.solve(head, mapped).unwrap();
        assert_eq!(scene.control().view(b).unwrap().slot.size.width(), 800);
        assert!(!scene.edit_master(from, CycleWidth, head(from.target().output).area, |_| true));
        assert!(
            !scene.edit_master(from, IncreaseCount, head(from.target().output).area, |_| {
                true
            })
        );
        assert!(
            scene.edit_master(from, DecreaseCount, head(from.target().output).area, |_| {
                true
            })
        );
        scene.solve(head, mapped).unwrap();
        assert_eq!(scene.control().view(b).unwrap().slot.origin.x, 400);
        assert!(
            !scene.edit_master(from, DecreaseCount, head(from.target().output).area, |_| {
                true
            })
        );
    }
}

#[test]
fn master_boundary_skips_hidden_tiles_but_never_steps_over_a_pending_buffer() {
    let (mut scene, [a, hidden, b, pending, c, d]) = strip();
    let workspace = a.placement.workspace;
    scene.desktop_mut().hide(hidden.placement).unwrap();
    scene.layout_mut(workspace).unwrap().set_mode(Mode::Deck);
    scene.focus(b.placement).unwrap();
    let live = |id| id != pending.placement.window;
    let clients = |id| {
        if live(id) {
            mapped(id)
        } else {
            Client::default()
        }
    };
    scene.solve(head, clients).unwrap();
    let from = scene.control().lifetime(b).unwrap();
    assert!(scene.edit_master(from, IncreaseCount, head(from.target().output).area, live));
    assert!(!scene.edit_master(from, IncreaseCount, head(from.target().output).area, live));
    scene.solve(head, clients).unwrap();
    assert_eq!(scene.control().view(b).unwrap().slot.origin.y, 200);
    assert_eq!(scene.control().view(c).unwrap().tab, Some((1, 2)));
    assert_eq!(scene.control().lifetime(b), Some(from));
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().view(c).unwrap().tab, Some((2, 3)));

    // Visiting a different master must not overwrite the promoted tab.
    scene.focus(a.placement).unwrap();
    let first = scene.control().lifetime(a).unwrap();
    assert!(scene.edit_master(
        first,
        DecreaseCount,
        head(first.target().output).area,
        |_| true
    ));
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().view(b).unwrap().tab, Some((1, 4)));
    assert_eq!(scene.control().view(c), None);

    // Demoting the keyboard owner takes priority over another saved tab.
    scene.focus(d.placement).unwrap();
    assert!(scene.edit_master(
        first,
        IncreaseCount,
        head(first.target().output).area,
        |_| true
    ));
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().view(d).unwrap().tab, Some((3, 3)));
    assert!(
        scene.edit_master(from, DecreaseCount, head(from.target().output).area, |_| {
            true
        })
    );
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().view(b).unwrap().tab, Some((1, 4)));
    assert_eq!(scene.control().view(d), None);
    assert_eq!(scene.desktop().focused(workspace), Some(b.placement.window));
}

#[test]
fn provisional_rows_cannot_stand_in_for_either_side_of_a_master_edit() {
    let (mut scene, [a, b, c, d]) = strip();
    let workspace = a.placement.workspace;
    scene.layout_mut(workspace).unwrap().set_mode(Mode::Master);
    scene.solve(head, mapped).unwrap();
    let from = scene.control().lifetime(b).unwrap();
    let only_stack = |id| id != a.placement.window;
    assert!(!scene.edit_master(
        from,
        CycleWidth,
        head(from.target().output).area,
        only_stack
    ));
    assert!(!scene.edit_master(
        from,
        IncreaseCount,
        head(from.target().output).area,
        only_stack
    ));
    assert!(
        !scene.edit_master(from, IncreaseCount, head(from.target().output).area, |id| {
            id != c.placement.window && id != d.placement.window
        })
    );
    scene.layout_mut(workspace).unwrap().masters = 3.try_into().unwrap();
    assert!(!scene.edit_master(
        from,
        DecreaseCount,
        head(from.target().output).area,
        |id| id != c.placement.window
    ));
    assert!(
        !scene.edit_master(from, CycleWidth, head(from.target().output).area, |id| id
            != d.placement.window)
    );
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().view(c).unwrap().slot.origin.x, 0);
    assert_eq!(scene.control().view(d).unwrap().slot.origin.x, 400);
}

#[test]
fn a_new_master_row_must_still_show_the_focused_buffer() {
    for (mode, minimum, width, height) in [
        (Mode::Deck, 600, 1200, 600),
        (Mode::Deck, 700, 400, 100),
        (Mode::Master, 600, 1200, 600),
    ] {
        let (mut scene, [a, b, c]) = strip();
        let layout = scene.layout_mut(a.placement.workspace).unwrap();
        layout.set_mode(mode);
        scene.focus(b.placement).unwrap();
        let clients = |id| {
            let mut client = mapped(id);
            if id == b.placement.window {
                client.limits = Limits::new(
                    Size::new(1, minimum).unwrap(),
                    Size::new(2400, 2400).unwrap(),
                )
                .unwrap();
                client.geometry.as_mut().unwrap().size = Size::new(width, height).unwrap();
            } else if mode == Mode::Master && id == c.placement.window {
                // Leave B a tall row until it crosses the boundary.
                client.limits =
                    Limits::new(Size::new(1, 1).unwrap(), Size::new(2400, 40).unwrap()).unwrap();
            }
            client
        };
        scene.solve(head, clients).unwrap();
        let from = scene.control().lifetime(b).unwrap();
        let before = scene.control().view(b).unwrap();
        assert!(!scene.edit_master(from, IncreaseCount, head(b.output).area, |_| true));
        scene.solve(head, clients).unwrap();
        assert_eq!(scene.control().view(b), Some(before));
        assert_eq!(scene.control().lifetime(b), Some(from));
        assert_eq!(scene.control().view(a).unwrap().slot.size.height(), 400);
    }
}

#[test]
fn a_remaining_stack_of_only_letterbox_bars_cannot_authorize_promotion() {
    let (mut scene, [a, b, c]) = strip();
    let workspace = a.placement.workspace;
    scene.layout_mut(workspace).unwrap().set_mode(Mode::Deck);
    scene.focus(b.placement).unwrap();
    let clients = |id| {
        let mut client = mapped(id);
        if id == c.placement.window {
            client.limits =
                Limits::new(Size::new(1, 1000).unwrap(), Size::new(2000, 1000).unwrap()).unwrap();
            client.geometry.as_mut().unwrap().size = Size::new(2000, 1000).unwrap();
        }
        client
    };
    scene.solve(head, clients).unwrap();
    let from = scene.control().lifetime(a).unwrap();
    let before = scene.control().view(b);
    assert!(before.is_some());
    assert!(!scene.edit_master(from, IncreaseCount, head(a.output).area, |_| true));
    scene.solve(head, clients).unwrap();
    assert_eq!(scene.control().view(b), before);
    assert_eq!(scene.control().lifetime(c), None);
    // A new buffer really fills the requested cell. The rejected command
    // must not have changed the partition behind the user's back.
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().view(b).unwrap().tab, Some((1, 2)));
    assert!(scene.edit_master(from, IncreaseCount, head(a.output).area, |_| true));
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().view(c).unwrap().slot.origin.x, 400);
}

#[test]
fn width_cycling_cannot_replace_the_owner_with_letterbox_bars() {
    let (mut scene, [a, b]) = strip();
    scene
        .layout_mut(a.placement.workspace)
        .unwrap()
        .set_mode(Mode::Deck);
    scene.focus(b.placement).unwrap();
    let clients = |id| {
        let mut client = mapped(id);
        if id == b.placement.window {
            client.limits =
                Limits::new(Size::new(1, 880).unwrap(), Size::new(2000, 1000).unwrap()).unwrap();
            client.geometry.as_mut().unwrap().size = Size::new(400, 100).unwrap();
        }
        client
    };
    scene.solve(head, clients).unwrap();
    let from = scene.control().lifetime(b).unwrap();
    assert!(!scene.edit_master(from, CycleWidth, head(b.output).area, |_| true));
    scene.solve(head, clients).unwrap();
    assert_eq!(scene.control().lifetime(b), Some(from));
    assert_eq!(scene.control().view(a).unwrap().slot.size.width(), 400);
    scene.solve(head, mapped).unwrap();
    assert!(scene.edit_master(from, CycleWidth, head(b.output).area, |_| true));
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().view(a).unwrap().slot.size.width(), 533);
}

#[test]
fn master_width_belongs_to_the_live_controlling_copy_only() {
    let (mut scene, first, home, copy) = shared();
    let p = copy.placement;
    let from = scene.control().lifetime(copy).unwrap();
    let other = scene.control().view(home).unwrap();
    scene
        .layout_mut(p.workspace)
        .unwrap()
        .set_mode(Mode::Master);
    scene.solve(head, mapped).unwrap();
    assert!(!scene.edit_master(from, CycleWidth, head(from.target().output).area, |_| true));
    assert_eq!(scene.control_mut().keyboard(copy), Transfer::Applied);
    let grab = scene.control_mut().begin_grab(copy, Grab::Pointer).unwrap();
    assert!(!scene.edit_master(from, CycleWidth, head(from.target().output).area, |_| true));
    scene.control_mut().end_grab(grab);
    assert!(
        !scene.edit_master(from, CycleWidth, head(from.target().output).area, |id| id
            != p.window)
    );
    assert!(scene.edit_master(from, CycleWidth, head(from.target().output).area, |_| true));
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().view(first).unwrap().slot.size.width(), 533);
    assert_eq!(scene.control().view(home), Some(other));
    scene.desktop_mut().unshare(p.window, "docs").unwrap();
    scene.desktop_mut().share(p.window, "docs").unwrap();
    assert!(!scene.edit_master(from, CycleWidth, head(from.target().output).area, |_| true));
}

#[test]
fn master_edits_cannot_reach_under_overlays_or_another_mode() {
    let (mut scene, [a, _, _]) = strip();
    let p = a.placement;
    let from = scene.control().lifetime(a).unwrap();
    let area = head(a.output).area;
    assert!(!scene.edit_master(from, CycleWidth, head(from.target().output).area, |_| true));
    let layout = scene.layout_mut(p.workspace).unwrap();
    layout.set_mode(Mode::Deck);
    layout.expand(Some((p.window, Expansion::Fullscreen)));
    assert!(!scene.edit_master(from, CycleWidth, head(from.target().output).area, |_| true));
    let layout = scene.layout_mut(p.workspace).unwrap();
    layout.expand(None);
    assert!(layout.toggle_floating(p.window, area, area.size));
    assert!(!scene.edit_master(from, CycleWidth, head(from.target().output).area, |_| true));
    let layout = scene.layout_mut(p.workspace).unwrap();
    assert!(layout.toggle_always_on_top(p.window, area, area.size));
    assert!(!scene.edit_master(from, CycleWidth, head(from.target().output).area, |_| true));
    let layout = scene.layout_mut(p.workspace).unwrap();
    assert!(layout.toggle_always_on_top(p.window, area, area.size));
    assert!(layout.toggle_floating(p.window, area, area.size));
    assert!(scene.stash(from, area, area.size));
    scene.toggle_scratchpad(p.workspace, false).unwrap();
    scene.solve(head, mapped).unwrap();
    let pad = scene.control().lifetime(a).unwrap();
    assert!(!scene.edit_master(pad, CycleWidth, head(pad.target().output).area, |_| true));
    assert!(scene.stash(pad, area, area.size));
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().view(a).unwrap().slot.size.width(), 400);
}
