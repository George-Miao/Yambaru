use yambaru_core::WindowId;
use yambaru_core::geometry::{Point, Rect, Size};
use yambaru_core::layout::{Direction, Layer, Layout, Limits, Mode, Plan, Slot};

const A: WindowId = WindowId::new(4, 1, 1);
const B: WindowId = WindowId::new(4, 2, 1);
const C: WindowId = WindowId::new(4, 3, 1);
const D: WindowId = WindowId::new(4, 4, 1);
const E: WindowId = WindowId::new(4, 5, 1);

fn rect(x: i32, y: i32, width: u32, height: u32) -> Rect {
    Rect {
        origin: Point { x, y },
        size: Size::new(width, height).unwrap(),
    }
}

fn layout(ids: &[WindowId]) -> Layout {
    let mut state = Layout::default();
    for &id in ids {
        assert!(state.insert(id, Limits::default()));
    }
    state
}

fn slot(plan: &Plan, id: WindowId) -> Slot {
    *plan.slots.iter().find(|slot| slot.window == id).unwrap()
}

fn order(plan: &Plan) -> Vec<WindowId> {
    plan.slots.iter().map(|slot| slot.window).collect()
}

#[test]
fn rotation_rebalances_columns_without_changing_membership() {
    let mut state = layout(&[A, B, C, D, E]);
    state.toggle_mode(Mode::Grid);
    let wide = state.solve(rect(0, 0, 900, 600)).unwrap();
    assert_eq!(wide.mode, Mode::Grid);
    assert_eq!(order(&wide), [A, B, C, D, E]);
    assert_eq!(slot(&wide, A).rect, rect(0, 0, 300, 300));
    assert_eq!(slot(&wide, B).rect, rect(0, 300, 300, 300));
    assert_eq!(slot(&wide, C).rect, rect(300, 0, 300, 300));
    assert_eq!(slot(&wide, D).rect, rect(300, 300, 300, 300));
    assert_eq!(slot(&wide, E).rect, rect(600, 0, 300, 600));

    let tall = state.solve(rect(0, 0, 600, 900)).unwrap();
    assert_eq!(order(&tall), [A, B, C, D, E]);
    assert_eq!(slot(&tall, A).rect, rect(0, 0, 300, 300));
    assert_eq!(slot(&tall, B).rect, rect(0, 300, 300, 300));
    assert_eq!(slot(&tall, C).rect, rect(0, 600, 300, 300));
    assert_eq!(slot(&tall, D).rect, rect(300, 0, 300, 450));
    assert_eq!(slot(&tall, E).rect, rect(300, 450, 300, 450));
}

#[test]
fn odd_work_area_uses_every_unit_outside_gaps_and_redistributes_capped_height() {
    let mut state = layout(&[A, B, C]);
    state.toggle_mode(Mode::Grid);
    state.reserved.left = 2;
    state.reserved.top = 8;
    state.gaps.outer = 5;
    state.gaps.inner = 4;
    state.placement_mut(A).unwrap().limits =
        Limits::new(Size::new(1, 1).unwrap(), Size::new(500, 170).unwrap()).unwrap();
    let plan = state.solve(rect(-20, -30, 645, 493)).unwrap();
    let a = slot(&plan, A).clip.unwrap();
    let b = slot(&plan, B).clip.unwrap();
    let c = slot(&plan, C).clip.unwrap();
    let width = a.size.width();
    assert_eq!(width.abs_diff(c.size.width()), 1);
    assert_eq!(a, rect(-13, -17, width, 170));
    assert_eq!(b, rect(-13, 157, width, 301));
    assert_eq!(c, rect(-9 + width as i32, -17, 629 - width, 475));
}

#[test]
fn capped_columns_yield_space_and_minima_take_precedence_over_gaps() {
    let mut state = layout(&[A, B, C]);
    state.toggle_mode(Mode::Grid);
    state.gaps.inner = 20;
    let output = rect(0, 0, 640, 480);
    let min = Size::new(1, 1).unwrap();
    for id in [A, B] {
        state.placement_mut(id).unwrap().limits =
            Limits::new(min, Size::new(160, 480).unwrap()).unwrap();
    }
    let plan = state.solve(output).unwrap();
    assert_eq!(slot(&plan, A).rect, rect(0, 0, 160, 230));
    assert_eq!(slot(&plan, C).rect, rect(180, 0, 460, 480));

    let fixed = Size::new(476, 480).unwrap();
    state.placement_mut(C).unwrap().limits = Limits::new(fixed, fixed).unwrap();
    let fixed = Size::new(160, 230).unwrap();
    state.placement_mut(B).unwrap().limits = Limits::new(fixed, fixed).unwrap();
    let plan = state.solve(output).unwrap();
    assert_eq!(slot(&plan, B).clip, Some(rect(0, 250, 160, 230)));
    assert_eq!(slot(&plan, C).clip, Some(rect(164, 0, 476, 480)));
}

