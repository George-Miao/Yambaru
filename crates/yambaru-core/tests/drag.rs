use std::num::NonZeroU32;
use std::time::Duration;

use yambaru_core::control::{ColorKey, Grab, GrabId, Transfer, View};
use yambaru_core::drag::{Action, Drag, Head, Hit, Indicator, Kind, Sample, Tile};
use yambaru_core::geometry::{Point, Rect, Scale, Size};
use yambaru_core::layout::{Center, Direction, Expansion, Limits, Mode, Target, Width};
use yambaru_core::presented::{Fit, Surface};
use yambaru_core::scene::{Client, Output, Scene, ScratchChange};
use yambaru_core::{OutputId, Placement, SavedOutput, Subscription, WindowId, WorkspaceId};

#[path = "drag/edge.rs"]
mod edge;

fn rect(x: i32, y: i32, w: u32, h: u32) -> Rect {
    Rect {
        origin: Point { x, y },
        size: Size::new(w, h).unwrap(),
    }
}

fn client(_: WindowId) -> Client {
    Client {
        geometry: Some(rect(4, -2, 300, 300)),
        ..Client::default()
    }
}

#[derive(Clone, Copy)]
struct Display {
    id: OutputId,
    space: WorkspaceId,
    head: Output,
}

impl Display {
    fn connect(scene: &mut Scene, name: &str, x: i32, units: u32) -> Self {
        let id = scene
            .desktop_mut()
            .connect(SavedOutput::new(name, None))
            .unwrap();
        let space = scene.desktop().active(id).unwrap();
        let head = Output {
            area: rect(x, -100, 600, 300),
            scale: Scale::new(units).unwrap(),
            color: ColorKey(0),
        };
        Self { id, space, head }
    }

    fn placement(self, window: WindowId) -> Placement {
        Placement {
            window,
            workspace: self.space,
        }
    }

    fn stamp(self, scene: &Scene) -> Head {
        Head::new(scene, self.id, self.head).unwrap()
    }

    fn view(self, scene: &Scene, window: WindowId) -> View {
        scene
            .views(self.id)
            .find(|v| v.target.placement.window == window)
            .unwrap()
    }

    fn tile(self, scene: &Scene, window: WindowId) -> Tile {
        present(
            scene,
            self.view(scene, window),
            client(window).geometry.unwrap(),
        )
    }
}

fn present(scene: &Scene, view: View, geometry: Rect) -> Tile {
    let window = view.target.placement.window;
    let mut surface = Surface::new(window, Duration::from_millis(16));
    let control = scene.control();
    surface.sync(control, 1, Duration::ZERO).unwrap().unwrap();
    surface.ack(window, 1).unwrap();
    surface.commit(window, 1, geometry).unwrap();
    let frame = surface.plan(control, view.target).unwrap();
    let tile = Tile::new(scene, view, &frame).unwrap();
    assert!(surface.submit(control, &frame));
    assert!(surface.present(frame));
    assert_eq!(surface.displayed(view.target.output), Some(&frame));
    tile
}

fn setup() -> (Scene, Display, Display, WindowId) {
    let mut scene = Scene::new(52);
    let left = Display::connect(&mut scene, "left", -600, 120);
    let right = Display::connect(&mut scene, "right", 0, 180);
    let window = scene.desktop_mut().open(left.space).unwrap();
    (scene, left, right, window)
}

fn solve(scene: &mut Scene, a: Display, b: Display) {
    scene
        .solve(|id| if id == a.id { a.head } else { b.head }, client)
        .unwrap();
}

fn sample<'a>(head: &'a Head, hit: Hit<'a>, x: f64, ms: u64) -> Sample<'a> {
    Sample {
        at: Duration::from_millis(ms),
        x,
        y: 50.,
        head,
        hit,
    }
}

fn grab(scene: &mut Scene, window: WindowId) -> GrabId {
    let target = scene.control().owner(window).unwrap();
    scene.control_mut().begin_grab(target, Grab::Drag).unwrap()
}

fn start(scene: &mut Scene, display: Display, window: WindowId, kind: Kind) -> Drag {
    let view = display.view(scene, window);
    let x = f64::from(view.clip.origin.x) + f64::from(view.clip.size.width()) / 2.;
    let tile = display.tile(scene, window);
    let id = grab(scene, window);
    Drag::begin(
        scene,
        id,
        kind,
        sample(&display.stamp(scene), Hit::Window(&tile), x, 0),
    )
    .unwrap()
}

#[test]
fn a_sibling_commit_retires_a_stationary_split_guide_before_the_next_motion() {
    let (mut scene, a, b, first) = setup();
    let pressed = scene.desktop_mut().open(a.space).unwrap();
    let below = scene.desktop_mut().open(a.space).unwrap();
    scene.layout_mut(a.space).unwrap().set_mode(Mode::Split);
    solve(&mut scene, a, b);
    let head = a.stamp(&scene);
    let tile = a.tile(&scene, pressed);
    let grab = grab(&mut scene, pressed);
    // Press just inside the fitted square, not the left letterbox.
    let start = Sample {
        y: -95.,
        ..sample(&head, Hit::Window(&tile), -213., 0)
    };
    let mut drag = Drag::begin(&scene, grab, Kind::Resize, start).unwrap();
    let moved = Sample {
        x: -163.,
        at: Duration::from_millis(5),
        ..start
    };
    assert_eq!(
        drag.update(&scene, moved).unwrap().guides[0],
        Some(rect(-250, -100, 3, 300))
    );
    assert!(drag.current(&scene));
    scene
        .solve(
            |id| if id == a.id { a.head } else { b.head },
            |id| {
                let mut app = client(id);
                if id == below {
                    app.limits =
                        Limits::new(Size::new(1, 200).unwrap(), Size::new(1000, 1000).unwrap())
                            .unwrap();
                }
                app
            },
        )
        .unwrap();
    assert_eq!(scene.control().grab(), Some(grab));
    assert!(!drag.current(&scene));
    assert_eq!(drag.finish(&mut scene, moved), None);
    assert_eq!(a.view(&scene, first).slot, rect(-600, -100, 300, 300));
}

