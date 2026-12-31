use std::num::NonZeroU32;
use std::time::Duration;

use yambaru_core::control::{Change, Click, ColorKey, Grab, Role, Target, Transfer};
use yambaru_core::geometry::{Point, Rect, Scale, Size};
use yambaru_core::layout::{self, Center, Direction, Expansion, Width};
use yambaru_core::presented::{Hit, Surface};
use yambaru_core::scene::{Client, Neighbor, Output, Reveal, Scene, ScratchChange};
use yambaru_core::{OutputId, Placement, SavedOutput, Subscription, WindowId, WorkspaceId};

#[path = "focus/columns.rs"]
mod columns;
#[path = "focus/deck.rs"]
mod deck;
#[path = "focus/master.rs"]
mod master;
#[path = "focus/recent.rs"]
mod recent;
#[path = "focus/split.rs"]
mod split;

fn head(output: OutputId) -> Output {
    let dock = output.slot() != 0;
    Output {
        area: Rect {
            origin: Point {
                x: if dock { 800 } else { 0 },
                y: 0,
            },
            size: Size::new(800, 400).unwrap(),
        },
        scale: Scale::new(if dock { 180 } else { 120 }).unwrap(),
        color: ColorKey(1),
    }
}

fn connect(scene: &mut Scene, name: &str) -> (OutputId, WorkspaceId) {
    let output = scene
        .desktop_mut()
        .connect(SavedOutput::new(name, None))
        .unwrap();
    (output, scene.desktop().active(output).unwrap())
}

fn mapped(_: WindowId) -> Client {
    Client {
        geometry: Some(Rect {
            origin: Point { x: 0, y: 0 },
            size: Size::new(400, 400).unwrap(),
        }),
        ..Client::default()
    }
}

fn strip<const N: usize>() -> (Scene, [Target; N]) {
    let mut scene = Scene::new(1);
    let (output, workspace) = connect(&mut scene, "panel");
    let slots = std::array::from_fn(|_| Target {
        output,
        placement: Placement {
            window: scene.desktop_mut().open(workspace).unwrap(),
            workspace,
        },
    });
    scene.layout_mut(workspace).unwrap().center = Center::Never;
    scene.focus(slots[0].placement).unwrap();
    scene.solve(head, mapped).unwrap();
    (scene, slots)
}

fn neighbor(scene: &Scene, owner: Target, direction: Direction) -> Option<Neighbor> {
    let anchor = scene.control().lifetime(owner).unwrap();
    scene
        .neighbor(anchor, direction, head(owner.output), |_| true)
        .unwrap()
}

#[test]
fn arrows_start_at_the_confirmed_owner_not_the_remembered_layout_focus() {
    let (mut scene, [a, b, c]) = strip();
    let layout = scene.layout_mut(a.placement.workspace).unwrap();
    assert!(layout.place(
        c.placement.window,
        layout::Target {
            window: b.placement.window,
            direction: Direction::Down
        }
    ));
    scene.focus(c.placement).unwrap();
    scene.solve(head, mapped).unwrap();
    assert_eq!(
        neighbor(&scene, b, Direction::Down),
        Some(Neighbor::Visible(c))
    );
    assert_eq!(
        neighbor(&scene, c, Direction::Up),
        Some(Neighbor::Visible(b))
    );
    assert_eq!(
        neighbor(&scene, c, Direction::Left),
        Some(Neighbor::Visible(a))
    );
    assert_eq!(neighbor(&scene, b, Direction::Up), None);
    assert_eq!(neighbor(&scene, a, Direction::Left), None);
    assert_eq!(
        scene.desktop().focused(a.placement.workspace),
        Some(c.placement.window)
    );
}

#[test]
fn provisional_and_hidden_clients_do_not_mask_an_offscreen_committed_neighbor() {
    let (mut scene, [a, pending, hidden, last]) = strip();
    scene.desktop_mut().hide(hidden.placement).unwrap();
    let clients = |window| {
        if window == pending.placement.window {
            Client::default()
        } else {
            mapped(window)
        }
    };
    scene.solve(head, clients).unwrap();
    let token = scene.control().lifetime(a).unwrap();
    assert_eq!(scene.control().view(last), None);
    let request = scene
        .neighbor(token, Direction::Right, head(a.output), |id| {
            clients(id).geometry.is_some()
        })
        .unwrap();
    let Some(Neighbor::Reveal(request)) = request else {
        panic!("expected offscreen column");
    };
    assert!(scene.reveal(&request));
    assert_eq!(scene.control_mut().keyboard(last), Transfer::Rejected);
    scene.solve(head, clients).unwrap();
    assert_eq!(scene.revealed(request), Some(last));
    assert_eq!(
        scene.desktop().focused(a.placement.workspace),
        Some(a.placement.window)
    );
    assert_eq!(scene.control_mut().keyboard(last), Transfer::Applied);
    assert_eq!(scene.control().view(last).unwrap().slot.origin.x, 400);
    assert_eq!(neighbor(&scene, last, Direction::Right), None);
    assert_eq!(
        scene
            .neighbor(token, Direction::Right, head(a.output), |_| true)
            .unwrap(),
        None
    );
}

#[test]
fn monocle_proposes_new_sizes_without_displacing_mapped_content() {
    let (mut scene, [a, pending, hidden, b]) = strip();
    let workspace = a.placement.workspace;
    let clients = |id| {
        if id == pending.placement.window {
            Client::default()
        } else {
            mapped(id)
        }
    };
    scene.desktop_mut().hide(hidden.placement).unwrap();
    scene
        .layout_mut(workspace)
        .unwrap()
        .set_mode(layout::Mode::Monocle);
    scene.solve(head, clients).unwrap();
    let area = head(a.output).area;
    assert_eq!(scene.control().view(a).unwrap().clip, area);
    assert_eq!(
        scene
            .control()
            .feedback(pending.placement.window)
            .unwrap()
            .size,
        area.size
    );
    assert_eq!(scene.control().lifetime(pending), None);
    assert_eq!(scene.control().feedback(b.placement.window), None);
    let preview = scene
        .preview(a.output, workspace, head(a.output), None, clients)
        .unwrap()
        .unwrap();
    assert_eq!(preview, [scene.control().view(a).unwrap()]);
    let request = scene
        .neighbor(
            scene.control().lifetime(a).unwrap(),
            Direction::Right,
            head(a.output),
            |id| clients(id).geometry.is_some(),
        )
        .unwrap();
    let Some(Neighbor::Reveal(request)) = request else {
        panic!("expected a mapped sibling")
    };
    assert!(scene.reveal(&request));
    assert_eq!(scene.control_mut().keyboard(b), Transfer::Rejected);
    scene.solve(head, clients).unwrap();
    assert_eq!(scene.revealed(request), Some(b));
    assert_eq!(scene.control().lifetime(a), None);
    assert_eq!(scene.control_mut().keyboard(a), Transfer::Rejected);
    assert_eq!(scene.control().view(b).unwrap().clip, area);
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().lifetime(pending), None);
    assert_eq!(scene.control().view(b).unwrap().clip, area);
}

