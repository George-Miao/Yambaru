use std::time::Duration;

use yambaru_core::control::{Click, Grab, Lifetime, Role, Target, Transfer, View};
use yambaru_core::layout::{Center, Direction, Limits, Mode, Target as Edge};
use yambaru_core::presented::{Fit, Hit, Surface};
use yambaru_core::scene::{Client, Scene};
use yambaru_core::{Placement, Subscription, WindowId, WorkspaceId};

use super::{connect, mapped, output, rect, slots, width};

fn owner(scene: &Scene, window: WindowId) -> Lifetime {
    let control = scene.control();
    control.lifetime(control.owner(window).unwrap()).unwrap()
}

fn commit(window: WindowId) -> Surface {
    let mut surface = Surface::new(window, Duration::from_millis(100));
    let serial = surface.configure_with(Duration::ZERO, || 1).unwrap();
    surface.ack(window, serial).unwrap();
    surface.commit(window, 1, rect(0, 400, 400)).unwrap();
    surface
}

fn at(window: WindowId, workspace: WorkspaceId) -> Placement {
    Placement { window, workspace }
}

#[test]
fn replacement_keeps_the_slot_but_requires_its_own_presented_frame() {
    let mut scene = Scene::new(1);
    let (output_id, home) = connect(&mut scene, "panel");
    let terminal = scene.desktop_mut().open(home).unwrap();
    let other = scene.desktop_mut().open(home).unwrap();
    scene
        .layout_mut(home)
        .unwrap()
        .set_width(terminal, width(247));
    scene.focus(at(terminal, home)).unwrap();
    let mut source = commit(terminal);
    scene.solve(output, mapped).unwrap();
    let from = owner(&scene, terminal);
    let frame = source.plan(scene.control(), from.target()).unwrap();
    assert!(source.submit(scene.control(), &frame));
    assert!(source.present(frame));
    let original = slots(&scene, output_id);
    assert!(scene.can_replace_terminal(from));

    let child = scene.desktop_mut().open(home).unwrap();
    let mut surface = commit(child);
    assert!(scene.replace_terminal(from, child));
    assert_eq!(scene.desktop().terminal_for(child), Some(terminal));
    assert_eq!(scene.desktop().focused(home), Some(child));
    assert!(scene.desktop().is_member(from.target().placement));
    assert!(!scene.desktop().is_visible(from.target().placement));
    assert_eq!(scene.control().owner(child), None);
    scene.solve(output, mapped).unwrap();
    assert_eq!(scene.control().owner(terminal), None);
    assert_eq!(
        slots(&scene, output_id),
        [(child, original[0].1), (other, original[1].1)]
    );
    let target = owner(&scene, child).target();
    let frame = surface.plan(scene.control(), target).unwrap();
    assert!(surface.submit(scene.control(), &frame));
    assert_eq!(surface.hit(scene.control(), target, 100., 100.), None);
    assert!(surface.discard(frame));
    assert_eq!(
        surface.displayed_role(scene.desktop(), scene.control(), target),
        None
    );
    let frame = surface.plan(scene.control(), target).unwrap();
    assert!(surface.submit(scene.control(), &frame));
    assert!(surface.present(frame));
    assert!(matches!(
        surface.hit(scene.control(), target, 100., 100.),
        Some(Hit::Owner { .. })
    ));

    scene.desktop_mut().disconnect(output_id).unwrap();
    scene.solve(output, mapped).unwrap();
    let (fresh, restored) = connect(&mut scene, "panel");
    assert_eq!(restored, home);
    scene.solve(output, mapped).unwrap();
    assert_eq!(owner(&scene, child).target().output, fresh);
    assert_eq!(scene.desktop().focused(home), Some(child));
    scene.desktop_mut().close(child).unwrap();
    scene.solve(output, mapped).unwrap();
    assert_eq!(scene.desktop().focused(home), Some(terminal));
    assert_eq!(slots(&scene, fresh), original);
    assert_eq!(
        source.displayed_role(
            scene.desktop(),
            scene.control(),
            owner(&scene, terminal).target()
        ),
        None
    );
    assert!(!scene.can_replace_terminal(from));
}