#[test]
fn split_drag_can_reverse_after_the_pressed_leaf_loses_its_last_pixel() {
    let (mut scene, mut a, b, left) = setup();
    a.head.area = rect(-640, -100, 640, 300);
    let right = scene.desktop_mut().open(a.space).unwrap();
    let middle = scene.desktop_mut().open(a.space).unwrap();
    let layout = scene.layout_mut(a.space).unwrap();
    layout.set_mode(Mode::Split);
    assert!(layout.place(
        middle,
        Target {
            window: left,
            direction: Direction::Right
        }
    ));
    scene.focus(a.placement(left)).unwrap();
    let clients = |id| {
        let mut app = client(id);
        if id == right {
            app.limits =
                Limits::new(Size::new(639, 1).unwrap(), Size::new(1000, 1000).unwrap()).unwrap();
        }
        app
    };
    let output = |id| if id == a.id { a.head } else { b.head };
    scene.solve(output, clients).unwrap();
    let head = a.stamp(&scene);
    let tile = a.tile(&scene, middle);
    let grab = grab(&mut scene, middle);
    let mut drag = Drag::begin(
        &scene,
        grab,
        Kind::Resize,
        sample(&head, Hit::Window(&tile), -321., 0),
    )
    .unwrap();
    let tiny = drag
        .update(&scene, sample(&head, Hit::Background, -640., 5))
        .unwrap();
    assert_eq!(tiny.guides, [Some(rect(-640, -100, 1, 300)), None]);
    let next = sample(&head, Hit::Background, -381., 10);
    let back = drag.update(&scene, next).unwrap();
    assert_eq!(back.guides, [Some(rect(-383, -100, 3, 300)), None]);
    assert_eq!(a.view(&scene, middle).slot, rect(-480, -100, 160, 300));
    assert_eq!(
        drag.finish(&mut scene, next),
        Some(Action::Resized(a.placement(middle)))
    );
    scene.control_mut().end_grab(grab);
    scene.solve(output, clients).unwrap();
    assert_eq!(a.view(&scene, middle).slot, rect(-510, -100, 130, 300));
    assert_eq!(a.view(&scene, right).clip, rect(-380, -100, 380, 300));
}

#[test]
fn direct_mixed_scale_release_moves_once_and_keeps_matching_placements() {
    let (mut scene, a, b, w) = setup();
    let host = scene.desktop_mut().open(b.space).unwrap();
    for display in [a, b] {
        scene
            .desktop_mut()
            .subscribe(display.space, "docs", Subscription::Saved)
            .unwrap();
    }
    scene.desktop_mut().share(w, "docs").unwrap();
    solve(&mut scene, a, b);
    let drag = start(&mut scene, a, w, Kind::Move);
    let id = scene.control().grab().unwrap();
    let head = b.stamp(&scene);
    let tile = b.tile(&scene, host);
    let release = sample(&head, Hit::Window(&tile), 17.75, 12);
    assert_eq!(
        drag.finish(&mut scene, release),
        Some(Action::Moved(b.placement(w)))
    );
    assert_eq!(scene.control().grab(), Some(id));
    assert_eq!(scene.desktop().home(w), Some(b.space));
    assert!(scene.desktop().members(b.space).eq([host, w]));
    assert!(scene.desktop().members(a.space).eq([w]));
    scene.control_mut().end_grab(id);
    solve(&mut scene, a, b);
    assert_eq!(b.view(&scene, w).slot.origin.x, 0);
    assert_eq!(b.view(&scene, host).slot.origin.x, 300);
    assert_eq!(scene.control().owner(w).unwrap().placement, a.placement(w));
    scene.layout_mut(b.space).unwrap().set_mode(Mode::Master);
    solve(&mut scene, a, b);
    assert_eq!(b.view(&scene, host).slot.origin.x, 0);
}

#[test]
fn preview_never_initiates_and_local_reorder_of_a_reference_preserves_home() {
    let (mut scene, a, b, w) = setup();
    let anchor = scene.desktop_mut().open(b.space).unwrap();
    scene
        .desktop_mut()
        .subscribe(b.space, "docs", Subscription::Temporary)
        .unwrap();
    scene.desktop_mut().share(w, "docs").unwrap();
    solve(&mut scene, a, b);
    let head = b.stamp(&scene);
    let passive = b.tile(&scene, w);
    let target = b.view(&scene, w).target;
    assert_eq!(scene.control_mut().keyboard(target), Transfer::Applied);
    let id = grab(&mut scene, w);
    assert!(
        Drag::begin(
            &scene,
            id,
            Kind::Move,
            sample(&head, Hit::Window(&passive), 450., 0)
        )
        .is_none()
    );
    scene.control_mut().end_grab(id);
    let mut drag = start(&mut scene, b, w, Kind::Move);
    let tile = b.tile(&scene, anchor);
    let hit = sample(&head, Hit::Window(&tile), 30., 8);
    let preview = drag.update(&scene, hit).unwrap();
    assert_eq!(preview.guides[0], Some(rect(0, -100, 3, 300)));
    assert_eq!(b.view(&scene, w).slot.origin.x, 300);
    assert_eq!(
        drag.finish(&mut scene, hit),
        Some(Action::Moved(b.placement(w)))
    );
    solve(&mut scene, a, b);
    assert_eq!(scene.desktop().home(w), Some(a.space));
    assert_eq!(b.view(&scene, w).slot.origin.x, 0);
}

#[test]
fn inactive_indicator_consumes_one_empty_tail_without_activation() {
    let (mut scene, a, b, w) = setup();
    let host = scene.desktop_mut().open(b.space).unwrap();
    solve(&mut scene, a, b);
    let mut drag = start(&mut scene, a, w, Kind::Move);
    let head = b.stamp(&scene);
    let gap = sample(&head, Hit::Background, 450., 6);
    assert!(!drag.update(&scene, gap).unwrap().valid);
    let tail = scene.desktop().list(b.id).unwrap()[1];
    let bounds = rect(405, 35, 85, 30);
    let indicator = Indicator::new(&scene, b.id, tail, bounds, None).unwrap();
    let release = sample(&head, Hit::Indicator(&indicator), 450., 9);
    let preview = drag.update(&scene, release).unwrap();
    assert_eq!(preview.guides[0], Some(bounds));
    assert_eq!(preview.ghost.unwrap().origin.x, 300);
    assert_eq!(scene.desktop().home(w), Some(a.space));
    assert_eq!(
        drag.finish(&mut scene, release),
        Some(Action::Moved(Placement {
            window: w,
            workspace: tail
        }))
    );
    assert_eq!(scene.desktop().active(b.id), Some(b.space));
    assert_eq!(scene.desktop().focused(b.space), Some(host));
    assert_eq!(scene.desktop().home(w), Some(tail));
    let list = scene.desktop().list(b.id).unwrap();
    assert_eq!(list.len(), 3);
    assert_eq!(scene.desktop().members(list[2]).next(), None);
}