#[test]
fn moving_into_monocle_reveals_the_arrival_instead_of_the_old_occupant() {
    let (mut scene, [a, _]) = strip();
    let output = a.output;
    let tail = *scene.desktop().list(output).unwrap().last().unwrap();
    let resident = scene.desktop_mut().open(tail).unwrap();
    scene
        .layout_mut(tail)
        .unwrap()
        .set_mode(layout::Mode::Monocle);
    scene
        .focus(Placement {
            window: resident,
            workspace: tail,
        })
        .unwrap();
    let from = scene.control().lifetime(a).unwrap();
    let arrival = scene.move_home(from, tail).unwrap();
    scene.desktop_mut().activate(output, tail).unwrap();
    scene.solve(head, mapped).unwrap();
    let target = Target {
        output,
        placement: arrival,
    };
    assert_eq!(
        scene.views(output).map(|v| v.target).collect::<Vec<_>>(),
        [target]
    );
    assert_eq!(scene.control().owner(resident), None);
    assert!(scene.minimize(scene.control().lifetime(target).unwrap()));
    scene.solve(head, mapped).unwrap();
    assert_eq!(
        scene.control().owner(resident).unwrap().placement.workspace,
        tail
    );
    assert_eq!(scene.restore_minimized(tail), Some(arrival));
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().owner(arrival.window), Some(target));
    assert_eq!(scene.control().owner(resident), None);
}

fn shared() -> (Scene, Target, Target, Target) {
    let (mut scene, [origin]) = strip();
    let (output, workspace) = connect(&mut scene, "dock");
    let window = scene.desktop_mut().open(workspace).unwrap();
    let home = Target {
        placement: Placement { window, workspace },
        output,
    };
    let workspace = origin.placement.workspace;
    scene
        .desktop_mut()
        .subscribe(workspace, "docs", Subscription::Saved)
        .unwrap();
    scene.desktop_mut().share(window, "docs").unwrap();
    let preview = Target {
        placement: Placement { window, workspace },
        output: origin.output,
    };
    scene.solve(head, mapped).unwrap();
    (scene, origin, home, preview)
}

#[test]
fn restore_minimized_uses_suppression_order_not_focus_or_membership_order() {
    let (mut scene, [a, b, c]) = strip();
    let workspace = a.placement.workspace;
    for target in [b, a, c] {
        let from = scene.control().lifetime(target).unwrap();
        assert!(scene.minimize(from));
        assert!(!scene.minimize(from));
        scene.solve(head, mapped).unwrap();
    }
    assert_eq!(scene.desktop().focused(workspace), None);
    scene
        .desktop_mut()
        .set_minimized(b.placement.window, true)
        .unwrap();
    for target in [c, a, b] {
        assert!(scene.desktop().has_minimized());
        assert_eq!(scene.restore_minimized(workspace), Some(target.placement));
        assert_eq!(
            scene.desktop().focused(workspace),
            Some(target.placement.window)
        );
        assert_eq!(scene.control_mut().keyboard(target), Transfer::Rejected);
        scene.solve(head, mapped).unwrap();
        assert_eq!(scene.control().role(target), Some(Role::Owner));
    }
    assert!(!scene.desktop().has_minimized());
    assert_eq!(scene.restore_minimized(workspace), None);
}

#[test]
fn minimize_withdraws_both_heads_and_restore_reveals_the_subscribed_column() {
    let (mut scene, first, home, copy) = shared();
    let workspace = copy.placement.workspace;
    let window = home.placement.window;
    let preview = scene.control().lifetime(copy).unwrap();
    assert!(!scene.minimize(preview));
    let from = scene.control().lifetime(home).unwrap();
    assert!(scene.minimize(from));
    let changes = scene.solve(head, mapped).unwrap();
    for target in [home, copy] {
        assert!(changes.contains(&Change::Leave(window, target.output)));
        assert!(scene.desktop().is_member(target.placement));
        assert!(!scene.desktop().is_visible(target.placement));
    }

    // The restored column is beyond the right edge until it is focused.
    scene.layout_mut(workspace).unwrap().set_width(
        first.placement.window,
        Width::Logical(NonZeroU32::new(800).unwrap()),
    );
    assert_eq!(scene.restore_minimized(workspace), Some(copy.placement));
    assert_eq!(scene.desktop().home(window), Some(home.placement.workspace));
    assert_eq!(scene.desktop().focused(workspace), Some(window));
    assert_eq!(scene.control().owner(window), None);
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().role(home), Some(Role::Owner));
    assert_eq!(scene.control().role(copy), Some(Role::Preview));
    assert_eq!(scene.control().view(copy).unwrap().slot.origin.x, 400);
    assert_eq!(scene.restore_minimized(home.placement.workspace), None);
}

