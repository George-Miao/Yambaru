use super::{Navigation, Thumbnail};
use crate::control::{ColorKey, Content, View};
use crate::geometry::{Point, Rect, Scale, Size};
use crate::layout::Mode;
use crate::scene::{Client, Output, Scene};
use crate::{OutputId, SavedOutput, WindowId, WorkspaceId};

fn head() -> Output {
    Output {
        area: Rect {
            origin: Point { x: -100, y: 20 },
            size: Size::new(800, 400).unwrap(),
        },
        scale: Scale::new(180).unwrap(),
        color: ColorKey(1),
    }
}

fn mapped(_: WindowId) -> Client {
    Client {
        geometry: Some(Rect {
            origin: Point::default(),
            size: Size::new(400, 400).unwrap(),
        }),
        ..Client::default()
    }
}

fn setup() -> (Scene, Navigation, OutputId, [WorkspaceId; 2]) {
    let mut scene = Scene::new(1);
    let output = scene
        .desktop_mut()
        .connect(SavedOutput::new("panel", None))
        .unwrap();
    let cards = std::array::from_fn(|_| {
        let workspace = *scene.desktop().list(output).unwrap().last().unwrap();
        scene.desktop_mut().open(workspace).unwrap();
        scene.desktop_mut().open(workspace).unwrap();
        scene.layout_mut(workspace).unwrap().set_mode(Mode::Grid);
        workspace
    });
    scene.solve(|_| head(), mapped).unwrap();
    let mut nav = Navigation::default();
    assert!(nav.overview(scene.desktop(), output, true));
    (scene, nav, output, cards)
}

fn views(scene: &Scene, workspace: WorkspaceId) -> [View; 2] {
    let output = scene.desktop().output(workspace).unwrap();
    scene
        .preview(output, workspace, head(), None, mapped)
        .unwrap()
        .unwrap()
        .try_into()
        .unwrap()
}

#[test]
fn inactive_drop_edits_only_its_grid_and_retires_every_pre_edit_flip() {
    let (mut scene, mut nav, output, [active, next]) = setup();
    let before = nav.preview();
    let shown = nav.labels().unwrap();
    let pair = views(&scene, next);
    let [a, b] = pair.map(|view| view.target.placement.window);
    let [to, from] = pair.map(|view| Thumbnail::new(&scene, view).unwrap());
    let focus = scene.desktop().focused(next);
    let at = pair[0].clip.origin;
    assert!(nav.reorder(&mut scene, shown, from, (to, at), head(), mapped));
    assert_eq!(
        views(&scene, next).map(|v| v.target.placement.window),
        [b, a]
    );
    assert_eq!(scene.desktop().active(output), Some(active));
    assert_eq!(scene.desktop().focused(next), focus);
    assert_eq!(scene.desktop().home(b), Some(next));
    assert_eq!(scene.control().owner(b), None);
    assert_eq!(nav.preview(), before);
    let fresh = nav.labels().unwrap();
    assert_eq!(fresh.selected(), shown.selected());
    assert_ne!(fresh, shown);
    assert!(!nav.reorder(&mut scene, shown, from, (to, at), head(), mapped));
    nav.step_by(scene.desktop(), shown, 1);
    assert_eq!(nav.jump(scene.desktop(), shown, 1, 2), None);
    assert_eq!(nav.jump(scene.desktop(), fresh, 1, 2), Some(next));

    scene.layout_mut(next).unwrap().set_mode(Mode::Master);
    assert_eq!(
        views(&scene, next).map(|v| v.target.placement.window),
        [a, b]
    );
}

#[test]
fn browsing_can_outrun_flips_but_drops_require_the_exact_visible_card() {
    let (mut scene, mut nav, output, [active, next]) = setup();
    let shown = nav.labels().unwrap();
    let pair = views(&scene, active);
    let [to, from] = pair.map(|view| Thumbnail::new(&scene, view).unwrap());
    let at = pair[0].clip.origin;
    let other = Thumbnail::new(&scene, views(&scene, next)[1]).unwrap();
    assert!(!nav.reorder(&mut scene, shown, other, (to, at), head(), mapped));
    assert!(!nav.reorder(
        &mut scene,
        shown,
        from,
        (to, pair[1].clip.origin),
        head(),
        mapped
    ));
    nav.step_by(scene.desktop(), shown, 2);
    let tail = nav.labels().unwrap();
    assert_eq!(tail.selected(), 3);
    assert!(!nav.reorder(&mut scene, tail, from, (to, at), head(), mapped));
    nav.step_by(scene.desktop(), shown, -1);
    assert_eq!(nav.labels().unwrap().selected(), 2);
    assert!(!nav.reorder(&mut scene, shown, from, (to, at), head(), mapped));
    nav.cancel();
    assert!(nav.overview(scene.desktop(), output, true));
    nav.step_by(scene.desktop(), shown, 2);
    assert_eq!(nav.labels().unwrap().selected(), 1);
    assert!(!nav.reorder(&mut scene, shown, from, (to, at), head(), mapped));
    assert_eq!(views(&scene, active), pair);
}