#[test]
fn replacement_rejects_stale_owners_and_already_materialized_children_without_edits() {
    let mut scene = Scene::new(2);
    let (panel, home) = connect(&mut scene, "panel");
    let (_, elsewhere) = connect(&mut scene, "dock");
    scene
        .desktop_mut()
        .rename(elsewhere, Some("other"))
        .unwrap();
    let terminal = scene.desktop_mut().open(home).unwrap();
    let existing = scene.desktop_mut().open(home).unwrap();
    scene
        .layout_mut(home)
        .unwrap()
        .set_width(existing, width(321));
    scene.solve(output, mapped).unwrap();
    let stale = owner(&scene, terminal);
    scene.desktop_mut().move_home(terminal, elsewhere).unwrap();
    scene.desktop_mut().move_home(terminal, home).unwrap();
    scene.focus(at(terminal, home)).unwrap();
    scene.solve(output, mapped).unwrap();
    let from = owner(&scene, terminal);
    assert_eq!(stale.target(), from.target());
    let original = slots(&scene, panel);

    let child = scene.desktop_mut().open(home).unwrap();
    assert!(!scene.replace_terminal(stale, child));
    assert!(!scene.replace_terminal(from, existing));
    assert!(!scene.replace_terminal(from, terminal));
    let grab = scene
        .control_mut()
        .begin_grab(from.target(), Grab::Pointer)
        .unwrap();
    assert!(!scene.replace_terminal(from, child));
    scene.control_mut().end_grab(grab);
    scene.desktop_mut().hide(at(terminal, home)).unwrap();
    assert!(!scene.replace_terminal(from, child));
    scene.desktop_mut().unhide(at(terminal, home)).unwrap();
    scene.desktop_mut().set_minimized(terminal, true).unwrap();
    assert!(!scene.replace_terminal(from, child));
    scene.desktop_mut().set_minimized(terminal, false).unwrap();
    scene.desktop_mut().set_hidden(child, true).unwrap();
    assert!(!scene.replace_terminal(from, child));
    scene.desktop_mut().close(child).unwrap();
    assert!(!scene.replace_terminal(from, child));
    let moved = scene.desktop_mut().open(elsewhere).unwrap();
    scene.desktop_mut().move_home(moved, home).unwrap();
    assert!(!scene.replace_terminal(from, moved));
    scene.desktop_mut().close(moved).unwrap();
    scene.solve(output, mapped).unwrap();
    assert_eq!(scene.desktop().focused(home), Some(terminal));
    assert_eq!(slots(&scene, panel), original);
    assert!(scene.can_replace_terminal(from));
}

#[test]
fn replacement_needs_an_ordinary_home_owner_not_a_preview_pad_or_sticky() {
    let mut scene = Scene::new(3);
    let (panel, home) = connect(&mut scene, "panel");
    let (dock, peer) = connect(&mut scene, "dock");
    let terminal = scene.desktop_mut().open(home).unwrap();
    scene.desktop_mut().share(terminal, "work").unwrap();
    scene
        .desktop_mut()
        .subscribe(peer, "work", Subscription::Saved)
        .unwrap();
    scene.solve(output, mapped).unwrap();
    let from = owner(&scene, terminal);
    let copy = Target {
        output: dock,
        placement: at(terminal, peer),
    };
    assert_eq!(scene.control().role(copy), Some(Role::Preview));
    assert_eq!(scene.control_mut().keyboard(copy), Transfer::Applied);
    assert!(!scene.can_replace_terminal(from));
    assert!(!scene.can_replace_terminal(owner(&scene, terminal)));
    assert_eq!(
        scene.control_mut().keyboard(from.target()),
        Transfer::Applied
    );
    let area = output(panel).area;
    assert!(scene.toggle_sticky(from, area, area.size));
    assert!(!scene.can_replace_terminal(from));
    assert!(scene.toggle_sticky(from, area, area.size));
    assert!(scene.stash(from, area, area.size));
    assert!(!scene.can_replace_terminal(from));
    scene.toggle_scratchpad(home, false).unwrap();
    scene.solve(output, mapped).unwrap();
    assert!(!scene.can_replace_terminal(owner(&scene, terminal)));
}