#[test]
fn restore_minimized_skips_hidden_and_departed_members_without_forgetting_them() {
    let (mut scene, [a, b, c]) = strip();
    let workspace = a.placement.workspace;
    let desktop = scene.desktop_mut();
    for target in [a, b, c] {
        desktop
            .set_minimized(target.placement.window, true)
            .unwrap();
    }
    desktop.hide(b.placement).unwrap();
    desktop.set_hidden(c.placement.window, true).unwrap();
    assert_eq!(scene.restore_minimized(workspace), Some(a.placement));
    assert_eq!(scene.restore_minimized(workspace), None);
    scene.desktop_mut().unhide(b.placement).unwrap();
    assert_eq!(scene.restore_minimized(workspace), Some(b.placement));

    let window = c.placement.window;
    let desktop = scene.desktop_mut();
    let other = *desktop.list(c.output).unwrap().last().unwrap();
    desktop.move_home(window, other).unwrap();
    desktop.set_hidden(window, false).unwrap();
    assert_eq!(scene.restore_minimized(workspace), None);
    assert_eq!(scene.restore_minimized(other), None);
    scene.desktop_mut().activate(c.output, other).unwrap();
    scene.desktop_mut().set_sleeping(true);
    assert_eq!(scene.restore_minimized(other), None);
    scene.desktop_mut().set_sleeping(false);
    assert_eq!(
        scene.restore_minimized(other),
        Some(Placement {
            window,
            workspace: other,
        })
    );
}

#[test]
fn minimize_cannot_follow_a_rejoined_copy_or_a_recycled_window_slot() {
    let (mut scene, _, home, copy) = shared();
    let window = home.placement.window;
    assert_eq!(scene.control_mut().keyboard(copy), Transfer::Applied);
    let stale = scene.control().lifetime(copy).unwrap();
    scene.desktop_mut().unshare(window, "docs").unwrap();
    scene.desktop_mut().share(window, "docs").unwrap();
    assert!(!scene.minimize(stale));
    scene.solve(head, mapped).unwrap();

    let from = scene.control().lifetime(home).unwrap();
    assert!(scene.minimize(from));
    assert!(scene.desktop().is_minimized(window));
    scene.desktop_mut().close(window).unwrap();
    let workspace = copy.placement.workspace;
    let replacement = scene.desktop_mut().open(workspace).unwrap();
    assert_eq!(window.slot(), replacement.slot());
    assert_ne!(window, replacement);
    assert!(!scene.minimize(from));
    assert!(!scene.desktop().is_minimized(window));
    assert!(!scene.desktop().is_minimized(replacement));
    assert!(!scene.desktop().has_minimized());
    assert_eq!(scene.restore_minimized(workspace), None);
}

#[test]
fn grabs_and_another_expansion_block_restore_without_consuming_it() {
    let (mut scene, [a, b]) = strip();
    let workspace = a.placement.workspace;
    let from = scene.control().lifetime(a).unwrap();
    scene
        .desktop_mut()
        .set_minimized(b.placement.window, true)
        .unwrap();
    scene.solve(head, mapped).unwrap();
    let grab = scene.control_mut().begin_grab(a, Grab::Modal).unwrap();
    assert!(!scene.minimize(from));
    assert_eq!(scene.restore_minimized(workspace), None);
    scene.control_mut().end_grab(grab);
    let pan = scene.begin_pan(a.output).unwrap();
    assert_eq!(scene.restore_minimized(workspace), None);
    scene.control_mut().end_grab(pan);
    for kind in [Expansion::Maximized, Expansion::Fullscreen] {
        let expansion = Some((a.placement.window, kind));
        scene.layout_mut(workspace).unwrap().expand(expansion);
        assert_eq!(scene.restore_minimized(workspace), None);
        assert_eq!(scene.layout(workspace).unwrap().expansion(), expansion);
    }
    scene.layout_mut(workspace).unwrap().expand(None);
    assert_eq!(scene.restore_minimized(workspace), Some(b.placement));
}

#[test]
fn sticky_seeds_a_new_float_once_without_transferring_the_pin_or_another_displays_focus() {
    let (mut scene, _, home, shared) = shared();
    let window = home.placement.window;
    let output = home.output;
    let area = head(output).area;
    let workspace = scene.desktop().list(output).unwrap()[1];
    let copy = Target {
        output,
        placement: Placement { window, workspace },
    };
    let local = Rect {
        origin: Point { x: 17, y: 21 },
        size: Size::new(210, 158).unwrap(),
    };
    let layout = scene.layout_mut(home.placement.workspace).unwrap();
    layout.set_float_bounds(window, Some(local));
    layout.toggle_always_on_top(window, area, local.size);
    scene.solve(head, mapped).unwrap();
    let from = scene.control().lifetime(home).unwrap();
    let preview = scene.control().lifetime(shared).unwrap();
    let grab = scene.control_mut().begin_grab(home, Grab::Pointer).unwrap();
    assert!(!scene.toggle_sticky(from, area, local.size));
    scene.control_mut().end_grab(grab);
    assert!(!scene.toggle_sticky(preview, head(shared.output).area, local.size));
    assert!(scene.toggle_sticky(from, area, local.size));
    scene.solve(head, mapped).unwrap();
    assert!(scene.desktop().is_sticky(copy.placement));
    assert!(!scene.desktop().is_sticky(shared.placement));
    assert_eq!(scene.control().lifetime(shared), Some(preview));
    assert_eq!(scene.control().owner(window), Some(home));
    assert_eq!(scene.control().view(copy), None);
    let views = scene
        .preview(output, workspace, head(output), None, mapped)
        .unwrap()
        .unwrap();
    assert_eq!(views[0].slot, scene.control().view(home).unwrap().slot);
    assert!(!scene.layout(workspace).unwrap().always_on_top(window));
    scene.desktop_mut().activate(output, workspace).unwrap();
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control_mut().keyboard(copy), Transfer::Applied);
    let changed = Rect {
        origin: Point { x: 30, y: 45 },
        ..local
    };
    scene
        .layout_mut(workspace)
        .unwrap()
        .set_float_bounds(window, Some(changed));
    let active = scene.control().lifetime(copy).unwrap();
    assert!(scene.minimize(active));
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().view(shared), None);
    assert_eq!(scene.restore_minimized(workspace), Some(copy.placement));
    scene.solve(head, mapped).unwrap();
    assert_eq!(
        scene
            .layout(workspace)
            .unwrap()
            .placement(window)
            .unwrap()
            .float_bounds(),
        Some(changed)
    );
    assert_eq!(scene.control_mut().keyboard(copy), Transfer::Applied);
    assert!(!scene.toggle_sticky(from, area, local.size));
    let now = scene.control().lifetime(copy).unwrap();
    assert!(scene.toggle_sticky(now, area, local.size));
    assert!(!scene.toggle_sticky(now, area, local.size));
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().view(copy), None);
    assert_eq!(scene.desktop().home(window), Some(home.placement.workspace));
    let original = scene.layout(home.placement.workspace).unwrap();
    assert!(original.always_on_top(window));
    assert_eq!(
        original.placement(window).unwrap().float_bounds(),
        Some(local)
    );
    assert_eq!(scene.control().owner(window), Some(shared));
}