#[test]
fn a_departing_neighbor_invalidates_both_inactive_drop_slots() {
    let (mut scene, mut nav, output, [_, next]) = setup();
    let shown = nav.labels().unwrap();
    scene.desktop_mut().open(next).unwrap();
    scene.solve(|_| head(), mapped).unwrap();
    let slots = scene
        .preview(output, next, head(), None, mapped)
        .unwrap()
        .unwrap();
    let retired = slots[0].target.placement.window;
    let from = Thumbnail::new(&scene, slots[2]).unwrap();
    let to = Thumbnail::new(&scene, slots[1]).unwrap();
    let at = slots[1].clip.origin;
    scene.desktop_mut().close(retired).unwrap();
    scene.solve(|_| head(), mapped).unwrap();
    let before = views(&scene, next);
    assert_ne!(before[0].slot, slots[1].slot);
    assert!(!nav.reorder(&mut scene, shown, from, (to, at), head(), mapped));
    assert_eq!(views(&scene, next), before);
    assert_eq!(nav.labels(), Some(shown));
}

#[test]
fn identical_preview_after_rejoining_does_not_resurrect_the_drag() {
    let (mut scene, mut nav, _, [active, next]) = setup();
    let shown = nav.labels().unwrap();
    let pair = views(&scene, next);
    let [to, from] = pair.map(|view| Thumbnail::new(&scene, view).unwrap());
    let window = pair[1].target.placement.window;
    scene.desktop_mut().move_home(window, active).unwrap();
    scene.desktop_mut().move_home(window, next).unwrap();
    scene.solve(|_| head(), mapped).unwrap();
    assert_eq!(views(&scene, next), pair);
    assert!(!nav.reorder(
        &mut scene,
        shown,
        from,
        (to, pair[0].clip.origin),
        head(),
        mapped
    ));
    assert_eq!(nav.labels(), Some(shown));
    assert_eq!(views(&scene, next), pair);
}

#[test]
fn split_drop_uses_the_presented_edge_but_rejects_a_rebuilt_tree() {
    let (mut scene, mut nav, _, [active, _]) = setup();
    let shown = nav.labels().unwrap();
    scene.layout_mut(active).unwrap().set_mode(Mode::Split);
    scene.solve(|_| head(), mapped).unwrap();
    let pair = views(&scene, active);
    let [a, b] = pair.map(|view| view.target.placement.window);
    let [to, from] = pair.map(|view| Thumbnail::new(&scene, view).unwrap());
    let at = Point { x: 100, y: 419 };
    let layout = scene.layout_mut(active).unwrap();
    assert!(layout.swap_groups(a, b));
    assert!(layout.swap_groups(a, b));
    assert!(!nav.reorder(&mut scene, shown, from, (to, at), head(), mapped));
    let [to, from] = views(&scene, active).map(|view| Thumbnail::new(&scene, view).unwrap());
    assert!(nav.reorder(&mut scene, shown, from, (to, at), head(), mapped));
    scene.solve(|_| head(), mapped).unwrap();
    let lower = scene.control().view(pair[1].target).unwrap();
    assert_eq!(lower.slot.origin, Point { x: -100, y: 220 });
    assert_eq!(lower.slot.size, Size::new(800, 200).unwrap());
}

#[test]
fn provisional_hidden_floating_and_grabbed_tiles_are_not_drop_targets() {
    let (mut scene, mut nav, output, [_, next]) = setup();
    let shown = nav.labels().unwrap();
    let pair = views(&scene, next);
    let [to, from] = pair.map(|view| Thumbnail::new(&scene, view).unwrap());
    let target = pair[0].target.placement;
    let at = pair[0].clip.origin;
    let pending = View {
        content: Content::Provisional,
        ..pair[0]
    };
    assert_eq!(Thumbnail::new(&scene, pending), None);
    scene.desktop_mut().hide(target).unwrap();
    assert!(!nav.reorder(&mut scene, shown, from, (to, at), head(), mapped));
    scene.desktop_mut().unhide(target).unwrap();
    let layout = scene.layout_mut(next).unwrap();
    layout.set_mode(Mode::Master);
    assert!(!nav.reorder(&mut scene, shown, from, (to, at), head(), mapped));
    let layout = scene.layout_mut(next).unwrap();
    layout.set_mode(Mode::Grid);
    assert!(layout.set_float_bounds(target.window, Some(pair[0].slot)));
    assert!(!nav.reorder(&mut scene, shown, from, (to, at), head(), mapped));
    assert!(
        scene
            .layout_mut(next)
            .unwrap()
            .set_float_bounds(target.window, None)
    );
    let grab = scene.begin_pan(output).unwrap();
    assert!(!nav.reorder(&mut scene, shown, from, (to, at), head(), mapped));
    assert_eq!(scene.control().grab(), Some(grab));
    assert_eq!(nav.labels(), Some(shown));
    assert_eq!(views(&scene, next), pair);
}
