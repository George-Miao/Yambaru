use yambaru_core::control::Transfer;
use yambaru_core::layout::{Direction, Limits, Mode};
use yambaru_core::scene::{Client, Neighbor, ScratchChange};

use super::{Scene, Size, connect, head, mapped, neighbor, strip};

#[test]
fn a_late_buffer_cannot_replace_the_live_tab_without_an_authorized_reveal() {
    let (mut scene, [a, pending, b, hidden, d]) = strip();
    let workspace = a.placement.workspace;
    scene.desktop_mut().hide(hidden.placement).unwrap();
    scene.layout_mut(workspace).unwrap().set_mode(Mode::Deck);
    let without = |window| {
        move |id| {
            if id == window {
                Client::default()
            } else {
                mapped(id)
            }
        }
    };
    let clients = without(pending.placement.window);
    scene.solve(head, clients).unwrap();
    assert_eq!(scene.control().view(b).unwrap().tab, Some((1, 2)));
    assert_eq!(scene.control().lifetime(pending), None);
    assert_eq!(scene.control().feedback(hidden.placement.window), None);
    assert_eq!(
        scene
            .control()
            .feedback(pending.placement.window)
            .unwrap()
            .size,
        Size::new(400, 400).unwrap()
    );
    let preview = scene
        .preview(
            a.output,
            workspace,
            head(a.output),
            None,
            without(b.placement.window),
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        preview.iter().map(|v| v.target).collect::<Vec<_>>(),
        [a, pending]
    );
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().view(pending), None);
    assert_eq!(scene.control().view(b).unwrap().tab, Some((2, 3)));
    assert_eq!(
        neighbor(&scene, a, Direction::Right),
        Some(Neighbor::Visible(b))
    );
    let Some(Neighbor::Reveal(request)) = neighbor(&scene, b, Direction::Down) else {
        panic!("expected the next mapped stack member");
    };
    assert!(scene.reveal(&request));
    assert_eq!(scene.control_mut().keyboard(d), Transfer::Rejected);
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.revealed(request), Some(d));
    assert_eq!(scene.control().lifetime(b), None);
    assert_eq!(scene.control().view(d).unwrap().tab, Some((3, 3)));
    assert_eq!(
        neighbor(&scene, d, Direction::Left),
        Some(Neighbor::Visible(a))
    );

    scene.focus(a.placement).unwrap();
    scene.solve(head, without(d.placement.window)).unwrap();
    assert_eq!(scene.control().view(pending).unwrap().tab, Some((1, 2)));
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().view(d), None);
    scene.solve(head, without(d.placement.window)).unwrap();
    scene
        .layout_mut(workspace)
        .unwrap()
        .reveal(d.placement.window, 0);
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().view(d).unwrap().tab, Some((3, 3)));
    assert_eq!(scene.control().view(pending), None);
}

#[test]
fn a_provisional_master_gets_a_configure_but_not_the_only_pixel() {
    let mut scene = Scene::new(1);
    let (output, workspace) = connect(&mut scene, "panel");
    let master = scene.desktop_mut().open(workspace).unwrap();
    let stack = scene.desktop_mut().open(workspace).unwrap();
    scene.layout_mut(workspace).unwrap().set_mode(Mode::Deck);
    let narrow = |id| {
        let mut output = head(id);
        output.area.size = Size::new(1, 400).unwrap();
        output
    };
    let clients = |id| {
        if id == master {
            Client::default()
        } else {
            mapped(id)
        }
    };
    scene.solve(narrow, clients).unwrap();
    assert_eq!(
        scene.control().feedback(master).unwrap().size,
        narrow(output).area.size
    );
    assert_eq!(scene.control().owner(master), None);
    let owner = scene.control().owner(stack).unwrap();
    assert_eq!(
        scene.control().view(owner).unwrap().clip,
        narrow(output).area
    );
}

#[test]
fn a_one_pixel_deck_proposes_all_sizes_and_displays_the_only_mapped_master() {
    let (mut scene, [pending, second, stack]) = strip();
    let workspace = pending.placement.workspace;
    let layout = scene.layout_mut(workspace).unwrap();
    layout.masters = 2.try_into().unwrap();
    layout.set_mode(Mode::Deck);
    let pixel = |output| {
        let mut spec = head(output);
        spec.area.size = Size::new(1, 1).unwrap();
        spec
    };
    scene
        .solve(pixel, |id| {
            if id == second.placement.window {
                mapped(id)
            } else {
                Client::default()
            }
        })
        .unwrap();
    for target in [pending, stack] {
        assert_eq!(scene.control().lifetime(target), None);
        assert_eq!(
            scene
                .control()
                .feedback(target.placement.window)
                .unwrap()
                .size,
            pixel(target.output).area.size
        );
    }
    assert_eq!(
        scene.control().view(second).unwrap().clip,
        pixel(second.output).area
    );
}

#[test]
fn revealing_a_collapsed_master_lane_skips_an_unpaintable_first_row() {
    let (mut scene, [first, second, stack]) = strip();
    let workspace = first.placement.workspace;
    let layout = scene.layout_mut(workspace).unwrap();
    layout.masters = 2.try_into().unwrap();
    layout.set_mode(Mode::Deck);
    scene.focus(stack.placement).unwrap();
    let narrow = |output| {
        let mut spec = head(output);
        spec.area.size = Size::new(1, 400).unwrap();
        spec
    };
    let clients = |id| {
        let mut client = mapped(id);
        if id == first.placement.window {
            client.limits =
                Limits::new(Size::new(1600, 1).unwrap(), Size::new(1600, 1600).unwrap()).unwrap();
        }
        client
    };
    scene.solve(narrow, clients).unwrap();
    let anchor = scene.control().lifetime(stack).unwrap();
    let Some(Neighbor::Reveal(request)) = scene
        .neighbor(anchor, Direction::Left, narrow(stack.output), |_| true)
        .unwrap()
    else {
        panic!("expected a paintable master");
    };
    assert!(scene.reveal(&request));
    scene.solve(narrow, clients).unwrap();
    assert_eq!(scene.revealed(request), Some(second));
    assert_eq!(scene.control().lifetime(first), None);
    assert_eq!(
        scene
            .control()
            .feedback(first.placement.window)
            .unwrap()
            .size,
        Size::new(1600, 200).unwrap()
    );
}