fn named_pad(scene: &mut Scene, output: OutputId, name: &str) -> Target {
    let workspace = scene.desktop().active(output).unwrap();
    let window = scene.desktop_mut().open(workspace).unwrap();
    let area = head(output).area;
    assert!(scene.register_scratchpad(window, name.into(), area, area.size));
    Target {
        output,
        placement: Placement { window, workspace },
    }
}

#[test]
fn named_scratchpad_starts_hidden_and_releases_to_its_home_after_rapid_toggles() {
    let mut scene = Scene::new(1);
    let (output, workspace) = connect(&mut scene, "panel");
    let pad = named_pad(&mut scene, output, "notes");
    let window = pad.placement.window;
    assert_eq!(scene.desktop().named_scratchpad("notes"), Some(window));
    assert_eq!(scene.desktop().visible().next(), None);
    assert_eq!(scene.toggle_named_scratchpad(workspace, "Notes"), None);
    let shown = Some(ScratchChange::Shown(pad.placement));
    assert_eq!(scene.toggle_named_scratchpad(workspace, "notes"), shown);
    assert_eq!(
        scene.toggle_named_scratchpad(workspace, "notes"),
        Some(ScratchChange::Hidden)
    );
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().view(pad), None);
    assert_eq!(scene.toggle_scratchpad(workspace, false), shown);
    scene.solve(head, mapped).unwrap();
    let slot = scene.control().view(pad).unwrap().slot;
    assert_eq!(slot.origin, Point { x: 100, y: 50 });
    assert_eq!(slot.size, Size::new(600, 300).unwrap());
    let from = scene.control().lifetime(pad).unwrap();
    assert!(scene.stash(from, head(output).area, slot.size));
    assert_eq!(scene.desktop().named_scratchpad("notes"), None);
    assert_eq!(scene.toggle_named_scratchpad(workspace, "notes"), None);
    assert!(!scene.desktop().has_scratchpads());
    assert!(scene.desktop().is_visible(pad.placement));
}

#[test]
fn reversing_a_hide_recalls_the_original_pad_even_if_the_pool_changed() {
    let mut scene = Scene::new(1);
    let (output, workspace) = connect(&mut scene, "panel");
    let original = named_pad(&mut scene, output, "notes").placement;
    assert_eq!(
        scene.toggle_scratchpad(workspace, false),
        Some(ScratchChange::Shown(original))
    );
    assert_eq!(
        scene.toggle_scratchpad(workspace, false),
        Some(ScratchChange::Hidden)
    );
    let late = named_pad(&mut scene, output, "terminal").placement;
    assert!(scene.recall_scratchpad(original));
    assert!(!scene.recall_scratchpad(late));
    assert_eq!(scene.desktop().summoned(), Some(original));
    assert_eq!(
        scene.toggle_scratchpad(workspace, false),
        Some(ScratchChange::Hidden)
    );
    scene.desktop_mut().close(original.window).unwrap();
    assert!(!scene.recall_scratchpad(original));
    assert_eq!(scene.desktop().summoned(), None);
    assert_eq!(
        scene.toggle_scratchpad(workspace, false),
        Some(ScratchChange::Shown(late))
    );
}

#[test]
fn late_named_scratchpads_leave_the_shown_pad_and_its_grab_alone() {
    let mut scene = Scene::new(1);
    let (output, workspace) = connect(&mut scene, "panel");
    let a = named_pad(&mut scene, output, "a");
    assert_eq!(
        scene.toggle_named_scratchpad(workspace, "a"),
        Some(ScratchChange::Shown(a.placement))
    );
    scene.focus(a.placement).unwrap();
    scene.solve(head, mapped).unwrap();
    let from = scene.control().lifetime(a).unwrap();
    let grab = scene.control_mut().begin_grab(a, Grab::Pointer).unwrap();
    let b = named_pad(&mut scene, output, "b");
    let c = named_pad(&mut scene, output, "c");
    assert_eq!(scene.toggle_named_scratchpad(workspace, "b"), None);
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().grab(), Some(grab));
    assert_eq!(scene.control().lifetime(a), Some(from));
    assert_eq!(scene.desktop().focused(workspace), Some(a.placement.window));
    assert_eq!(scene.desktop().summoned(), Some(a.placement));
    assert_eq!(scene.control().view(b), None);
    assert_eq!(scene.control().view(c), None);
    scene.control_mut().end_grab(grab);

    scene.desktop_mut().hide(b.placement).unwrap();
    assert_eq!(scene.toggle_named_scratchpad(workspace, "b"), None);
    assert_eq!(scene.toggle_named_scratchpad(workspace, "missing"), None);
    assert_eq!(scene.desktop().summoned(), Some(a.placement));
    scene.desktop_mut().unhide(b.placement).unwrap();
    assert_eq!(
        scene.toggle_named_scratchpad(workspace, "b"),
        Some(ScratchChange::Shown(b.placement))
    );
    assert!(!scene.stash(from, head(output).area, head(output).area.size));
    scene.solve(head, mapped).unwrap();
    assert!(scene.views(output).map(|v| v.target).eq([b]));
    assert_eq!(
        scene.toggle_scratchpad(workspace, true),
        Some(ScratchChange::Shown(a.placement))
    );
}