#[test]
fn ambiguous_share_requires_an_explicit_live_tag_and_does_not_reorder() {
    let (mut scene, a, b, w) = setup();
    let anchor = scene.desktop_mut().open(b.space).unwrap();
    for name in ["code", "docs"] {
        scene
            .desktop_mut()
            .subscribe(b.space, name, Subscription::Saved)
            .unwrap();
    }
    solve(&mut scene, a, b);
    for _ in 0..2 {
        let mut drag = start(&mut scene, a, w, Kind::Share);
        let head = b.stamp(&scene);
        let tile = b.tile(&scene, anchor);
        assert!(
            !drag
                .update(&scene, sample(&head, Hit::Window(&tile), 20., 5))
                .unwrap()
                .valid
        );
        let bounds = rect(12, 45, 50, 20);
        let indicator = Indicator::new(&scene, b.id, b.space, bounds, Some("docs")).unwrap();
        let release = sample(&head, Hit::Indicator(&indicator), 20., 6);
        assert_eq!(
            drag.update(&scene, release).unwrap().guides[0],
            Some(bounds)
        );
        assert_eq!(
            drag.finish(&mut scene, release),
            Some(Action::Shared(b.placement(w)))
        );
        let id = scene.control().grab().unwrap();
        scene.control_mut().end_grab(id);
        solve(&mut scene, a, b);
        assert!(scene.desktop().tags(w).eq(["docs"]));
        assert!(scene.desktop().members(b.space).eq([anchor, w]));
        assert_eq!(scene.desktop().home(w), Some(a.space));
        assert_eq!(scene.control().owner(w).unwrap().placement, a.placement(w));
        assert_eq!(b.view(&scene, anchor).slot.origin.x, 0);
    }
}

#[test]
fn implicit_share_cannot_switch_tag_under_a_stationary_pointer() {
    let (mut scene, a, b, w) = setup();
    scene
        .desktop_mut()
        .subscribe(b.space, "one", Subscription::Saved)
        .unwrap();
    solve(&mut scene, a, b);
    let mut drag = start(&mut scene, a, w, Kind::Share);
    let head = b.stamp(&scene);
    let release = sample(&head, Hit::Background, 250., 7);
    assert!(drag.update(&scene, release).unwrap().valid);
    scene
        .desktop_mut()
        .subscribe(b.space, "two", Subscription::Saved)
        .unwrap();
    scene.desktop_mut().unsubscribe(b.space, "one").unwrap();
    assert_eq!(drag.finish(&mut scene, release), None);
    assert_eq!(scene.desktop().tags(w).next(), None);
    assert_eq!(scene.desktop().home(w), Some(a.space));
}

#[test]
fn dormant_hidden_reference_is_never_implicitly_restored() {
    let (mut scene, a, b, w) = setup();
    scene
        .desktop_mut()
        .subscribe(b.space, "shared", Subscription::Saved)
        .unwrap();
    scene.desktop_mut().share(w, "shared").unwrap();
    scene.desktop_mut().hide(b.placement(w)).unwrap();
    scene.desktop_mut().unshare(w, "shared").unwrap();
    solve(&mut scene, a, b);
    for kind in [Kind::Share, Kind::Move] {
        let mut drag = start(&mut scene, a, w, kind);
        let id = scene.control().grab().unwrap();
        let head = b.stamp(&scene);
        let release = sample(&head, Hit::Background, 200., 7);
        assert!(!drag.update(&scene, release).unwrap().valid);
        assert_eq!(drag.finish(&mut scene, release), None);
        scene.control_mut().end_grab(id);
        assert_eq!(scene.desktop().home(w), Some(a.space));
        assert!(!scene.desktop().is_member(b.placement(w)));
    }
}

#[test]
fn stale_destination_join_cannot_half_move_even_with_an_identical_new_view() {
    let (mut scene, a, b, w) = setup();
    let anchor = scene.desktop_mut().open(a.space).unwrap();
    scene
        .desktop_mut()
        .subscribe(b.space, "public", Subscription::Saved)
        .unwrap();
    scene.desktop_mut().share(anchor, "public").unwrap();
    solve(&mut scene, a, b);
    let mut drag = start(&mut scene, a, w, Kind::Move);
    let before = b.view(&scene, anchor);
    let tile = b.tile(&scene, anchor);
    let head = b.stamp(&scene);
    let release = sample(&head, Hit::Window(&tile), 20., 10);
    assert!(drag.update(&scene, release).unwrap().valid);
    scene.desktop_mut().unshare(anchor, "public").unwrap();
    scene.desktop_mut().share(anchor, "public").unwrap();
    solve(&mut scene, a, b);
    assert_eq!(b.view(&scene, anchor), before);
    assert!(!drag.current(&scene));
    assert_eq!(drag.finish(&mut scene, release), None);
    assert_eq!(scene.desktop().home(w), Some(a.space));
    assert!(scene.desktop().members(b.space).eq([anchor]));
}

#[test]
fn output_replug_grab_replacement_and_reversed_time_are_terminal() {
    let (mut scene, a, b, w) = setup();
    solve(&mut scene, a, b);
    let head = b.stamp(&scene);
    let at = |ms| sample(&head, Hit::Background, 80., ms);
    let mut first = start(&mut scene, a, w, Kind::Move);
    let id = scene.control().grab().unwrap();
    assert!(first.update(&scene, at(10)).unwrap().valid);
    assert_eq!(first.update(&scene, at(9)), None);
    assert_eq!(first.finish(&mut scene, at(11)), None);
    scene.control_mut().end_grab(id);
    let second = start(&mut scene, a, w, Kind::Move);
    let id = scene.control().grab().unwrap();
    scene.control_mut().end_grab(id);
    let replacement = grab(&mut scene, w);
    assert_eq!(second.finish(&mut scene, at(12)), None);
    assert_eq!(scene.control().grab(), Some(replacement));
    scene.control_mut().end_grab(replacement);
    let mut last = start(&mut scene, a, w, Kind::Move);
    assert!(last.update(&scene, at(10)).unwrap().valid);
    scene.desktop_mut().disconnect(b.id).unwrap();
    let next = Display::connect(&mut scene, "right", 0, 180);
    assert_ne!(next.id, b.id);
    solve(&mut scene, a, next);
    assert_eq!(last.finish(&mut scene, at(12)), None);
    assert_eq!(scene.desktop().home(w), Some(a.space));
}

#[test]
fn letterboxing_and_future_slots_do_not_supply_guides() {
    let (mut scene, a, b, w) = setup();
    let anchor = scene.desktop_mut().open(b.space).unwrap();
    solve(&mut scene, a, b);
    let view = b.view(&scene, anchor);
    let tile = present(&scene, view, rect(20, -10, 100, 300));
    let head = b.stamp(&scene);
    let mut drag = start(&mut scene, a, w, Kind::Move);
    scene
        .layout_mut(b.space)
        .unwrap()
        .set_width(anchor, Width::Logical(NonZeroU32::new(500).unwrap()));
    solve(&mut scene, a, b);
    assert_eq!(b.view(&scene, anchor).slot.size.width(), 500);
    for x in [99.999, 200., 340.] {
        let hit = sample(&head, Hit::Window(&tile), x, 1);
        assert!(!drag.update(&scene, hit).unwrap().valid);
    }
    let accepted = sample(&head, Hit::Window(&tile), 100., 2);
    assert_eq!(
        drag.update(&scene, accepted).unwrap().guides[0],
        Some(rect(0, 197, 300, 3))
    );
    let new_tile = b.tile(&scene, anchor);
    let changed = sample(&head, Hit::Window(&new_tile), 100., 3);
    assert_eq!(drag.finish(&mut scene, changed), None);
    assert_eq!(scene.desktop().home(w), Some(a.space));
}