fn tagged_pair(scene: &mut Scene) -> (Target, Target, WindowId) {
    let (_, home) = connect(scene, "panel");
    let (dock, peer) = connect(scene, "dock");
    let terminal = scene.desktop_mut().open(home).unwrap();
    scene.desktop_mut().share(terminal, "editor").unwrap();
    scene
        .desktop_mut()
        .subscribe(peer, "editor", Subscription::Saved)
        .unwrap();
    scene
        .layout_mut(home)
        .unwrap()
        .set_width(terminal, width(247));
    scene.focus(at(terminal, home)).unwrap();
    scene.solve(output, mapped).unwrap();
    let from = owner(scene, terminal);
    let copy = Target {
        output: dock,
        placement: at(terminal, peer),
    };
    assert_eq!(scene.control().role(copy), Some(Role::Preview));

    let child = scene.desktop_mut().open(home).unwrap();
    assert!(scene.replace_terminal(from, child));
    scene.solve(output, mapped).unwrap();
    assert_eq!(scene.desktop().replacement_for(terminal), Some(child));
    assert_eq!(scene.control().owner(terminal), Some(copy));
    let viewer = owner(scene, child).target();
    assert_eq!(scene.control_mut().keyboard(viewer), Transfer::Applied);
    (from.target(), copy, child)
}

#[test]
fn tagged_terminal_recovers_home_feedback_when_the_focused_viewer_closes() {
    let mut scene = Scene::new(10);
    let (home, copy, child) = tagged_pair(&mut scene);
    let terminal = home.placement.window;
    scene.desktop_mut().close(child).unwrap();
    scene.solve(output, mapped).unwrap();
    assert_eq!(scene.desktop().replacement_for(terminal), None);
    assert_eq!(
        scene.desktop().focused(home.placement.workspace),
        Some(terminal)
    );
    assert_eq!(scene.control().owner(terminal), Some(home));
    assert_eq!(scene.control().role(copy), Some(Role::Preview));
    let feedback = scene.control().feedback(terminal).unwrap();
    assert_eq!(feedback.target, home);
    assert_eq!(feedback.size.width(), 247);
}

#[test]
fn tagged_terminal_waits_for_the_original_workspace_to_return() {
    let mut scene = Scene::new(11);
    let (home, copy, child) = tagged_pair(&mut scene);
    let terminal = home.placement.window;
    scene.desktop_mut().disconnect(home.output).unwrap();
    scene.desktop_mut().close(child).unwrap();
    scene.solve(output, mapped).unwrap();
    assert_eq!(scene.control().owner(terminal), Some(copy));
    let (fresh, workspace) = connect(&mut scene, "panel");
    assert_eq!(workspace, home.placement.workspace);
    scene.solve(output, mapped).unwrap();
    assert_eq!(
        scene.control().owner(terminal),
        Some(Target {
            output: fresh,
            ..home
        })
    );
    assert_eq!(scene.control().role(copy), Some(Role::Preview));
}

#[test]
fn claiming_the_automatically_promoted_copy_cancels_the_return() {
    for keyboard in [true, false] {
        let mut scene = Scene::new(12);
        let (home, copy, child) = tagged_pair(&mut scene);
        if keyboard {
            assert_eq!(scene.control_mut().keyboard(copy), Transfer::Applied);
        } else {
            assert_eq!(scene.control_mut().press(copy, 1), Click::Forward);
            assert_eq!(scene.control_mut().release(1), Click::Forward);
        }
        scene.desktop_mut().close(child).unwrap();
        scene.solve(output, mapped).unwrap();
        assert_eq!(scene.control().role(home), Some(Role::Preview));
        assert_eq!(scene.control().owner(home.placement.window), Some(copy));
    }
}

fn replace_at_edge(scene: &mut Scene) -> (View, WindowId) {
    let (_, home) = connect(scene, "panel");
    let terminal = scene.desktop_mut().open(home).unwrap();
    scene.desktop_mut().open(home).unwrap();
    scene.desktop_mut().open(home).unwrap();
    scene.focus(at(terminal, home)).unwrap();
    let layout = scene.layout_mut(home).unwrap();
    layout.center = Center::Never;
    layout.pan(380);
    scene.solve(output, mapped).unwrap();
    let from = owner(scene, terminal);
    let original = scene.control().view(from.target()).unwrap();
    assert_eq!(original.clip, rect(0, 20, 400));
    let child = scene.desktop_mut().open(home).unwrap();
    assert!(scene.replace_terminal(from, child));
    (original, child)
}