#[test]
fn named_scratchpad_moves_between_active_heads_and_can_be_relaunched_after_close() {
    let (mut scene, [peer]) = strip();
    let output = peer.output;
    let area = head(output).area;
    let home = peer.placement.workspace;
    let (dock, workspace) = connect(&mut scene, "dock");
    let pad = named_pad(&mut scene, output, "notes");
    let window = pad.placement.window;
    let other = scene.desktop_mut().open(home).unwrap();
    assert!(!scene.register_scratchpad(other, "notes".into(), area, area.size));
    assert!(!scene.register_scratchpad(window, "mail".into(), area, area.size));
    assert!(!scene.desktop().is_scratchpad(other));
    let tail = *scene.desktop().list(output).unwrap().last().unwrap();
    assert_eq!(scene.toggle_named_scratchpad(tail, "notes"), None);
    scene.desktop_mut().set_sleeping(true);
    assert_eq!(scene.toggle_named_scratchpad(home, "notes"), None);
    scene.desktop_mut().set_sleeping(false);
    assert_eq!(
        scene.toggle_named_scratchpad(home, "notes"),
        Some(ScratchChange::Shown(pad.placement))
    );
    let copy = Placement { window, workspace };
    assert_eq!(
        scene.toggle_named_scratchpad(workspace, "notes"),
        Some(ScratchChange::Shown(copy))
    );
    assert!(!scene.desktop().is_visible(pad.placement));
    assert_eq!(scene.desktop().list(dock).unwrap(), [workspace]);
    scene.desktop_mut().close(window).unwrap();
    assert_eq!(scene.desktop().named_scratchpad("notes"), None);
    assert_eq!(scene.desktop().summoned(), None);
    assert!(!scene.desktop().is_member(copy));
    let retry = scene.desktop_mut().open(home).unwrap();
    assert_eq!(retry.slot(), window.slot());
    assert!(!scene.register_scratchpad(window, "notes".into(), area, area.size));
    assert!(scene.register_scratchpad(retry, "notes".into(), area, area.size));
    assert_eq!(scene.desktop().named_scratchpad("notes"), Some(retry));
}

#[test]
fn a_named_scratchpad_survives_a_fully_reserved_work_area() {
    let mut scene = Scene::new(1);
    let (output, workspace) = connect(&mut scene, "panel");
    let height = head(output).area.size.height();
    scene.layout_mut(workspace).unwrap().reserved.top = height;
    let pad = named_pad(&mut scene, output, "notes");
    assert_eq!(
        scene.toggle_named_scratchpad(workspace, "notes"),
        Some(ScratchChange::Shown(pad.placement))
    );
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().view(pad), None);
    scene.layout_mut(workspace).unwrap().reserved.top = height - 40;
    scene.solve(head, mapped).unwrap();
    let view = scene.control().view(pad).unwrap();
    assert_eq!(view.clip.origin.y, (height - 40) as i32);
    assert_eq!(view.clip.size.height(), 40);
}

#[test]
fn the_summoned_layer_suspends_its_own_fullscreen_and_survives_rapid_toggles() {
    let (mut scene, [pad, peer]) = strip();
    let Placement { window, workspace } = pad.placement;
    let area = head(pad.output).area;
    let expanded = Some((window, Expansion::Fullscreen));
    assert!(scene.layout_mut(workspace).unwrap().expand(expanded));
    scene.solve(head, mapped).unwrap();
    let old = scene.control().lifetime(pad).unwrap();
    assert!(scene.stash(old, area, area.size));
    assert_eq!(
        scene.toggle_scratchpad(workspace, false),
        Some(ScratchChange::Shown(pad.placement))
    );
    assert_eq!(
        scene.toggle_scratchpad(workspace, false),
        Some(ScratchChange::Hidden)
    );
    scene.solve(head, mapped).unwrap();
    assert!(scene.control().owner(window).is_none());
    assert!(scene.control().view(peer).is_some());
    assert!(!scene.stash(old, area, area.size));
    assert_eq!(
        scene.toggle_scratchpad(workspace, true),
        Some(ScratchChange::Shown(pad.placement))
    );
    scene.solve(head, mapped).unwrap();
    assert_eq!(
        scene
            .views(pad.output)
            .map(|v| v.target)
            .collect::<Vec<_>>(),
        [peer, pad]
    );
    assert!(!scene.covered(peer.placement));
    let layout = scene.layout_mut(workspace).unwrap();
    assert_eq!(layout.active_expansion(), None);
    assert_eq!(layout.client_expansion(window), None);
    assert!(!layout.toggle_always_on_top(window, area, area.size));
    assert!(!layout.toggle_floating(window, area, area.size));
    assert!(!layout.set_simulated_fullscreen(window, true));
    assert!(!layout.expand(Some((window, Expansion::Maximized))));
    let life = scene.control().lifetime(pad).unwrap();
    assert!(!scene.toggle_sticky(life, area, area.size));
    let tail = *scene.desktop().list(pad.output).unwrap().last().unwrap();
    assert_eq!(scene.move_home(life, tail), None);
    assert!(scene.stash(life, area, area.size));
    scene.solve(head, mapped).unwrap();
    assert_eq!(
        scene.layout(workspace).unwrap().active_expansion(),
        expanded
    );
    assert_eq!(scene.control().view(pad).unwrap().slot, area);
    assert!(scene.control().view(peer).is_none());
}

#[test]
fn a_summoned_copy_sits_above_a_pin_without_changing_either_placement() {
    let (mut scene, peer, home, copy) = shared();
    let Placement { window, workspace } = copy.placement;
    let area = head(copy.output).area;
    assert!(scene.layout_mut(workspace).unwrap().toggle_always_on_top(
        peer.placement.window,
        area,
        area.size,
    ));
    let from = scene.control().lifetime(home).unwrap();
    assert!(scene.stash(from, head(home.output).area, area.size));
    assert_eq!(
        scene.toggle_scratchpad(workspace, false),
        Some(ScratchChange::Shown(copy.placement))
    );
    scene.solve(head, mapped).unwrap();
    assert!(scene.control().view(home).is_none());
    assert_eq!(
        scene
            .views(copy.output)
            .map(|v| v.target)
            .collect::<Vec<_>>(),
        [peer, copy]
    );
    assert_eq!(scene.control().owner(window), Some(copy));
    let life = scene.control().lifetime(copy).unwrap();
    assert!(scene.minimize(life));
    assert_eq!(scene.restore_minimized(workspace), None);
    scene.solve(head, mapped).unwrap();
    assert!(scene.control().owner(window).is_none());
    assert_eq!(
        scene.toggle_scratchpad(workspace, false),
        Some(ScratchChange::Shown(copy.placement))
    );
    scene.solve(head, mapped).unwrap();
    let life = scene.control().lifetime(copy).unwrap();
    assert!(scene.stash(life, area, area.size));
    scene.solve(head, mapped).unwrap();
    assert!(scene.control().view(home).is_some());
    assert_eq!(
        scene
            .views(copy.output)
            .map(|v| v.target)
            .collect::<Vec<_>>(),
        [copy, peer]
    );
    assert_eq!(scene.desktop().home(window), Some(home.placement.workspace));
}