#[test]
fn passive_edge_dwell_is_bounded_reversible_and_exactly_cancellable() {
    let (mut scene, a, b, w) = setup();
    for _ in 0..2 {
        scene.desktop_mut().open(a.space).unwrap();
    }
    scene.layout_mut(a.space).unwrap().center = Center::Never;
    solve(&mut scene, a, b);
    let before: Vec<_> = scene.views(a.id).collect();
    let head = a.stamp(&scene);
    let tile = a.tile(&scene, before[1].target.placement.window);
    let at = |ms| sample(&head, Hit::Window(&tile), -1., ms);
    let id = {
        let mut drag = start(&mut scene, a, w, Kind::Move);
        let first = drag.update(&scene, at(500)).unwrap();
        assert_eq!(first.pan, None);
        assert_eq!(first.deadline, Some(Duration::from_millis(516)));
        assert_eq!(
            drag.update(&scene, at(508)).unwrap().pan.unwrap().delta(),
            5
        );
        assert_eq!(
            drag.update(&scene, at(516)).unwrap().pan.unwrap().delta(),
            10
        );
        assert_eq!(
            drag.update(&scene, at(1516)).unwrap().pan.unwrap().delta(),
            30
        );
        let mut ms = 1516;
        let settled = loop {
            ms += 16;
            let preview = drag.update(&scene, at(ms)).unwrap();
            if preview.deadline.is_none() {
                break preview;
            }
            assert!(ms < 2200);
        };
        assert_eq!(settled.pan.unwrap().delta(), 300);
        assert_eq!(drag.update(&scene, at(ms + 100)).unwrap(), settled);
        let left = a.tile(&scene, w);
        let reverse = |t| sample(&head, Hit::Window(&left), -599., t);
        assert_eq!(
            drag.update(&scene, reverse(ms + 110))
                .unwrap()
                .pan
                .unwrap()
                .delta(),
            300
        );
        assert_eq!(
            drag.update(&scene, reverse(ms + 126))
                .unwrap()
                .pan
                .unwrap()
                .delta(),
            290
        );
        scene.control().grab().unwrap()
    };
    scene.control_mut().end_grab(id);
    solve(&mut scene, a, b);
    assert!(scene.views(a.id).eq(before));
}

#[test]
fn vertical_edge_dwell_uses_the_hovered_work_area_and_resets_between_heads() {
    let (mut scene, a, b, w) = setup();
    let neighbor = scene.desktop_mut().open(a.space).unwrap();
    scene.desktop_mut().open(a.space).unwrap();
    scene.layout_mut(a.space).unwrap().center = Center::Never;
    for _ in 0..3 {
        scene.desktop_mut().open(b.space).unwrap();
    }
    let layout = scene.layout_mut(b.space).unwrap();
    layout.set_mode(Mode::Vertical);
    layout.center = Center::Never;
    layout.reserved.top = 100;
    layout.reserved.bottom = 120;
    layout.pan(20);
    solve(&mut scene, a, b);
    let before: Vec<_> = scene.views(b.id).collect();
    let mut drag = start(&mut scene, a, w, Kind::Move);
    let vertical = b.stamp(&scene);
    // The work area spans y=0..80, so each dwell zone is 20 units deep.
    let edge = |y, ms| Sample {
        y,
        ..sample(&vertical, Hit::Background, 599., ms)
    };
    for y in [-1., 20., 59.99, 80.] {
        assert_eq!(drag.update(&scene, edge(y, 0)).unwrap().deadline, None);
    }
    let bottom = drag.update(&scene, edge(60., 1)).unwrap();
    assert_eq!(bottom.deadline, Some(Duration::from_millis(17)));
    assert_eq!(bottom.pan, None);
    let end = drag.update(&scene, edge(60., 33)).unwrap();
    assert_eq!(end.pan.unwrap().delta(), 20);
    assert_eq!(end.deadline, None);
    let top = |ms| edge(19.99, ms);
    for (ms, delta) in [(100, 20), (116, 10), (148, -10), (180, -20)] {
        let preview = drag.update(&scene, top(ms)).unwrap();
        assert_eq!(preview.pan.unwrap().delta(), delta);
        assert_eq!(preview.deadline.is_some(), delta != -20);
    }

    let horizontal = a.stamp(&scene);
    let tile = a.tile(&scene, neighbor);
    let right = |ms| sample(&horizontal, Hit::Window(&tile), -1., ms);
    assert_eq!(drag.update(&scene, right(200)).unwrap().pan, None);
    let pan = drag.update(&scene, right(216)).unwrap().pan.unwrap();
    assert_eq!((pan.output(), pan.delta()), (a.id, 10));
    assert_eq!(drag.update(&scene, top(240)).unwrap().pan, None);
    let pan = drag.update(&scene, top(256)).unwrap().pan.unwrap();
    assert_eq!((pan.output(), pan.delta()), (b.id, -10));

    scene.layout_mut(b.space).unwrap().set_mode(Mode::Scroll);
    assert_eq!(drag.update(&scene, top(272)), None);
    scene.layout_mut(b.space).unwrap().set_mode(Mode::Vertical);
    assert_eq!(drag.finish(&mut scene, top(288)), None);
    solve(&mut scene, a, b);
    assert!(scene.views(b.id).eq(before));
    assert_eq!(a.view(&scene, w).slot.origin.x, -600);
}