#[test]
fn one_pixel_goes_to_the_focused_row_in_the_focused_column() {
    let mut state = layout(&[A, B, C, D]);
    state.toggle_mode(Mode::Grid);
    state.gaps.inner = 7;
    state.gaps.outer = 4;
    let fixed = Size::new(80, 60).unwrap();
    state.placement_mut(D).unwrap().limits = Limits::new(fixed, fixed).unwrap();
    assert!(state.focus(D));
    let pixel = rect(-9, 8, 1, 1);
    let plan = state.solve(pixel).unwrap();
    assert_eq!(slot(&plan, D).rect.size, fixed);
    assert_eq!(slot(&plan, D).clip, Some(pixel));
    for id in [A, B, C] {
        assert_eq!(slot(&plan, id).clip, None);
    }
}

#[test]
fn each_order_keeps_its_own_insertion_neighbor_through_close_and_hide() {
    let output = rect(0, 0, 640, 480);
    let mut state = layout(&[A, B, C, D]);
    assert!(state.focus(B));
    state.set_mode(Mode::Master);
    assert!(state.swap_groups(A, C));
    assert!(state.focus(A));
    state.toggle_mode(Mode::Grid);
    assert!(state.swap_groups(A, D));
    assert!(state.focus(D));
    assert_eq!(order(&state.solve(output).unwrap()), [D, B, C, A]);

    state.toggle_mode(Mode::Grid);
    assert_eq!(state.mode(), Mode::Master);
    assert!(state.remove(C));
    assert!(state.insert(E, Limits::default()));
    assert!(!state.insert(E, Limits::default()));
    state.placement_mut(B).unwrap().visible = false;
    assert_eq!(order(&state.solve(output).unwrap()), [A, E, D]);
    state.toggle_mode(Mode::Grid);
    assert_eq!(order(&state.solve(output).unwrap()), [D, E, A]);
    state.placement_mut(B).unwrap().visible = true;
    let restored = state.solve(output).unwrap();
    assert_eq!(order(&restored), [D, E, B, A]);
    assert_eq!(slot(&restored, B).rect, rect(320, 0, 320, 240));
    state.toggle_mode(Mode::Grid);
    assert_eq!(order(&state.solve(output).unwrap()), [B, A, E, D]);
    state.set_mode(Mode::Scroll);
    assert_eq!(order(&state.solve(output).unwrap()), [A, B, E, D]);
    state.toggle_mode(Mode::Grid);
    assert_eq!(state.solve(output).unwrap(), restored);
}

#[test]
fn drops_near_side_edges_still_insert_before_or_after_the_hit_tile() {
    let output = rect(0, 0, 640, 480);
    let mut state = layout(&[A, B, C]);
    state.toggle_mode(Mode::Grid);
    let plan = state.solve(output).unwrap();
    let before = plan.target_at(Point { x: 639, y: 239 }).unwrap();
    assert_eq!((before.window, before.direction), (C, Direction::Up));
    assert!(state.place(A, before));
    let moved = state.solve(output).unwrap();
    assert_eq!(order(&moved), [B, A, C]);
    let after = moved.target_at(Point { x: 320, y: 240 }).unwrap();
    assert_eq!((after.window, after.direction), (C, Direction::Down));
    assert!(state.place(B, after));
    assert_eq!(order(&state.solve(output).unwrap()), [A, C, B]);
}

#[test]
fn grid_rejects_tile_and_stale_strip_grips_but_resizes_floats() {
    let output = rect(0, 0, 640, 480);
    let mut state = layout(&[A, B]);
    let strip = state.solve(output).unwrap();
    let press = Point { x: 319, y: 200 };
    let drag = state.begin_resize(output, slot(&strip, A), press).unwrap();
    state.toggle_mode(Mode::Grid);
    let tile = slot(&state.solve(output).unwrap(), A);
    assert_eq!(tile, slot(&strip, A));
    assert!(state.begin_resize(output, tile, press).is_none());
    assert!(!state.resize(drag, Point { x: 400, y: 200 }));

    let size = Size::new(160, 100).unwrap();
    assert!(state.toggle_floating(A, output, size));
    let float = slot(&state.solve(output).unwrap(), A);
    assert_eq!(float.layer, Layer::Float);
    let grip = state
        .begin_resize(output, float, float.rect.origin)
        .unwrap();
    assert!(state.resize(grip, Point { x: 220, y: 180 }));
    let resized = state.solve(output).unwrap();
    assert_eq!(slot(&resized, A).rect, rect(220, 180, 180, 110));
    assert_eq!(slot(&resized, B).rect, output);
    assert!(state.toggle_floating(A, output, size));
    assert_eq!(slot(&state.solve(output).unwrap(), A), tile);
    state.toggle_mode(Mode::Grid);
    assert_eq!(state.solve(output).unwrap(), strip);
}