#[test]
fn only_the_pinned_join_can_cover_an_expanded_neighbor() {
    let (mut scene, peer, home, copy) = shared();
    let Placement { window, workspace } = copy.placement;
    let area = head(copy.output).area;
    let original = scene.control().view(home).unwrap();
    let layout = scene.layout_mut(workspace).unwrap();
    assert!(layout.toggle_always_on_top(window, area, area.size));
    assert!(layout.expand(Some((peer.placement.window, Expansion::Fullscreen))));
    scene.solve(head, mapped).unwrap();
    assert!(!scene.covered(copy.placement));
    assert!(
        !scene
            .layout(home.placement.workspace)
            .unwrap()
            .always_on_top(window)
    );
    assert_eq!(scene.control().view(home), Some(original));
    assert_eq!(scene.control().view(peer).unwrap().slot, area);
    assert_eq!(
        scene.control().view(copy).unwrap().slot.size,
        Size::new(600, 300).unwrap()
    );
    assert_eq!(scene.control_mut().keyboard(copy), Transfer::Applied);
    assert!(scene.minimize(scene.control().lifetime(copy).unwrap()));
    scene.solve(head, mapped).unwrap();
    assert!(scene.control().view(copy).is_none());
    assert_eq!(scene.restore_minimized(workspace), Some(copy.placement));
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().view(peer).unwrap().slot, area);
    assert!(scene.control().view(copy).is_some());

    // A rejoined copy must not bypass coverage even before the next solve.
    scene.desktop_mut().unshare(window, "docs").unwrap();
    scene.desktop_mut().share(window, "docs").unwrap();
    assert!(scene.covered(copy.placement));
    scene.solve(head, mapped).unwrap();
    assert!(!scene.layout(workspace).unwrap().always_on_top(window));
    assert!(scene.control().view(copy).is_none());
    assert!(scene.control().view(home).is_some());
}

#[test]
fn simulated_fullscreen_stays_on_the_controlling_placement_and_expires_on_rejoin() {
    let (mut scene, peer, home, copy) = shared();
    let Placement { workspace, window } = copy.placement;
    assert_eq!(scene.control_mut().keyboard(copy), Transfer::Applied);
    let before = scene.control().feedback(window);
    let neighbor = scene.control().view(peer).unwrap();
    let own = scene.control().view(copy).unwrap();
    assert!(
        scene
            .layout_mut(workspace)
            .unwrap()
            .set_simulated_fullscreen(window, true)
    );
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().feedback(window), before);
    assert_eq!(scene.control().view(copy), Some(own));
    assert_eq!(scene.control().view(peer), Some(neighbor));
    assert!(!scene.covered(peer.placement));
    let advertised = |scene: &Scene| {
        let owner = scene.control().owner(window).unwrap();
        scene
            .layout(owner.placement.workspace)
            .unwrap()
            .client_expansion(window)
    };
    assert_eq!(advertised(&scene), Some(Expansion::Fullscreen));
    assert_eq!(scene.control_mut().keyboard(home), Transfer::Applied);
    assert_eq!(advertised(&scene), None);
    assert_eq!(scene.control_mut().keyboard(copy), Transfer::Applied);
    assert_eq!(advertised(&scene), Some(Expansion::Fullscreen));

    assert!(scene.minimize(scene.control().lifetime(copy).unwrap()));
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.restore_minimized(workspace), Some(copy.placement));
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control_mut().keyboard(copy), Transfer::Applied);
    assert_eq!(advertised(&scene), Some(Expansion::Fullscreen));
    scene.desktop_mut().unshare(window, "docs").unwrap();
    scene.desktop_mut().share(window, "docs").unwrap();
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control_mut().keyboard(copy), Transfer::Applied);
    assert_eq!(advertised(&scene), None);
}

#[test]
fn minimizing_an_expanded_float_keeps_its_expansion_and_underlying_bounds() {
    let (mut scene, [a, b]) = strip();
    let Placement { workspace, window } = a.placement;
    let bounds = Rect {
        origin: Point { x: 17, y: 29 },
        size: Size::new(300, 180).unwrap(),
    };
    let layout = scene.layout_mut(workspace).unwrap();
    assert!(layout.set_float_bounds(window, Some(bounds)));
    let expansion = Some((window, Expansion::Fullscreen));
    layout.expand(expansion);
    scene.solve(head, mapped).unwrap();
    let from = scene.control().lifetime(a).unwrap();
    assert!(scene.minimize(from));
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().role(b), Some(Role::Owner));
    assert_eq!(scene.restore_minimized(workspace), Some(a.placement));
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.layout(workspace).unwrap().expansion(), expansion);
    assert_eq!(scene.control().view(a).unwrap().slot, head(a.output).area);
    assert_eq!(scene.control().view(b), None);
    scene.layout_mut(workspace).unwrap().expand(None);
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().view(a).unwrap().slot, bounds);
}

#[test]
fn moving_home_rejects_a_preview_grab_and_rejoined_source() {
    let (mut scene, origin, home, preview) = shared();
    let window = home.placement.window;
    let tail = *scene.desktop().list(origin.output).unwrap().last().unwrap();
    let from = scene.control().lifetime(preview).unwrap();
    assert_eq!(scene.move_home(from, tail), None);
    assert_eq!(scene.control_mut().keyboard(preview), Transfer::Applied);
    let grab = scene
        .control_mut()
        .begin_grab(preview, Grab::Pointer)
        .unwrap();
    assert_eq!(scene.move_home(from, tail), None);
    scene.control_mut().end_grab(grab);

    // Rejoining before the next solve leaves the same target in Control.
    scene.desktop_mut().unshare(window, "docs").unwrap();
    scene.desktop_mut().share(window, "docs").unwrap();
    assert_eq!(scene.move_home(from, tail), None);
    assert_eq!(scene.desktop().home(window), Some(home.placement.workspace));
    assert_eq!(
        scene.desktop().list(origin.output).unwrap().last(),
        Some(&tail)
    );
}

