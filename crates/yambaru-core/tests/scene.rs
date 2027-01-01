#[path = "scene/terminal.rs"]
mod terminal;

use std::num::NonZeroU32;
use std::time::Duration;

use yambaru_core::control::{Change, Click, ColorKey, Grab, Role, Target};
use yambaru_core::geometry::{Point, Rect, Scale, Size};
use yambaru_core::layout::{Center, ColumnEdit, Limits, Mode, Width};
use yambaru_core::presented::{Hit, Surface};
use yambaru_core::scene::{Client, Output, Scene};
use yambaru_core::{OutputId, Placement, SavedOutput, Subscription, WindowId, WorkspaceId};

fn rect(x: i32, width: u32, height: u32) -> Rect {
    Rect {
        origin: Point { x, y: 0 },
        size: Size::new(width, height).unwrap(),
    }
}

fn output(_: OutputId) -> Output {
    Output {
        area: rect(0, 800, 400),
        scale: Scale::new(120).unwrap(),
        color: ColorKey(1),
    }
}

fn mapped(_: WindowId) -> Client {
    Client {
        geometry: Some(rect(0, 400, 400)),
        limits: Limits::default(),
    }
}

fn connect(scene: &mut Scene, name: &str) -> (OutputId, WorkspaceId) {
    let id = scene
        .desktop_mut()
        .connect(SavedOutput::new(name, None))
        .unwrap();
    (id, scene.desktop().active(id).unwrap())
}

fn width(value: u32) -> Width {
    Width::Logical(NonZeroU32::new(value).unwrap())
}

fn slots(scene: &Scene, head: OutputId) -> Vec<(WindowId, Rect)> {
    scene
        .views(head)
        .map(|view| (view.target.placement.window, view.slot))
        .collect()
}

#[test]
fn fitted_pixels_drive_membership_and_grab_loss_not_the_layout_clip() {
    let mut scene = Scene::new(1);
    let (panel, a) = connect(&mut scene, "panel");
    let (dock, b) = connect(&mut scene, "dock");
    let desktop = scene.desktop_mut();
    let shared = desktop.open(a).unwrap();
    let mail = desktop.open(b).unwrap();
    desktop.share(shared, "docs").unwrap();
    desktop.subscribe(b, "docs", Subscription::Saved).unwrap();
    let layout = scene.layout_mut(b).unwrap();
    layout.center = Center::Never;
    layout.set_width(mail, width(780));
    let displays = |id| {
        if id == dock {
            Output {
                scale: Scale::new(180).unwrap(),
                color: ColorKey(2),
                ..output(id)
            }
        } else {
            output(id)
        }
    };
    let mut surface = Surface::new(shared, Duration::from_millis(100));
    let changes = scene.solve(displays, |_| Client::default()).unwrap();
    assert!(changes.is_empty());
    assert_eq!(scene.views(panel).next(), None);
    let first = surface
        .sync(scene.control(), 1, Duration::ZERO)
        .unwrap()
        .unwrap();
    assert_eq!(first.feedback.target.output, panel);
    surface.ack(shared, first.serial).unwrap();
    let commit = surface.commit(shared, 1, rect(5, 40, 400)).unwrap();
    let clients = |window| {
        if window == shared {
            Client {
                geometry: Some(commit.geometry),
                ..Client::default()
            }
        } else {
            mapped(window)
        }
    };
    let changes = scene.solve(displays, clients).unwrap();
    assert!(changes.contains(&Change::Enter(shared, panel)));
    // Only the first 20 units of the 400-wide dock slot are visible. They
    // are entirely in the left bar of the centered portrait document.
    assert!(!changes.contains(&Change::Enter(shared, dock)));
    let preview = Target {
        placement: Placement {
            window: shared,
            workspace: b,
        },
        output: dock,
    };
    assert_eq!(scene.control_mut().press(preview, 1), Click::Reject);
    let hidden = scene.clipped_tiles(b).unwrap();
    assert_eq!(hidden[0].0.target(), preview);
    assert_eq!(hidden[0].1, rect(780, 400, 400));
    scene.layout_mut(b).unwrap().pan(195);
    assert_eq!(
        scene.solve(displays, clients).unwrap(),
        [Change::Enter(shared, dock)]
    );
    assert_eq!(scene.control().role(preview), Some(Role::Preview));
    assert_eq!(scene.views(dock).next_back().unwrap().target, preview);
    let frame = surface.plan(scene.control(), preview).unwrap();
    assert!(surface.submit(scene.control(), &frame));
    assert!(surface.present(frame));
    assert_eq!(surface.hit(scene.control(), preview, 750., 80.), None);
    assert_eq!(
        surface.hit(scene.control(), preview, 775., 80.),
        Some(Hit::Preview)
    );
    assert_eq!(scene.control_mut().press(preview, 1), Click::Consume);
    let request = surface
        .sync(scene.control(), 2, Duration::ZERO)
        .unwrap()
        .unwrap();
    assert_eq!(request.feedback.scale.units(), 180);
    assert_eq!(request.feedback.color, ColorKey(2));
    let id = scene
        .control_mut()
        .begin_grab(preview, Grab::Pointer)
        .unwrap();
    scene.layout_mut(b).unwrap().pan(-195);
    assert_eq!(
        scene.solve(displays, clients).unwrap(),
        [Change::Cancelled(id), Change::Leave(shared, dock)]
    );
    assert_eq!(scene.control().owner(shared), Some(first.feedback.target));
    assert_eq!(scene.control_mut().release(1), Click::Consume);
}