#[test]
fn replacement_reveals_an_edge_slot_only_when_the_clip_contains_just_bars() {
    for width in [380, 40] {
        let mut scene = Scene::new(13);
        let (original, child) = replace_at_edge(&mut scene);
        let geometry = rect(0, width, 400);
        let fits = Fit::new(geometry, original.slot, original.clip).is_some();
        assert_eq!(fits, width == 380);
        let clients = |window| {
            if window == child {
                Client {
                    geometry: Some(geometry),
                    ..Client::default()
                }
            } else {
                mapped(window)
            }
        };
        scene.solve(output, clients).unwrap();
        let target = owner(&scene, child).target();
        let view = scene.control().view(target).unwrap();
        assert_eq!(
            scene.desktop().terminal_for(child),
            Some(original.target.placement.window)
        );
        assert_eq!(scene.control().feedback(child).unwrap().target, target);
        assert_eq!(view.slot.size, original.slot.size);
        assert!(Fit::new(geometry, view.slot, view.clip).is_some());
        if fits {
            assert_eq!(view.slot, original.slot);
        } else {
            assert!(view.slot.origin.x > original.slot.origin.x);
            assert!(view.slot.origin.x <= 0);
        }
        scene.solve(output, clients).unwrap();
        assert_eq!(scene.control().view(target), Some(view));
    }
}

#[test]
fn replacement_that_cannot_paint_even_after_a_pan_leaves_the_terminal_in_place() {
    let mut scene = Scene::new(14);
    let (original, child) = replace_at_edge(&mut scene);
    let terminal = original.target.placement.window;
    let home = original.target.placement.workspace;
    // The child's minimum height puts the entire fitted image below the
    // viewport. No horizontal reveal can uncover it.
    let size = rect(0, 400, 1600).size;
    scene
        .solve(output, |window| {
            if window == child {
                Client {
                    geometry: Some(rect(0, 400, 100)),
                    limits: Limits::new(size, size).unwrap(),
                }
            } else {
                mapped(window)
            }
        })
        .unwrap();
    assert_eq!(scene.desktop().replacement_for(terminal), None);
    assert_eq!(scene.desktop().terminal_for(child), None);
    assert_eq!(scene.desktop().home(child), Some(home));
    assert_eq!(scene.desktop().focused(home), Some(terminal));
    assert_eq!(scene.control().owner(terminal), Some(original.target));
    assert_eq!(scene.control().view(original.target), Some(original));
    assert_eq!(scene.control().owner(child), None);
}

#[test]
fn rejected_deck_replacement_keeps_the_selected_terminal_until_an_explicit_switch() {
    let mut scene = Scene::new(15);
    let (panel, home) = connect(&mut scene, "panel");
    let master = scene.desktop_mut().open(home).unwrap();
    let other = scene.desktop_mut().open(home).unwrap();
    let terminal = scene.desktop_mut().open(home).unwrap();
    scene.layout_mut(home).unwrap().set_mode(Mode::Deck);
    scene.focus(at(terminal, home)).unwrap();
    scene.solve(output, mapped).unwrap();
    let from = owner(&scene, terminal);
    let original = slots(&scene, panel);
    assert_eq!(
        scene.control().view(from.target()).unwrap().tab,
        Some((2, 2))
    );

    let child = scene.desktop_mut().open(home).unwrap();
    assert!(scene.replace_terminal(from, child));
    let clients = |window| {
        if window == child {
            // Only the top letterbox bar intersects the stack.
            Client {
                geometry: Some(rect(0, 400, 100)),
                limits: Limits::new(rect(0, 1, 1600).size, rect(0, 800, 1600).size).unwrap(),
            }
        } else {
            mapped(window)
        }
    };
    for _ in 0..2 {
        scene.solve(output, clients).unwrap();
        assert_eq!(scene.desktop().terminal_for(child), None);
        assert_eq!(scene.desktop().focused(home), Some(terminal));
        assert_eq!(slots(&scene, panel), original);
        assert_eq!(owner(&scene, terminal), from);
        assert_eq!(scene.control().owner(other), None);
    }

    scene.focus(at(other, home)).unwrap();
    for _ in 0..2 {
        scene.solve(output, clients).unwrap();
        assert_eq!(
            slots(&scene, panel),
            [(master, original[0].1), (other, original[1].1)]
        );
        assert_eq!(scene.control().owner(terminal), None);
        assert_eq!(owner(&scene, other).target().placement, at(other, home));
    }
}