#[test]
fn moving_home_waits_until_the_expanded_resident_is_hidden() {
    let (mut scene, [source, _]) = strip();
    let from = scene.control().lifetime(source).unwrap();
    let window = source.placement.window;
    let workspace = *scene.desktop().list(source.output).unwrap().last().unwrap();
    let resident = scene.desktop_mut().open(workspace).unwrap();
    for kind in [Expansion::Fullscreen, Expansion::Maximized] {
        let expansion = Some((resident, kind));
        assert!(scene.layout_mut(workspace).unwrap().expand(expansion));
        assert_eq!(scene.move_home(from, workspace), None);
        assert_eq!(
            scene.desktop().home(window),
            Some(source.placement.workspace)
        );
        assert_eq!(scene.layout(workspace).unwrap().expansion(), expansion);
    }

    scene.desktop_mut().set_minimized(resident, true).unwrap();
    let placement = scene.move_home(from, workspace).unwrap();
    scene
        .desktop_mut()
        .activate(source.output, workspace)
        .unwrap();
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().owner(window).unwrap().placement, placement);
}

#[test]
fn moving_home_respects_local_hides_and_reveals_the_existing_tagged_column() {
    let (mut scene, [source, _]) = strip();
    let window = source.placement.window;
    let output = source.output;
    let workspace = *scene.desktop().list(output).unwrap().last().unwrap();
    let destination = Placement { window, workspace };
    let first = scene.desktop_mut().open(workspace).unwrap();
    scene
        .desktop_mut()
        .subscribe(workspace, "docs", Subscription::Saved)
        .unwrap();
    scene.desktop_mut().share(window, "docs").unwrap();
    scene.desktop_mut().hide(destination).unwrap();
    scene.desktop_mut().unshare(window, "docs").unwrap();
    let from = scene.control().lifetime(source).unwrap();
    assert_eq!(scene.move_home(from, workspace), None);
    assert_eq!(
        scene.desktop().home(window),
        Some(source.placement.workspace)
    );

    scene.desktop_mut().unhide(destination).unwrap();
    scene.desktop_mut().share(window, "docs").unwrap();
    let layout = scene.layout_mut(workspace).unwrap();
    layout.center = Center::Never;
    layout.set_width(first, Width::Logical(NonZeroU32::new(800).unwrap()));
    layout.pan(0);
    assert_eq!(scene.move_home(from, workspace), Some(destination));
    assert_eq!(scene.desktop().home(window), Some(workspace));
    assert!(scene.desktop().tags(window).eq(["docs"]));
    assert_eq!(
        scene.desktop().active(output),
        Some(source.placement.workspace)
    );
    let target = Target {
        output,
        placement: destination,
    };
    assert_eq!(scene.control_mut().keyboard(target), Transfer::Rejected);
    scene.desktop_mut().activate(output, workspace).unwrap();
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().owner(window), Some(target));
}

#[test]
fn a_neighbor_on_the_keyboard_head_is_a_direct_transfer_not_a_preview_click() {
    let (mut scene, origin, home, preview) = shared();
    let window = home.placement.window;
    let mut surface = Surface::new(window, Duration::from_millis(100));
    let configure = surface
        .sync(scene.control(), 1, Duration::ZERO)
        .unwrap()
        .unwrap();
    assert_eq!(configure.feedback.scale.units(), 180);
    surface.ack(window, configure.serial).unwrap();
    surface
        .commit(window, 1, mapped(window).geometry.unwrap())
        .unwrap();
    let frame = surface.plan(scene.control(), preview).unwrap();
    assert!(surface.submit(scene.control(), &frame));
    assert!(surface.present(frame));
    assert_eq!(
        surface.hit(scene.control(), preview, 500., 200.),
        Some(Hit::Preview)
    );
    assert_eq!(neighbor(&scene, preview, Direction::Left), None);
    assert_eq!(
        neighbor(&scene, origin, Direction::Right),
        Some(Neighbor::Visible(preview))
    );
    assert_eq!(scene.control_mut().keyboard(preview), Transfer::Applied);
    assert_eq!(scene.control().feedback(window).unwrap().scale.units(), 120);
    assert_eq!(scene.desktop().home(window), Some(home.placement.workspace));
    assert_eq!(scene.control_mut().press(preview, 0x110), Click::Forward);
    assert_eq!(
        neighbor(&scene, preview, Direction::Left),
        Some(Neighbor::Visible(origin))
    );
}

#[test]
fn each_grab_defers_even_an_existing_owner_and_only_the_anchor_withdraws_it() {
    let (mut scene, [a, b]) = strip();
    for kind in [Grab::Pointer, Grab::Drag, Grab::Modal] {
        let id = scene.control_mut().begin_grab(a, kind).unwrap();
        assert_eq!(scene.begin_pan(a.output), None);
        assert_eq!(neighbor(&scene, b, Direction::Left), None);
        assert_eq!(
            neighbor(&scene, a, Direction::Right),
            Some(Neighbor::Visible(b))
        );
        assert_eq!(scene.control_mut().keyboard(b), Transfer::Deferred);
        scene.solve(head, mapped).unwrap();
        assert_eq!(scene.control().pending(), Some(b));
        assert_eq!(scene.control_mut().keyboard(a), Transfer::Applied);
        assert_eq!(scene.control().pending(), None);
        assert_eq!(scene.control_mut().keyboard(b), Transfer::Deferred);
        assert_eq!(scene.control_mut().end_grab(id), Some(Transfer::Applied));
        assert_eq!(scene.control_mut().end_grab(id), None);
        assert_eq!(scene.control().grab(), None);
    }
}

#[test]
fn losing_the_displaced_owner_withdraws_a_deferred_transfer() {
    let (mut scene, a, home, preview) = shared();
    let id = scene.control_mut().begin_grab(a, Grab::Modal).unwrap();
    assert_eq!(scene.control_mut().keyboard(preview), Transfer::Deferred);
    scene.desktop_mut().disconnect(home.output).unwrap();
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().role(preview), Some(Role::Owner));
    assert_eq!(scene.control().pending(), None);
    assert_eq!(scene.control_mut().end_grab(id), None);
}