#[test]
fn suppression_preserves_order_and_width_but_a_retired_membership_does_not() {
    let mut scene = Scene::new(2);
    let (_, a) = connect(&mut scene, "panel");
    let (head, b) = connect(&mut scene, "dock");
    let desktop = scene.desktop_mut();
    let shared = desktop.open(a).unwrap();
    let local = desktop.open(b).unwrap();
    desktop.share(shared, "docs").unwrap();
    desktop.subscribe(b, "docs", Subscription::Saved).unwrap();
    let placement = Placement {
        window: shared,
        workspace: b,
    };
    let layout = scene.layout_mut(b).unwrap();
    layout.swap_groups(shared, local);
    layout.set_width(shared, width(247));
    scene.desktop_mut().hide(placement).unwrap();
    scene.solve(output, mapped).unwrap();
    assert_eq!(slots(&scene, head), [(local, rect(0, 400, 400))]);
    scene.desktop_mut().set_minimized(shared, true).unwrap();
    scene.desktop_mut().unhide(placement).unwrap();
    scene.solve(output, mapped).unwrap();
    assert_eq!(scene.control().owner(shared), None);
    scene.desktop_mut().set_minimized(shared, false).unwrap();
    scene.solve(output, mapped).unwrap();
    assert_eq!(
        slots(&scene, head),
        [(shared, rect(0, 247, 400)), (local, rect(247, 400, 400))]
    );
    // Forget a tag while the destination is inactive; re-adding it must
    // create a fresh placement in both orders, not revive the old preset.
    let tail = *scene.desktop().list(head).unwrap().last().unwrap();
    scene.desktop_mut().activate(head, tail).unwrap();
    scene.desktop_mut().unshare(shared, "docs").unwrap();
    scene.solve(output, mapped).unwrap();
    scene.desktop_mut().share(shared, "docs").unwrap();
    scene.desktop_mut().activate(head, b).unwrap();
    scene.solve(output, mapped).unwrap();
    assert_eq!(
        slots(&scene, head),
        [(local, rect(0, 400, 400)), (shared, rect(400, 400, 400))]
    );
}

#[test]
fn the_last_reason_retires_a_layout_even_between_solves() {
    let mut scene = Scene::new(5);
    let (_, a) = connect(&mut scene, "panel");
    let (head, b) = connect(&mut scene, "dock");
    let desktop = scene.desktop_mut();
    let shared = desktop.open(a).unwrap();
    let local = desktop.open(b).unwrap();
    for name in ["docs", "work"] {
        desktop.share(shared, name).unwrap();
        desktop.subscribe(b, name, Subscription::Saved).unwrap();
    }
    let layout = scene.layout_mut(b).unwrap();
    layout.swap_groups(shared, local);
    layout.set_width(shared, width(247));
    scene.solve(output, mapped).unwrap();
    scene.desktop_mut().unshare(shared, "docs").unwrap();
    scene.desktop_mut().share(shared, "docs").unwrap();
    scene.solve(output, mapped).unwrap();
    assert_eq!(
        slots(&scene, head),
        [(shared, rect(0, 247, 400)), (local, rect(247, 400, 400))]
    );
    let desktop = scene.desktop_mut();
    desktop.unsubscribe(b, "work").unwrap();
    desktop.unshare(shared, "docs").unwrap();
    assert!(!desktop.is_member(Placement {
        window: shared,
        workspace: b
    }));
    desktop.share(shared, "docs").unwrap();
    scene.solve(output, mapped).unwrap();
    assert_eq!(
        slots(&scene, head),
        [(local, rect(0, 400, 400)), (shared, rect(400, 400, 400))]
    );
}