#[test]
fn replacement_leaves_shared_views_and_newer_focus_alone() {
    let mut scene = Scene::new(4);
    let (panel, home) = connect(&mut scene, "panel");
    let (dock, peer) = connect(&mut scene, "dock");
    let terminal = scene.desktop_mut().open(home).unwrap();
    let other = scene.desktop_mut().open(home).unwrap();
    scene.desktop_mut().share(terminal, "editor").unwrap();
    for tag in ["editor", "review"] {
        scene
            .desktop_mut()
            .subscribe(peer, tag, Subscription::Saved)
            .unwrap();
    }
    scene
        .layout_mut(home)
        .unwrap()
        .set_width(terminal, width(247));
    scene.focus(at(terminal, home)).unwrap();
    scene.solve(output, mapped).unwrap();
    let from = owner(&scene, terminal);
    let child = scene.desktop_mut().open(home).unwrap();
    scene.desktop_mut().share(child, "review").unwrap();
    assert!(scene.replace_terminal(from, child));
    scene.solve(output, mapped).unwrap();
    assert_eq!(slots(&scene, panel)[0], (child, rect(0, 247, 400)));
    assert_eq!(
        slots(&scene, dock),
        [(terminal, rect(0, 400, 400)), (child, rect(400, 400, 400))]
    );
    assert!(scene.desktop().tags(terminal).eq(["editor"]));
    assert!(scene.desktop().tags(child).eq(["review"]));
    let nested = scene.desktop_mut().open(home).unwrap();
    let child_owner = owner(&scene, child);
    assert!(!scene.replace_terminal(child_owner, nested));
    scene.desktop_mut().close(nested).unwrap();
    scene.focus(at(other, home)).unwrap();
    scene.desktop_mut().close(child).unwrap();
    scene.solve(output, mapped).unwrap();
    assert_eq!(scene.desktop().focused(home), Some(other));
    assert_eq!(owner(&scene, terminal).target().output, dock);
    assert_eq!(slots(&scene, panel)[0], (terminal, rect(0, 247, 400)));
    assert_eq!(slots(&scene, dock), [(terminal, rect(0, 400, 400))]);
}

#[test]
fn moving_a_column_releases_the_terminal_without_moving_its_dormant_row() {
    let mut scene = Scene::new(5);
    let (panel, home) = connect(&mut scene, "panel");
    let terminal = scene.desktop_mut().open(home).unwrap();
    let row = scene.desktop_mut().open(home).unwrap();
    let next = *scene.desktop().list(panel).unwrap().last().unwrap();
    let layout = scene.layout_mut(home).unwrap();
    assert!(layout.place(
        row,
        Edge {
            window: terminal,
            direction: Direction::Down
        }
    ));
    layout.set_width(terminal, width(247));
    scene.focus(at(terminal, home)).unwrap();
    scene.solve(output, mapped).unwrap();
    let from = owner(&scene, terminal);
    let child = scene.desktop_mut().open(home).unwrap();
    assert!(scene.replace_terminal(from, child));
    scene.solve(output, mapped).unwrap();
    let origin = owner(&scene, child);
    assert_eq!(
        scene.move_column(origin, next, |_| true),
        Some(at(child, next))
    );
    scene.solve(output, mapped).unwrap();
    assert_eq!(scene.desktop().terminal_for(child), None);
    assert_eq!(scene.desktop().focused(home), Some(terminal));
    assert_eq!(slots(&scene, panel), [(terminal, rect(0, 247, 400))]);
    assert_eq!(
        scene.layout(next).unwrap().column_members(child),
        Some([child, row].as_slice())
    );
}

fn pair(scene: &mut Scene, home: WorkspaceId) -> (WindowId, WindowId) {
    let terminal = scene.desktop_mut().open(home).unwrap();
    scene
        .layout_mut(home)
        .unwrap()
        .set_width(terminal, width(247));
    scene.focus(at(terminal, home)).unwrap();
    scene.solve(output, mapped).unwrap();
    let from = owner(scene, terminal);
    let child = scene.desktop_mut().open(home).unwrap();
    assert!(scene.replace_terminal(from, child));
    scene.solve(output, mapped).unwrap();
    (terminal, child)
}