fn clipped() -> (Scene, Target, Target, Reveal) {
    let (mut scene, a, _, preview) = shared();
    scene.layout_mut(a.placement.workspace).unwrap().set_width(
        a.placement.window,
        Width::Logical(NonZeroU32::new(800).unwrap()),
    );
    scene.solve(head, mapped).unwrap();
    let Some(Neighbor::Reveal(request)) = neighbor(&scene, a, Direction::Right) else {
        panic!("expected clipped shared neighbor");
    };
    (scene, a, preview, request)
}

#[test]
fn reveal_cannot_move_a_grab_or_follow_a_rejoined_destination() {
    let (mut scene, a, preview, request) = clipped();
    let grab = scene.control_mut().begin_grab(a, Grab::Pointer).unwrap();
    assert!(!scene.reveal(&request));
    assert_eq!(neighbor(&scene, a, Direction::Right), None);
    scene.control_mut().end_grab(grab);
    assert!(!scene.reveal(&request));
    let Some(Neighbor::Reveal(request)) = neighbor(&scene, a, Direction::Right) else {
        panic!("expected clipped shared neighbor after release");
    };
    assert!(scene.reveal(&request));
    let window = preview.placement.window;
    scene.desktop_mut().unshare(window, "docs").unwrap();
    scene.desktop_mut().share(window, "docs").unwrap();
    scene
        .layout_mut(preview.placement.workspace)
        .unwrap()
        .focus(window);
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().role(preview), Some(Role::Preview));
    assert_eq!(scene.revealed(request), None);
}

#[test]
fn an_explicit_dock_transfer_but_not_automatic_fallback_supersedes_a_reveal() {
    for explicit in [false, true] {
        let (mut scene, [a, b]) = strip();
        let (output, workspace) = connect(&mut scene, "dock");
        let window = a.placement.window;
        let dock = Target {
            output,
            placement: Placement { workspace, window },
        };
        scene
            .desktop_mut()
            .subscribe(workspace, "mail", Subscription::Saved)
            .unwrap();
        scene.desktop_mut().share(window, "mail").unwrap();
        for slot in [a, b] {
            scene
                .layout_mut(slot.placement.workspace)
                .unwrap()
                .set_width(
                    slot.placement.window,
                    Width::Logical(NonZeroU32::new(800).unwrap()),
                );
        }
        scene.solve(head, mapped).unwrap();
        let Some(Neighbor::Reveal(request)) = neighbor(&scene, a, Direction::Right) else {
            panic!("expected clipped neighbor");
        };
        assert_eq!(scene.control().role(dock), Some(Role::Preview));
        assert!(scene.reveal(&request));
        if explicit {
            assert_eq!(scene.control_mut().keyboard(dock), Transfer::Applied);
        }
        connect(&mut scene, "unrelated");
        scene.solve(head, mapped).unwrap();
        assert_eq!(scene.control().role(a), None);
        assert_eq!(scene.control().role(dock), Some(Role::Owner));
        assert_eq!(scene.revealed(request.clone()), (!explicit).then_some(b));
        assert_eq!(scene.revealed(request), None);
    }
}

#[test]
fn losing_the_origin_buffer_before_culling_permanently_revokes_the_reveal() {
    let (mut scene, a, preview, request) = clipped();
    assert!(scene.reveal(&request));
    scene
        .solve(head, |window| {
            if window == a.placement.window {
                Client::default()
            } else {
                mapped(window)
            }
        })
        .unwrap();
    assert_eq!(scene.control().role(preview), Some(Role::Preview));
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.revealed(request), None);
}

#[test]
fn a_reconnected_head_cannot_inherit_a_keyboard_origin_or_a_reveal() {
    let (mut scene, a, _, request) = clipped();
    let token = scene.control().lifetime(a).unwrap();
    scene.desktop_mut().disconnect(a.output).unwrap();
    let (fresh, _) = connect(&mut scene, "panel");
    scene
        .desktop_mut()
        .activate(fresh, a.placement.workspace)
        .unwrap();
    scene.solve(head, mapped).unwrap();
    assert_ne!(a.output, fresh);
    assert_eq!(
        scene.control().role(Target { output: fresh, ..a }),
        Some(Role::Owner)
    );
    assert_eq!(
        scene
            .neighbor(token, Direction::Right, head(fresh), |_| true)
            .unwrap(),
        None
    );
    assert!(!scene.reveal(&request));
}

#[test]
fn empty_background_pan_owns_the_same_seat_until_cancellation_or_release() {
    let (mut scene, [a]) = strip();
    let (dock, empty) = connect(&mut scene, "dock");
    let id = scene.begin_pan(dock).unwrap();
    scene.control_mut().consume(0x112);
    assert_eq!(id.kind(), Grab::Pan);
    assert_eq!(id.target(), None);
    assert_eq!((id.output(), id.workspace()), (dock, empty));
    assert_eq!(scene.control_mut().keyboard(a), Transfer::Rejected);
    assert_eq!(scene.control_mut().begin_grab(a, Grab::Drag), None);
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().grab(), Some(id));
    scene.desktop_mut().disconnect(dock).unwrap();
    assert!(
        scene
            .solve(head, mapped)
            .unwrap()
            .contains(&Change::Cancelled(id))
    );
    assert_eq!(scene.control_mut().release(0x112), Click::Consume);
    let next = scene.begin_pan(a.output).unwrap();
    assert_eq!(scene.control_mut().end_grab(id), None);
    assert_eq!(scene.control().grab(), Some(next));
    let tail = *scene.desktop().list(a.output).unwrap().last().unwrap();
    scene.desktop_mut().activate(a.output, tail).unwrap();
    assert!(
        scene
            .solve(head, mapped)
            .unwrap()
            .contains(&Change::Cancelled(next))
    );
    let last = scene.begin_pan(a.output).unwrap();
    scene.desktop_mut().set_sleeping(true);
    assert_eq!(
        scene.solve(head, mapped).unwrap(),
        [Change::Cancelled(last)]
    );
    assert_eq!(scene.begin_pan(a.output), None);
    scene.desktop_mut().set_sleeping(false);
    let awake = scene.begin_pan(a.output).unwrap();
    assert_eq!(scene.control_mut().end_grab(awake), None);
    assert_eq!(scene.control().grab(), None);
}