#[test]
fn split_drop_detaches_the_source_and_pairs_it_only_with_the_hit_tile() {
    let left = rect(-600, -100, 149, 251);
    let right = rect(-451, -100, 150, 251);
    let above = rect(-600, -100, 299, 125);
    let below = rect(-600, 25, 299, 126);
    // The right hit ties the top, and the bottom beats the left by one
    // pixel. The top wins by distance, not by fraction of the shorter axis.
    for (x, y, moved, kept) in [
        (-560.25, -60., left, right),
        (-341.25, -60., right, left),
        (-554.5, -60., above, below),
        (-559.25, 111.5, below, above),
    ] {
        let (mut scene, mut a, b, anchor) = setup();
        a.head.area = rect(-600, -100, 598, 251);
        let sibling = scene.desktop_mut().open(a.space).unwrap();
        scene.layout_mut(a.space).unwrap().set_mode(Mode::Split);
        scene.focus(a.placement(sibling)).unwrap();
        let source = scene.desktop_mut().open(a.space).unwrap();
        solve(&mut scene, a, b);

        let head = a.stamp(&scene);
        let tile = a.tile(&scene, anchor);
        let mut drag = start(&mut scene, a, source, Kind::Move);
        let hit = Sample {
            y,
            ..sample(&head, Hit::Window(&tile), x, 5)
        };
        let preview = drag.update(&scene, hit).unwrap();
        assert_eq!(preview.guides, [Some(moved), None]);
        assert_eq!(
            drag.finish(&mut scene, hit),
            Some(Action::Moved(a.placement(source)))
        );
        solve(&mut scene, a, b);
        assert_eq!(a.view(&scene, source).slot, moved);
        assert_eq!(a.view(&scene, anchor).slot, kept);
        assert_eq!(a.view(&scene, sibling).slot, rect(-301, -100, 299, 251));
    }
}

#[test]
fn split_preview_uses_the_accepted_crop_and_cannot_commit_after_cancel_or_replacement() {
    let (mut scene, mut a, b, anchor) = setup();
    a.head.area = rect(-600, -100, 299, 251);
    let source = scene.desktop_mut().open(b.space).unwrap();
    scene.layout_mut(a.space).unwrap().set_mode(Mode::Split);
    let geometry = rect(0, 0, 401, 353);
    let solve_cropped = |scene: &mut Scene| {
        scene
            .solve(
                |id| if id == a.id { a.head } else { b.head },
                |id| {
                    if id == anchor {
                        Client {
                            geometry: Some(geometry),
                            limits: Limits::new(geometry.size, geometry.size).unwrap(),
                        }
                    } else {
                        client(id)
                    }
                },
            )
            .unwrap();
    };
    solve_cropped(&mut scene);
    let before = a.view(&scene, anchor);
    let tile = present(&scene, before, geometry);
    let head = a.stamp(&scene);
    let hit = Sample {
        y: -55.,
        ..sample(&head, Hit::Window(&tile), -305., 5)
    };
    let mut drag = start(&mut scene, b, source, Kind::Move);
    let id = scene.control().grab().unwrap();
    assert_eq!(
        drag.update(&scene, hit).unwrap().guides[0],
        Some(rect(-451, -100, 150, 251))
    );
    drop(drag);
    scene.control_mut().end_grab(id);
    solve_cropped(&mut scene);
    assert_eq!(a.view(&scene, anchor), before);
    assert_eq!(scene.desktop().home(source), Some(b.space));

    let mut drag = start(&mut scene, b, source, Kind::Move);
    assert!(drag.update(&scene, hit).unwrap().valid);
    scene.layout_mut(a.space).unwrap().gaps.outer = 2;
    solve_cropped(&mut scene);
    let replacement = present(&scene, a.view(&scene, anchor), geometry);
    let release = Sample {
        hit: Hit::Window(&replacement),
        ..hit
    };
    assert_eq!(drag.finish(&mut scene, release), None);
    assert_eq!(scene.desktop().home(source), Some(b.space));
}

#[test]
fn vertical_drop_splits_the_presented_band_without_applying_newer_scroll() {
    let (mut scene, a, b, w) = setup();
    let first = scene.desktop_mut().open(b.space).unwrap();
    let middle = scene.desktop_mut().open(b.space).unwrap();
    scene.desktop_mut().open(b.space).unwrap();
    let layout = scene.layout_mut(b.space).unwrap();
    layout.set_mode(Mode::Vertical);
    layout.center = Center::Never;
    solve(&mut scene, a, b);
    let mut drag = start(&mut scene, a, w, Kind::Move);
    let head = b.stamp(&scene);
    let canonical = b.tile(&scene, middle);
    let edge = |ms| Sample {
        y: 199.,
        ..sample(&head, Hit::Window(&canonical), 300., ms)
    };
    let preview = drag.update(&scene, edge(0)).unwrap();
    assert_eq!(preview.guides[0], Some(rect(0, 197, 600, 3)));
    let shown = drag.update(&scene, edge(32)).unwrap().pan.unwrap();
    let view = scene
        .preview(b.id, b.space, b.head, Some(shown.delta()), client)
        .unwrap()
        .unwrap()
        .into_iter()
        .find(|v| v.target.placement.window == middle)
        .unwrap();
    let fit = Fit::new(client(middle).geometry.unwrap(), view.slot, view.clip).unwrap();
    let tile = Tile::preview(&scene, view, fit, shown).unwrap();
    let next = drag.update(&scene, edge(64)).unwrap().pan.unwrap();
    assert!(next.delta() > shown.delta());
    let hit = Sample {
        y: 105.,
        ..sample(&head, Hit::Window(&tile), 330., 70)
    };
    let preview = drag.update(&scene, hit).unwrap();
    assert_eq!(preview.guides[0], Some(rect(597, 30, 3, 150)));
    assert_eq!(preview.ghost, Some(rect(180, -45, 300, 300)));
    assert_eq!(
        drag.finish(&mut scene, hit),
        Some(Action::Moved(b.placement(w)))
    );
    solve(&mut scene, a, b);
    assert_eq!(b.view(&scene, first).slot.origin.y, -100 - shown.delta());
    assert_eq!(b.view(&scene, middle).slot, rect(0, 30, 300, 150));
    assert_eq!(b.view(&scene, w).slot, rect(300, 30, 300, 150));
}

#[test]
fn vertical_band_drop_requires_the_original_anchor_through_release() {
    let (mut scene, a, b, w) = setup();
    let anchor = scene.desktop_mut().open(b.space).unwrap();
    let replacement = scene.desktop_mut().open(b.space).unwrap();
    scene.layout_mut(b.space).unwrap().set_mode(Mode::Vertical);
    solve(&mut scene, a, b);
    let mut drag = start(&mut scene, a, w, Kind::Move);
    let head = b.stamp(&scene);
    let tile = b.tile(&scene, anchor);
    let above = Sample {
        y: -95.,
        ..sample(&head, Hit::Window(&tile), 300., 2)
    };
    assert_eq!(
        drag.update(&scene, above).unwrap().guides[0],
        Some(rect(0, -100, 600, 3))
    );
    scene.desktop_mut().close(anchor).unwrap();
    solve(&mut scene, a, b);
    let head = b.stamp(&scene);
    let tile = b.tile(&scene, replacement);
    let release = Sample {
        head: &head,
        hit: Hit::Window(&tile),
        ..above
    };
    assert_eq!(drag.finish(&mut scene, release), None);
    assert_eq!(scene.desktop().home(w), Some(a.space));
    let id = scene.control().grab().unwrap();
    scene.control_mut().end_grab(id);
    let drag = start(&mut scene, a, w, Kind::Move);
    assert_eq!(
        drag.finish(&mut scene, release),
        Some(Action::Moved(b.placement(w)))
    );
    solve(&mut scene, a, b);
    assert_eq!(b.view(&scene, w).slot, rect(0, -100, 600, 150));
    assert_eq!(b.view(&scene, replacement).slot, rect(0, 50, 600, 150));
}