#[test]
fn moving_either_home_ends_the_loan_even_when_a_tag_keeps_both_members() {
    for move_child in [true, false] {
        let mut scene = Scene::new(6);
        let (panel, home) = connect(&mut scene, "panel");
        let (dock, peer) = connect(&mut scene, "dock");
        let (terminal, child) = pair(&mut scene, home);
        let (moving, staying) = if move_child {
            (child, terminal)
        } else {
            (terminal, child)
        };
        let desktop = scene.desktop_mut();
        desktop
            .subscribe(home, "work", Subscription::Saved)
            .unwrap();
        desktop.share(moving, "work").unwrap();
        desktop.move_home(moving, home).unwrap();
        assert_eq!(desktop.terminal_for(child), Some(terminal));
        desktop.move_home(moving, peer).unwrap();
        assert_eq!(desktop.terminal_for(child), None);
        assert_eq!(desktop.focused(home), Some(staying));
        assert!(desktop.eligible(home).eq([terminal, child]));
        scene.solve(output, mapped).unwrap();
        assert_eq!(slots(&scene, dock), [(moving, rect(0, 400, 400))]);
        assert_eq!(
            slots(&scene, panel),
            [(staying, rect(0, 247, 400)), (moving, rect(247, 400, 400))]
        );
        scene.desktop_mut().unshare(moving, "work").unwrap();
        scene.solve(output, mapped).unwrap();
        assert_eq!(slots(&scene, panel), [(staying, rect(0, 247, 400))]);
    }
}

#[test]
fn closing_a_child_while_detached_preserves_an_independent_hide_and_retires_its_id() {
    let mut scene = Scene::new(7);
    let (panel, home) = connect(&mut scene, "panel");
    let (terminal, child) = pair(&mut scene, home);
    let desktop = scene.desktop_mut();
    desktop.disconnect(panel).unwrap();
    desktop.hide(at(terminal, home)).unwrap();
    desktop.close(child).unwrap();
    let fresh = desktop.open(home).unwrap();
    assert_eq!(fresh.slot(), child.slot());
    assert_eq!(desktop.terminal_for(fresh), None);
    assert!(desktop.eligible(home).eq([fresh]));
    desktop.unhide(at(terminal, home)).unwrap();
    scene.solve(output, mapped).unwrap();
    let (panel, _) = connect(&mut scene, "panel");
    scene.solve(output, mapped).unwrap();
    assert_eq!(
        slots(&scene, panel),
        [(terminal, rect(0, 247, 400)), (fresh, rect(247, 400, 400))]
    );
}

#[test]
fn closing_a_minimized_child_does_not_displace_the_prior_member() {
    let mut scene = Scene::new(9);
    let (_, home) = connect(&mut scene, "panel");
    let other = scene.desktop_mut().open(home).unwrap();
    scene.focus(at(other, home)).unwrap();
    let (terminal, child) = pair(&mut scene, home);
    let desktop = scene.desktop_mut();
    desktop.set_minimized(child, true).unwrap();
    assert_eq!(desktop.focused(home), Some(other));
    desktop.close(child).unwrap();
    assert!(desktop.is_visible(at(terminal, home)));
    assert_eq!(desktop.focused(home), Some(other));
}

#[test]
fn terminal_first_close_leaves_the_child_ordinary_even_after_id_reuse() {
    let mut scene = Scene::new(8);
    let (panel, home) = connect(&mut scene, "panel");
    let (terminal, child) = pair(&mut scene, home);
    scene.desktop_mut().close(terminal).unwrap();
    let fresh = scene.desktop_mut().open(home).unwrap();
    assert_eq!(fresh.slot(), terminal.slot());
    assert_eq!(scene.desktop().terminal_for(child), None);
    scene.solve(output, mapped).unwrap();
    assert_eq!(scene.desktop().focused(home), Some(child));
    assert!(scene.can_replace_terminal(owner(&scene, child)));
    scene.desktop_mut().close(child).unwrap();
    scene.solve(output, mapped).unwrap();
    assert_eq!(slots(&scene, panel), [(fresh, rect(0, 400, 400))]);
}
