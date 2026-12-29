use std::num::NonZeroU32;
use std::time::Duration;

use yambaru_core::control::{ColorKey, Role, View};
use yambaru_core::geometry::{Point, Rect, Scale, Size};
use yambaru_core::layout::{Center, CoordinateOverflow, Limits, Mode, Width};
use yambaru_core::presented::Surface;
use yambaru_core::scene::{Client, Output, Scene};
use yambaru_core::{OutputId, Placement, SavedOutput, Subscription, WindowId, WorkspaceId};

fn rect(x: i32, width: u32, height: u32) -> Rect {
    Rect {
        origin: Point { x, y: -20 },
        size: Size::new(width, height).unwrap(),
    }
}

fn output(_: OutputId) -> Output {
    Output {
        area: rect(-100, 600, 300),
        scale: Scale::new(180).unwrap(),
        color: ColorKey(7),
    }
}

fn mapped(_: WindowId) -> Client {
    Client {
        geometry: Some(rect(15, 300, 300)),
        ..Client::default()
    }
}

fn setup() -> (Scene, OutputId, WorkspaceId) {
    let mut scene = Scene::new(9);
    let id = scene
        .desktop_mut()
        .connect(SavedOutput::new("panel", None))
        .unwrap();
    let workspace = scene.desktop().active(id).unwrap();
    (scene, id, workspace)
}

fn preview(scene: &Scene, id: OutputId, workspace: WorkspaceId, pan: i32) -> Vec<View> {
    scene
        .preview(id, workspace, output(id), Some(pan), mapped)
        .unwrap()
        .unwrap()
}

#[test]
fn cumulative_pan_can_reverse_after_either_clamp_without_changing_the_anchor() {
    let (mut scene, id, home) = setup();
    let a = scene.desktop_mut().open(home).unwrap();
    let b = scene.desktop_mut().open(home).unwrap();
    let c = scene.desktop_mut().open(home).unwrap();
    scene.layout_mut(home).unwrap().pan(75);
    scene.solve(output, mapped).unwrap();
    let before: Vec<_> = scene.views(id).collect();
    assert_eq!(before[0].slot.origin.x, -175);
    let owner = scene.control().owner(a).unwrap();
    let lifetime = scene.control().lifetime(owner).unwrap();
    let right = preview(&scene, id, home, i32::MAX);
    assert_eq!(right[0].target.placement.window, b);
    assert_eq!(right[1].target.placement.window, c);
    assert_eq!(right[1].clip.right(), output(id).area.right());
    let left = preview(&scene, id, home, i32::MIN);
    assert_eq!(left[0].slot.origin.x, -100);
    assert_eq!(preview(&scene, id, home, 25)[0].slot.origin.x, -200);
    assert_eq!(preview(&scene, id, home, 0), before);
    assert_eq!(scene.views(id).collect::<Vec<_>>(), before);
    assert_eq!(scene.control().lifetime(owner), Some(lifetime));
    assert_eq!(scene.control().role(owner), Some(Role::Owner));
    assert!(scene.solve(output, mapped).unwrap().is_empty());
    assert_eq!(scene.views(id).collect::<Vec<_>>(), before);

    // A pending ordinary pan is included, but never consumed by the preview.
    scene.layout_mut(home).unwrap().pan(40);
    let pending = preview(&scene, id, home, 0);
    assert_eq!(pending[0].slot.origin.x, -215);
    let confirmed = preview(&scene, id, home, 15);
    scene.solve(output, mapped).unwrap();
    assert_eq!(scene.views(id).collect::<Vec<_>>(), pending);
    scene.layout_mut(home).unwrap().pan(15);
    scene.solve(output, mapped).unwrap();
    assert_eq!(scene.views(id).collect::<Vec<_>>(), confirmed);
}