#[test]
fn only_the_confirmed_passive_anchor_may_receive_a_drop() {
    let (mut scene, a, b, w) = setup();
    let mut columns = Vec::new();
    for _ in 0..4 {
        columns.push(scene.desktop_mut().open(b.space).unwrap());
    }
    scene.layout_mut(b.space).unwrap().center = Center::Never;
    solve(&mut scene, a, b);
    let mut drag = start(&mut scene, a, w, Kind::Move);
    let head = b.stamp(&scene);
    let active = b.tile(&scene, columns[1]);
    let at = |ms| sample(&head, Hit::Window(&active), 593., ms);
    drag.update(&scene, at(1)).unwrap();
    let pan = drag.update(&scene, at(33)).unwrap().pan.unwrap();
    assert_eq!(
        (pan.output(), pan.workspace(), pan.delta()),
        (b.id, b.space, 20)
    );
    let passive = scene
        .preview(b.id, b.space, b.head, Some(pan.delta()), client)
        .unwrap()
        .unwrap();
    let view = passive
        .into_iter()
        .find(|v| v.target.placement.window == columns[2])
        .unwrap();
    let fit = Fit::new(client(columns[2]).geometry.unwrap(), view.slot, view.clip).unwrap();
    let shown = Tile::preview(&scene, view, fit, pan).unwrap();
    let hit = sample(&head, Hit::Window(&shown), 593., 65);
    let preview = drag.update(&scene, hit).unwrap();
    assert_eq!(preview.pan.unwrap().delta(), 40);
    assert_eq!(preview.guides[0], Some(rect(580, 197, 20, 3)));
    assert!(scene.control().view(view.target).is_none());
    assert_eq!(
        drag.finish(&mut scene, hit),
        Some(Action::Moved(b.placement(w)))
    );
    solve(&mut scene, a, b);
    let anchor = b.view(&scene, columns[2]);
    let moved = b.view(&scene, w);
    assert_eq!(anchor.slot.origin.x, moved.slot.origin.x);
    assert_eq!(anchor.slot.bottom(), i64::from(moved.slot.origin.y));
    assert_eq!(moved.clip, moved.slot);
}

#[test]
fn empty_strip_and_background_pan_do_not_need_a_window_grab() {
    let (mut scene, a, b, w) = setup();
    solve(&mut scene, a, b);
    let id = scene.begin_pan(b.id).unwrap();
    assert_eq!(id.target(), None);
    let head = b.stamp(&scene);
    let press = sample(&head, Hit::Background, 400., 0);
    let drag = Drag::begin(&scene, id, Kind::Pan, press).unwrap();
    assert_eq!(
        drag.finish(&mut scene, sample(&head, Hit::Background, 50., 2)),
        None
    );
    scene.control_mut().end_grab(id);
    for _ in 0..2 {
        scene.desktop_mut().open(a.space).unwrap();
    }
    let layout = scene.layout_mut(a.space).unwrap();
    layout.center = Center::Never;
    layout.gaps.inner = 30;
    solve(&mut scene, a, b);
    let head = a.stamp(&scene);
    let id = scene.begin_pan(a.id).unwrap();
    let press = sample(&head, Hit::Background, -285., 3);
    let mut drag = Drag::begin(&scene, id, Kind::Pan, press).unwrap();
    let tile = a.tile(&scene, w);
    let release = sample(&head, Hit::Window(&tile), -385., 9);
    let pan = drag.update(&scene, release).unwrap().pan.unwrap();
    assert_eq!(pan.delta(), 100);
    assert_eq!(a.view(&scene, w).slot.origin.x, -600);
    assert_eq!(drag.finish(&mut scene, release), Some(Action::Panned(pan)));
    scene.control_mut().end_grab(id);
    solve(&mut scene, a, b);
    assert_eq!(a.view(&scene, w).slot.origin.x, -700);
    scene.layout_mut(a.space).unwrap().set_mode(Mode::Master);
    solve(&mut scene, a, b);
    let master = a.stamp(&scene);
    if let Some(id) = scene.begin_pan(a.id) {
        assert!(
            Drag::begin(
                &scene,
                id,
                Kind::Pan,
                sample(&master, Hit::Background, -285., 10)
            )
            .is_none()
        );
    }
}

#[test]
fn vertical_pan_keeps_the_pressed_axis_across_heads_and_clamps_the_final_motion() {
    let (mut scene, a, b, w) = setup();
    let middle = scene.desktop_mut().open(a.space).unwrap();
    scene.desktop_mut().open(a.space).unwrap();
    let layout = scene.layout_mut(a.space).unwrap();
    layout.set_mode(Mode::Vertical);
    layout.center = Center::Never;
    solve(&mut scene, a, b);
    let id = scene.begin_pan(a.id).unwrap();
    let head = a.stamp(&scene);
    let tile = a.tile(&scene, middle);
    let press = Sample {
        y: 130.,
        ..sample(&head, Hit::Window(&tile), -300., 0)
    };
    let mut drag = Drag::begin(&scene, id, Kind::Pan, press).unwrap();
    let other = b.stamp(&scene);
    let motion = |y, ms| Sample {
        y,
        ..sample(&other, Hit::Background, 500., ms)
    };
    assert_eq!(drag.update(&scene, motion(130., 1)).unwrap().pan, None);
    let pan = drag.update(&scene, motion(85.5, 2)).unwrap().pan.unwrap();
    assert_eq!(
        (pan.output(), pan.workspace(), pan.delta()),
        (a.id, a.space, 45)
    );
    assert_eq!(a.view(&scene, w).slot.origin.y, -100);
    let Some(Action::Panned(pan)) = drag.finish(&mut scene, motion(-90., 3)) else {
        panic!("release should commit the clamped vertical pan");
    };
    assert_eq!(pan.delta(), 150);
    scene.control_mut().end_grab(id);
    solve(&mut scene, a, b);
    assert_eq!(a.view(&scene, middle).slot, rect(-600, -100, 600, 150));
}