#[test]
fn an_oversized_tabs_empty_letterbox_cannot_hide_a_paintable_neighbor() {
    let (mut scene, [master, first, wide, last]) = strip();
    let workspace = master.placement.workspace;
    let output = master.output;
    scene.layout_mut(workspace).unwrap().set_mode(Mode::Deck);
    scene.focus(wide.placement).unwrap();
    let clients = |id| {
        let mut client = mapped(id);
        if id == wide.placement.window {
            client.limits =
                Limits::new(Size::new(1600, 1).unwrap(), Size::new(1600, 1600).unwrap()).unwrap();
            client.geometry.as_mut().unwrap().size = Size::new(1600, 1600).unwrap();
        }
        client
    };
    scene.solve(head, clients).unwrap();
    assert!(scene.control().view(wide).is_none());
    assert_eq!(
        scene
            .control()
            .feedback(wide.placement.window)
            .unwrap()
            .size,
        Size::new(1600, 400).unwrap()
    );
    assert_eq!(scene.control().owner(wide.placement.window), None);
    assert_eq!(scene.control().view(first).unwrap().tab, Some((1, 2)));
    let preview = scene
        .preview(output, workspace, head(output), None, clients)
        .unwrap()
        .unwrap();
    assert_eq!(
        preview.iter().map(|v| v.target).collect::<Vec<_>>(),
        [master, first]
    );
    let Some(Neighbor::Reveal(request)) = neighbor(&scene, first, Direction::Down) else {
        panic!("expected the paintable tab after the oversized member");
    };
    assert!(scene.reveal(&request));
    scene.solve(head, clients).unwrap();
    assert_eq!(scene.revealed(request), Some(last));
    assert_eq!(scene.control().view(last).unwrap().tab, Some((2, 2)));
    // A new buffer with the requested aspect ratio makes the same tab
    // reachable again without moving it or displacing the incumbent.
    scene
        .solve(head, |id| {
            let mut client = clients(id);
            if id == wide.placement.window {
                client.geometry.as_mut().unwrap().size = Size::new(1600, 400).unwrap();
            }
            client
        })
        .unwrap();
    assert_eq!(scene.control().view(last).unwrap().tab, Some((3, 3)));
    let Some(Neighbor::Reveal(request)) = neighbor(&scene, last, Direction::Up) else {
        panic!("expected the resized tab");
    };
    assert!(scene.reveal(&request));
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.revealed(request), Some(wide));
}

#[test]
fn a_summoned_scratchpad_does_not_take_a_tab_until_it_returns_to_tiling() {
    let (mut scene, [a, b, c, _]) = strip();
    let workspace = a.placement.workspace;
    let area = head(a.output).area;
    scene.layout_mut(workspace).unwrap().set_mode(Mode::Deck);
    scene.focus(c.placement).unwrap();
    scene.solve(head, mapped).unwrap();
    let owner = scene.control().lifetime(c).unwrap();
    assert!(scene.stash(owner, area, area.size));
    scene.solve(head, mapped).unwrap();
    assert_eq!(
        scene.toggle_scratchpad(workspace, false),
        Some(ScratchChange::Shown(c.placement))
    );
    scene.focus(c.placement).unwrap();
    scene.solve(head, mapped).unwrap();
    let targets: Vec<_> = scene.views(a.output).map(|v| v.target).collect();
    assert_eq!(targets, [a, b, c]);
    assert_eq!(scene.control().view(b).unwrap().tab, Some((1, 2)));
    assert_eq!(scene.control().view(c).unwrap().tab, None);
    let pad = scene.control().lifetime(c).unwrap();
    assert!(scene.stash(pad, area, area.size));
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().view(c).unwrap().tab, Some((2, 3)));
    assert_eq!(scene.control().view(b), None);
}

#[test]
fn a_disconnected_deck_keeps_the_stack_selection_beside_its_master() {
    let (mut scene, [a, b, c, d]) = strip();
    let workspace = a.placement.workspace;
    scene.layout_mut(workspace).unwrap().toggle_mode(Mode::Deck);
    scene.focus(c.placement).unwrap();
    scene.focus(a.placement).unwrap();
    scene.solve(head, mapped).unwrap();
    scene.desktop_mut().disconnect(a.output).unwrap();
    scene.desktop_mut().close(b.placement.window).unwrap();
    let new = scene.desktop_mut().open(workspace).unwrap();
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().lifetime(c), None);
    let (fresh, _) = connect(&mut scene, "panel");
    scene.desktop_mut().activate(fresh, workspace).unwrap();
    scene.solve(head, mapped).unwrap();
    let views: Vec<_> = scene
        .views(fresh)
        .map(|v| (v.target.placement.window, v.tab))
        .collect();
    assert_eq!(
        views,
        [
            (a.placement.window, None),
            (c.placement.window, Some((2, 3)))
        ]
    );
    let layout = scene.layout_mut(workspace).unwrap();
    let plan = layout.solve(head(fresh).area).unwrap();
    assert_eq!(plan.neighbor(c.placement.window, Direction::Up), Some(new));
    assert_eq!(
        plan.neighbor(c.placement.window, Direction::Down),
        Some(d.placement.window)
    );
}