#[test]
fn centered_endpoints_move_from_the_visible_position_and_settle_at_preview() {
    let (mut scene, id, home) = setup();
    let first = scene.desktop_mut().open(home).unwrap();
    scene.desktop_mut().open(home).unwrap();
    let last = scene.desktop_mut().open(home).unwrap();
    scene.solve(output, mapped).unwrap();

    for (window, inward) in [(first, 20), (last, -20)] {
        if window == last {
            scene
                .focus(Placement {
                    window,
                    workspace: home,
                })
                .unwrap();
            scene.solve(output, mapped).unwrap();
        }
        let canonical: Vec<_> = scene.views(id).collect();
        let x = |views: &[View]| {
            views
                .iter()
                .find(|v| v.target.placement.window == window)
                .unwrap()
                .slot
                .origin
                .x
        };
        assert_eq!(x(&canonical), 50);
        assert_eq!(preview(&scene, id, home, -inward), canonical);
        let moved = preview(&scene, id, home, inward);
        assert_eq!(x(&moved), 50 - inward);
        assert_eq!(preview(&scene, id, home, 0), canonical);
        scene.layout_mut(home).unwrap().pan(inward);
        scene.solve(output, mapped).unwrap();
        assert_eq!(scene.views(id).collect::<Vec<_>>(), moved);
        let next = scene.desktop().list(id).unwrap()[1];
        scene.desktop_mut().activate(id, next).unwrap();
        scene.solve(output, mapped).unwrap();
        assert_eq!(preview(&scene, id, home, 0), moved);
        scene.desktop_mut().activate(id, home).unwrap();
        scene.solve(output, mapped).unwrap();
        assert_eq!(scene.views(id).collect::<Vec<_>>(), moved);
        assert_eq!(
            preview(&scene, id, home, inward)[0].slot.origin.x,
            moved[0].slot.origin.x - inward
        );
    }
}

#[test]
fn adjacent_shared_content_uses_local_limits_without_authority_or_configures() {
    let (mut scene, id, home) = setup();
    let desktop = scene.desktop_mut();
    let shared = desktop.open(home).unwrap();
    let other = desktop.list(id).unwrap()[1];
    let local = desktop.open(other).unwrap();
    desktop.share(shared, "paper").unwrap();
    desktop
        .subscribe(other, "paper", Subscription::Saved)
        .unwrap();
    scene
        .focus(Placement {
            window: shared,
            workspace: home,
        })
        .unwrap();
    scene.layout_mut(other).unwrap().set_mode(Mode::Master);
    let mut surface = Surface::new(shared, Duration::from_millis(200));
    scene.solve(output, |_| Client::default()).unwrap();
    let request = surface
        .sync(scene.control(), 1, Duration::ZERO)
        .unwrap()
        .unwrap();
    surface.ack(shared, request.serial).unwrap();
    let commit = surface.commit(shared, 1, rect(10, 240, 300)).unwrap();
    let client = |window| {
        if window == shared {
            Client {
                geometry: Some(commit.geometry),
                ..Client::default()
            }
        } else {
            let fixed = Size::new(420, 300).unwrap();
            Client {
                limits: Limits::new(fixed, fixed).unwrap(),
                ..mapped(window)
            }
        }
    };
    scene.solve(output, client).unwrap();
    let original = scene.views(id).next().unwrap();
    let paint = |pan| {
        scene
            .preview(id, other, output(id), pan, client)
            .unwrap()
            .unwrap()
    };
    let adjacent = paint(None);
    assert_eq!(paint(Some(i32::MAX)), adjacent);
    assert_eq!(adjacent[0].target.placement.window, local);
    assert_eq!(adjacent[0].slot, rect(-100, 420, 300));
    assert_eq!(adjacent[1].slot, rect(320, 180, 300));
    assert_eq!(
        adjacent[1].target.placement,
        Placement {
            window: shared,
            workspace: other
        }
    );
    assert_eq!(scene.control().role(adjacent[1].target), None);
    assert_eq!(scene.control().feedback(local), None);
    assert_eq!(scene.control().owner(shared), Some(original.target));
    assert_eq!(scene.control().feedback(shared), Some(request.feedback));
    assert_eq!(scene.desktop().focused(home), Some(shared));
    assert_eq!(scene.desktop().active(id), Some(home));
    assert_eq!(scene.desktop().home(shared), Some(home));
    assert_eq!(
        surface.sync(scene.control(), 2, Duration::ZERO).unwrap(),
        None
    );
    assert_eq!(scene.views(id).collect::<Vec<_>>(), [original]);
    scene.desktop_mut().activate(id, other).unwrap();
    scene.solve(output, client).unwrap();
    assert_eq!(scene.views(id).collect::<Vec<_>>(), adjacent);
}