#[test]
fn release_keeps_only_the_displacement_that_supplied_the_visible_guide() {
    let (mut scene, a, b, w) = setup();
    let first = scene.desktop_mut().open(b.space).unwrap();
    let middle = scene.desktop_mut().open(b.space).unwrap();
    scene.desktop_mut().open(b.space).unwrap();
    scene.layout_mut(b.space).unwrap().center = Center::Never;
    solve(&mut scene, a, b);
    let mut drag = start(&mut scene, a, w, Kind::Move);
    let head = b.stamp(&scene);
    let canonical = b.tile(&scene, middle);
    let edge = |t| sample(&head, Hit::Window(&canonical), 593., t);
    drag.update(&scene, edge(0)).unwrap();
    let shown = drag.update(&scene, edge(32)).unwrap().pan.unwrap();
    let view = scene
        .preview(b.id, b.space, b.head, Some(shown.delta()), client)
        .unwrap()
        .unwrap()
        .into_iter()
        .find(|v| v.target.placement.window == middle)
        .unwrap();
    let fit = Fit::new(client(middle).geometry.unwrap(), view.slot, view.clip).unwrap();
    let tile = Tile::preview(&scene, view, fit, shown).unwrap();
    let next = drag.update(&scene, edge(64)).unwrap().pan.unwrap();
    assert!(next.delta() > shown.delta());
    let hit = sample(&head, Hit::Window(&tile), 420., 70);
    assert!(drag.update(&scene, hit).unwrap().valid);
    assert_eq!(
        drag.finish(&mut scene, hit),
        Some(Action::Moved(b.placement(w)))
    );
    solve(&mut scene, a, b);
    assert_eq!(b.view(&scene, first).slot.origin.x, -shown.delta());
    assert_eq!(b.view(&scene, w).slot.origin.x, view.slot.origin.x);
}

#[test]
fn previously_suppressed_background_is_not_an_empty_tail_or_an_implicit_share() {
    let (mut scene, a, b, w) = setup();
    let hidden = scene.desktop_mut().open(b.space).unwrap();
    scene.desktop_mut().set_minimized(hidden, true).unwrap();
    solve(&mut scene, a, b);
    assert_eq!(scene.views(b.id).next(), None);
    let head = b.stamp(&scene);
    let empty = sample(&head, Hit::Background, 140., 5);
    let drag = start(&mut scene, a, w, Kind::Move);
    let id = scene.control().grab().unwrap();
    assert_eq!(drag.finish(&mut scene, empty), None);
    scene.control_mut().end_grab(id);
    assert_eq!(scene.desktop().home(w), Some(a.space));
    scene.desktop_mut().close(hidden).unwrap();
    solve(&mut scene, a, b);
    let active = Display {
        space: scene.desktop().active(b.id).unwrap(),
        ..b
    };
    let head = active.stamp(&scene);
    let empty = sample(&head, Hit::Background, 140., 8);
    let drag = start(&mut scene, a, w, Kind::Share);
    let id = scene.control().grab().unwrap();
    assert_eq!(drag.finish(&mut scene, empty), None);
    scene.control_mut().end_grab(id);
    let drag = start(&mut scene, a, w, Kind::Move);
    assert_eq!(
        drag.finish(&mut scene, empty),
        Some(Action::Moved(active.placement(w)))
    );
    assert_eq!(scene.desktop().home(w), Some(active.space));
    assert_eq!(scene.desktop().list(b.id).unwrap().len(), 2);
}

#[test]
fn eligible_source_rejoining_the_same_reference_does_not_revive_a_grab() {
    let (mut scene, a, b, w) = setup();
    scene
        .desktop_mut()
        .subscribe(b.space, "team", Subscription::Saved)
        .unwrap();
    scene.desktop_mut().share(w, "team").unwrap();
    solve(&mut scene, a, b);
    let target = b.view(&scene, w).target;
    scene.control_mut().keyboard(target);
    let drag = start(&mut scene, b, w, Kind::Move);
    let head = a.stamp(&scene);
    let tile = a.tile(&scene, w);
    scene.desktop_mut().unshare(w, "team").unwrap();
    scene.desktop_mut().share(w, "team").unwrap();
    assert!(!drag.current(&scene));
    solve(&mut scene, a, b);
    assert_eq!(
        drag.finish(&mut scene, sample(&head, Hit::Window(&tile), -450., 7)),
        None
    );
    assert_eq!(scene.desktop().home(w), Some(a.space));
}

#[test]
fn scratchpad_moves_and_resizes_survive_dismissal_without_editing_the_home_tile() {
    let (mut scene, a, b, w) = setup();
    let resident = scene.desktop_mut().open(b.space).unwrap();
    assert!(
        scene
            .layout_mut(b.space)
            .unwrap()
            .expand(Some((resident, Expansion::Fullscreen)))
    );
    solve(&mut scene, a, b);
    let original = a.view(&scene, w).slot;
    let from = scene.control().lifetime(a.view(&scene, w).target).unwrap();
    assert!(scene.stash(from, a.head.area, Size::new(150, 150).unwrap()));
    let summoned = Some(ScratchChange::Shown(b.placement(w)));
    assert_eq!(scene.toggle_scratchpad(b.space, false), summoned);
    solve(&mut scene, a, b);
    let head = b.stamp(&scene);
    let full = b.tile(&scene, resident);
    let pad = b.tile(&scene, w);
    let id = grab(&mut scene, w);
    assert!(
        Drag::begin(
            &scene,
            id,
            Kind::Share,
            sample(&head, Hit::Window(&pad), 300., 0)
        )
        .is_none()
    );
    scene.control_mut().end_grab(id);
    let drag = start(&mut scene, b, w, Kind::Move);
    let id = scene.control().grab().unwrap();
    assert_eq!(
        drag.finish(&mut scene, sample(&head, Hit::Window(&full), 430., 4)),
        Some(Action::Moved(b.placement(w)))
    );
    scene.control_mut().end_grab(id);
    solve(&mut scene, a, b);
    assert_eq!(b.view(&scene, w).slot, rect(355, -25, 150, 150));
    let pad = b.tile(&scene, w);
    let id = grab(&mut scene, w);
    let drag = Drag::begin(
        &scene,
        id,
        Kind::Resize,
        sample(&head, Hit::Window(&pad), 504., 10),
    )
    .unwrap();
    assert_eq!(
        drag.finish(&mut scene, sample(&head, Hit::Window(&full), 554., 18)),
        Some(Action::Resized(b.placement(w)))
    );
    scene.control_mut().end_grab(id);
    assert_eq!(
        scene.toggle_scratchpad(b.space, false),
        Some(ScratchChange::Hidden)
    );
    solve(&mut scene, a, b);
    assert!(!scene.desktop().is_member(b.placement(w)));
    assert_eq!(scene.toggle_scratchpad(b.space, false), summoned);
    solve(&mut scene, a, b);
    let view = b.view(&scene, w);
    assert_eq!(view.slot, rect(355, -25, 200, 150));
    let from = scene.control().lifetime(view.target).unwrap();
    assert!(scene.stash(from, b.head.area, view.slot.size));
    solve(&mut scene, a, b);
    assert_eq!(a.view(&scene, w).slot, original);
    assert_eq!(scene.desktop().home(w), Some(a.space));
    assert_eq!(
        scene
            .layout(a.space)
            .unwrap()
            .placement(w)
            .unwrap()
            .float_bounds(),
        None
    );
}