#[test]
fn a_crushed_row_cannot_reappear_as_a_departing_tile() {
    let mut scene = Scene::new(1);
    let (_, workspace) = connect(&mut scene, "panel");
    let first = scene.desktop_mut().open(workspace).unwrap();
    let second = scene.desktop_mut().open(workspace).unwrap();
    scene.solve(output, mapped).unwrap();
    let target = scene.control().owner(second).unwrap();
    let from = scene.control().lifetime(target).unwrap();
    assert!(scene.edit_column(from, ColumnEdit::StackLeft, |_| true));
    scene.desktop_mut().open(workspace).unwrap();
    scene.desktop_mut().open(workspace).unwrap();
    scene.solve(output, mapped).unwrap();
    // New columns can be inserted next to the focus. Pan all the way
    // right, rather than centering the most recently opened one.
    let layout = scene.layout_mut(workspace).unwrap();
    layout.pan(i32::MAX);
    layout.gaps.outer = 5;
    layout.reserved.top = 20;
    scene
        .solve(
            |id| Output {
                area: rect(0, 810, 130),
                ..output(id)
            },
            |id| Client {
                limits: Limits::new(Size::new(1, 80).unwrap(), Size::new(800, 400).unwrap())
                    .unwrap(),
                ..mapped(id)
            },
        )
        .unwrap();
    for (window, y) in [(first, 25), (second, 75)] {
        let crop = scene
            .strip_viewport(Target {
                placement: Placement { window, workspace },
                ..target
            })
            .unwrap();
        assert_eq!(crop.origin, Point { x: 5, y });
        assert_eq!(crop.size, Size::new(800, 50).unwrap());
    }
    let layout = scene.layout_mut(workspace).unwrap();
    layout.gaps.outer = 0;
    layout.reserved.top = 0;
    layout.pan(i32::MAX);
    scene
        .solve(
            |id| Output {
                area: rect(0, 800, 1),
                ..output(id)
            },
            mapped,
        )
        .unwrap();

    let hidden = scene.clipped_tiles(workspace).unwrap();
    let stack = hidden.iter().filter(|(member, _)| {
        let id = member.target().placement.window;
        id == first || id == second
    });
    assert_eq!(
        stack.count(),
        1,
        "only one row owns the single available pixel"
    );
}

#[test]
fn overflow_on_another_output_also_withdraws_offscreen_geometry() {
    let mut scene = Scene::new(1);
    let (first, a) = connect(&mut scene, "panel");
    let (second, b) = connect(&mut scene, "dock");
    for _ in 0..4 {
        scene.desktop_mut().open(a).unwrap();
        scene.desktop_mut().open(b).unwrap();
    }
    scene.solve(output, mapped).unwrap();
    assert!(scene.clipped_tiles(a).is_some() && scene.clipped_tiles(b).is_some());
    for failing in [first, second] {
        scene
            .solve(
                |id| {
                    let mut head = output(id);
                    if id == failing {
                        head.area = rect(i32::MAX, 200, 300);
                    }
                    head
                },
                mapped,
            )
            .unwrap_err();
        assert!(scene.clipped_tiles(a).is_none() && scene.clipped_tiles(b).is_none());
        scene.solve(output, mapped).unwrap();
    }
}