#[test]
fn empty_hidden_provisional_and_letterboxed_slots_publish_no_passive_pixels() {
    let (mut scene, id, home) = setup();
    let first = scene.desktop_mut().open(home).unwrap();
    let narrow = scene.desktop_mut().open(home).unwrap();
    let tail = scene.desktop().list(id).unwrap()[1];
    let layout = scene.layout_mut(home).unwrap();
    layout.center = Center::Never;
    layout.set_width(first, Width::Logical(NonZeroU32::new(580).unwrap()));
    let clients = |window| {
        if window == first {
            Client::default()
        } else {
            Client {
                geometry: Some(rect(0, 20, 300)),
                ..Client::default()
            }
        }
    };
    scene.solve(output, clients).unwrap();
    assert_eq!(
        scene
            .preview(id, tail, output(id), None, |_| panic!("empty tail"))
            .unwrap(),
        Some(vec![])
    );
    assert_eq!(
        scene.preview(id, home, output(id), None, clients).unwrap(),
        Some(vec![])
    );
    let reveal = scene
        .preview(id, home, output(id), Some(150), clients)
        .unwrap()
        .unwrap();
    assert_eq!(reveal[0].target.placement.window, narrow);
    assert_eq!(reveal[0].clip, rect(330, 170, 300));
    scene
        .desktop_mut()
        .hide(Placement {
            window: first,
            workspace: home,
        })
        .unwrap();
    let only = scene
        .preview(id, home, output(id), None, |window| {
            assert_eq!(window, narrow);
            mapped(window)
        })
        .unwrap()
        .unwrap();
    assert_eq!(only[0].slot, rect(-100, 300, 300));
    scene.desktop_mut().set_minimized(narrow, true).unwrap();
    assert!(preview(&scene, id, home, 0).is_empty());
    scene.desktop_mut().set_minimized(narrow, false).unwrap();
    scene.layout_mut(home).unwrap().set_mode(Mode::Master);
    let whole = preview(&scene, id, home, i32::MAX);
    assert_eq!(whole[0].slot, output(id).area);
}

#[test]
fn oversized_clips_overflow_and_generation_loss_are_not_partial_publications() {
    let (mut scene, id, home) = setup();
    let first = scene.desktop_mut().open(home).unwrap();
    scene.desktop_mut().open(home).unwrap();
    scene.solve(output, mapped).unwrap();
    let before: Vec<_> = scene.views(id).collect();
    let enlarged = |window| {
        let size = Size::new(1100, 900).unwrap();
        Client {
            limits: Limits::new(size, size).unwrap(),
            ..mapped(window)
        }
    };
    let oversized = scene
        .preview(id, home, output(id), None, enlarged)
        .unwrap()
        .unwrap();
    assert_eq!(oversized[0].slot.size, Size::new(1100, 900).unwrap());
    assert_eq!(oversized[0].clip, output(id).area);
    let extreme = Output {
        area: rect(i32::MAX, 600, 300),
        ..output(id)
    };
    assert_eq!(
        scene.preview(id, home, extreme, None, mapped),
        Err(CoordinateOverflow)
    );
    assert_eq!(scene.control().owner(first), Some(before[0].target));
    assert_eq!(scene.views(id).collect::<Vec<_>>(), before);
    scene.solve(output, mapped).unwrap();
    assert_eq!(scene.views(id).collect::<Vec<_>>(), before);

    let desktop = scene.desktop_mut();
    desktop.disconnect(id).unwrap();
    let replacement = desktop.connect(SavedOutput::new("panel", None)).unwrap();
    assert_ne!(replacement, id);
    assert_eq!(
        scene
            .preview(id, home, output(id), None, |_| panic!("retired output"))
            .unwrap(),
        None
    );
    scene.desktop_mut().open(home).unwrap();
    assert_eq!(
        scene
            .preview(replacement, home, output(replacement), None, mapped)
            .unwrap(),
        None
    );
    scene.solve(output, mapped).unwrap();
    assert_eq!(
        preview(&scene, replacement, home, 0),
        scene.views(replacement).collect::<Vec<_>>()
    );
}