#[test]
fn a_pin_can_move_across_an_expansion_without_making_the_expansion_draggable() {
    let (mut scene, a, b, w) = setup();
    let resident = scene.desktop_mut().open(a.space).unwrap();
    let layout = scene.layout_mut(a.space).unwrap();
    assert!(layout.toggle_always_on_top(w, a.head.area, Size::new(150, 150).unwrap()));
    assert!(layout.expand(Some((resident, Expansion::Fullscreen))));
    solve(&mut scene, a, b);
    let head = a.stamp(&scene);
    let full = a.tile(&scene, resident);
    let release = sample(&head, Hit::Window(&full), -170., 5);
    let id = grab(&mut scene, resident);
    assert!(Drag::begin(&scene, id, Kind::Move, release).is_none());
    scene.control_mut().end_grab(id);
    let mut drag = start(&mut scene, a, w, Kind::Move);
    let preview = drag.update(&scene, release).unwrap();
    assert!(preview.valid);
    assert_eq!(preview.ghost, Some(rect(-245, -25, 150, 150)));
    assert_eq!(
        drag.finish(&mut scene, release),
        Some(Action::Moved(a.placement(w)))
    );
    let id = scene.control().grab().unwrap();
    scene.control_mut().end_grab(id);
    solve(&mut scene, a, b);
    assert_eq!(a.view(&scene, w).slot, preview.ghost.unwrap());
    assert_eq!(a.view(&scene, resident).slot, a.head.area);

    let mut drag = start(&mut scene, a, w, Kind::Move);
    let stale = sample(&head, Hit::Window(&full), -410., 12);
    assert!(drag.update(&scene, stale).unwrap().valid);
    scene.layout_mut(a.space).unwrap().expand(None);
    assert!(!drag.current(&scene));
    assert_eq!(drag.finish(&mut scene, stale), None);
    assert_eq!(a.view(&scene, w).slot, preview.ghost.unwrap());
}

#[test]
fn expanding_a_resident_cancels_a_move_but_still_allows_sharing() {
    let (mut scene, a, b, w) = setup();
    let resident = scene.desktop_mut().open(b.space).unwrap();
    scene
        .desktop_mut()
        .subscribe(b.space, "team", Subscription::Saved)
        .unwrap();
    solve(&mut scene, a, b);
    let head = b.stamp(&scene);
    let item = Indicator::new(&scene, b.id, b.space, rect(80, 30, 50, 50), None).unwrap();
    let point = |ms| sample(&head, Hit::Indicator(&item), 100., ms);
    let mut drag = start(&mut scene, a, w, Kind::Move);
    assert!(drag.update(&scene, point(1)).unwrap().valid);
    scene
        .layout_mut(b.space)
        .unwrap()
        .expand(Some((resident, Expansion::Fullscreen)));
    assert!(!drag.current(&scene));
    assert_eq!(drag.finish(&mut scene, point(2)), None);
    let id = scene.control().grab().unwrap();
    scene.control_mut().end_grab(id);

    for (kind, expected) in [
        (Kind::Move, None),
        (Kind::Share, Some(Action::Shared(b.placement(w)))),
    ] {
        let drag = start(&mut scene, a, w, kind);
        let id = scene.control().grab().unwrap();
        assert_eq!(drag.finish(&mut scene, point(3)), expected);
        scene.control_mut().end_grab(id);
        assert_eq!(scene.desktop().home(w), Some(a.space));
    }
    assert!(scene.desktop().tags(w).eq(["team"]));
}

#[test]
fn an_auto_selected_share_applies_without_transferring_or_moving_home() {
    let (mut scene, a, b, w) = setup();
    scene
        .desktop_mut()
        .subscribe(b.space, "team", Subscription::Temporary)
        .unwrap();
    solve(&mut scene, a, b);
    let drag = start(&mut scene, a, w, Kind::Share);
    let head = b.stamp(&scene);
    let release = sample(&head, Hit::Background, 200., 1);
    assert_eq!(
        drag.finish(&mut scene, release),
        Some(Action::Shared(b.placement(w)))
    );
    assert!(scene.desktop().tags(w).eq(["team"]));
    assert_eq!(scene.desktop().home(w), Some(a.space));
    assert_eq!(scene.desktop().list(b.id).unwrap(), [b.space]);
    assert_eq!(scene.control().owner(w).unwrap().placement, a.placement(w));
}

#[test]
fn resize_feedback_is_constrained_and_mutates_only_on_release() {
    let (mut scene, a, b, w) = setup();
    let geometry = rect(0, 0, 150, 120);
    let limits = Limits::new(Size::new(90, 80).unwrap(), Size::new(200, 170).unwrap()).unwrap();
    assert!(
        scene
            .layout_mut(a.space)
            .unwrap()
            .set_float_bounds(w, Some(rect(60, 40, 150, 120)))
    );
    let solve_float = |scene: &mut Scene| {
        scene
            .solve(
                |id| if id == a.id { a.head } else { b.head },
                |_| Client {
                    geometry: Some(geometry),
                    limits,
                },
            )
            .unwrap();
    };
    solve_float(&mut scene);
    let view = a.view(&scene, w);
    let tile = present(&scene, view, geometry);
    let head = a.stamp(&scene);
    let id = grab(&mut scene, w);
    let press = Sample {
        y: 59.,
        ..sample(&head, Hit::Window(&tile), -391., 4)
    };
    let mut drag = Drag::begin(&scene, id, Kind::Resize, press).unwrap();
    let release = Sample {
        y: 180.,
        ..sample(&head, Hit::Background, -200., 11)
    };
    let preview = drag.update(&scene, release).unwrap();
    let resized = rect(-540, -60, 200, 170);
    assert_eq!(preview.ghost, Some(resized));
    assert!(preview.guides.contains(&Some(rect(-343, -60, 3, 170))));
    assert!(preview.guides.contains(&Some(rect(-540, 107, 200, 3))));
    assert_eq!(a.view(&scene, w), view);
    assert_eq!(
        drag.finish(&mut scene, release),
        Some(Action::Resized(a.placement(w)))
    );
    solve_float(&mut scene);
    assert_eq!(a.view(&scene, w).slot, resized);
}