#[test]
fn overflow_withdraws_the_whole_scene_after_unplug_before_any_retry() {
    let mut scene = Scene::new(6);
    let (panel, _) = connect(&mut scene, "panel");
    let (dock, b) = connect(&mut scene, "dock");
    let first = scene.desktop_mut().open(b).unwrap();
    let second = scene.desktop_mut().open(b).unwrap();
    scene.layout_mut(b).unwrap().center = Center::Never;
    scene.solve(output, mapped).unwrap();
    let target = scene.control().owner(first).unwrap();
    let grab = scene
        .control_mut()
        .begin_grab(target, Grab::Pointer)
        .unwrap();
    scene.desktop_mut().disconnect(dock).unwrap();
    scene.desktop_mut().activate(panel, b).unwrap();
    let error = scene
        .solve(
            |id| Output {
                area: rect(i32::MAX, 200, 300),
                ..output(id)
            },
            mapped,
        )
        .unwrap_err();
    assert_eq!(
        error.changes,
        [
            Change::Cancelled(grab),
            Change::Leave(first, dock),
            Change::Leave(second, dock)
        ]
    );
    assert_eq!(scene.views(dock).next(), None);
    assert_eq!(scene.views(panel).next(), None);
    assert_eq!(scene.control_mut().press(target, 1), Click::Reject);
    assert_eq!(scene.control_mut().end_grab(grab), None);
    assert_eq!(
        scene.solve(output, mapped).unwrap(),
        [Change::Enter(first, panel), Change::Enter(second, panel)]
    );
}

#[test]
fn disconnected_workspaces_retain_layout_but_not_discarded_tail_or_closed_tiles() {
    let mut scene = Scene::new(3);
    let (panel, _) = connect(&mut scene, "panel");
    let (dock, b) = connect(&mut scene, "dock");
    let keep = scene.desktop_mut().open(b).unwrap();
    let close = scene.desktop_mut().open(b).unwrap();
    let tail = *scene.desktop().list(dock).unwrap().last().unwrap();
    scene.layout_mut(tail).unwrap().set_mode(Mode::Master);
    let layout = scene.layout_mut(b).unwrap();
    layout.set_width(keep, width(263));
    layout.set_mode(Mode::Master);
    scene.solve(output, mapped).unwrap();
    scene.desktop_mut().disconnect(dock).unwrap();
    scene.solve(output, mapped).unwrap();
    assert!(scene.layout_mut(tail).is_none());
    scene.desktop_mut().disconnect(panel).unwrap();
    scene.desktop_mut().close(close).unwrap();
    let new = scene.desktop_mut().open(b).unwrap();
    scene
        .solve(|_| panic!("no head"), |_| panic!("no target"))
        .unwrap();
    assert_eq!(scene.control().feedback(keep), None);
    assert_eq!(scene.layout(b).unwrap().mode(), Mode::Master);
    let (fresh, _) = connect(&mut scene, "dock");
    scene.desktop_mut().activate(fresh, b).unwrap();
    scene.solve(output, mapped).unwrap();
    assert_eq!(
        slots(&scene, fresh),
        [(keep, rect(0, 400, 400)), (new, rect(400, 400, 400))]
    );
    scene.layout_mut(b).unwrap().set_mode(Mode::Scroll);
    scene.solve(output, mapped).unwrap();
    assert_eq!(
        slots(&scene, fresh),
        [(keep, rect(0, 263, 400)), (new, rect(263, 400, 400))]
    );
    assert_eq!(scene.views(dock).next(), None);
}

#[test]
fn waking_applies_pending_pan_and_refocus_reveals_the_constrained_slot() {
    let mut scene = Scene::new(4);
    let (head, workspace) = connect(&mut scene, "panel");
    let left = scene.desktop_mut().open(workspace).unwrap();
    let middle = scene.desktop_mut().open(workspace).unwrap();
    let right = scene.desktop_mut().open(workspace).unwrap();
    scene.layout_mut(workspace).unwrap().center = Center::Never;
    scene.solve(output, mapped).unwrap();
    scene.desktop_mut().set_sleeping(true);
    scene.layout_mut(workspace).unwrap().pan(400);
    scene.solve(|_| panic!("asleep"), mapped).unwrap();
    assert_eq!(scene.views(head).next(), None);
    scene.desktop_mut().set_sleeping(false);
    scene.solve(output, mapped).unwrap();
    assert_eq!(
        slots(&scene, head),
        [(middle, rect(0, 400, 400)), (right, rect(400, 400, 400))]
    );
    scene
        .focus(Placement {
            window: left,
            workspace,
        })
        .unwrap();
    let fixed = Size::new(261, 301).unwrap();
    scene
        .solve(output, |id| {
            if id == left {
                Client {
                    limits: Limits::new(fixed, fixed).unwrap(),
                    ..mapped(id)
                }
            } else {
                mapped(id)
            }
        })
        .unwrap();
    assert_eq!(scene.desktop().focused(workspace), Some(left));
    assert_eq!(scene.control().feedback(left).unwrap().size, fixed);
    assert_eq!(scene.views(head).next().unwrap().slot.origin.x, 0);
}
