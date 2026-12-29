use yambaru_core::WindowId;
use yambaru_core::geometry::{Point, Rect, Scale, Size};
use yambaru_core::layout::{Direction, Expansion, Layer, Layout, Limits, Mode, Plan, Slot, Target};

const A: WindowId = WindowId::new(4, 1, 1);
const B: WindowId = WindowId::new(4, 2, 1);
const C: WindowId = WindowId::new(4, 3, 1);

fn rect(x: i32, y: i32, w: u32, h: u32) -> Rect {
    Rect {
        origin: Point { x, y },
        size: Size::new(w, h).unwrap(),
    }
}

fn point(x: i32, y: i32) -> Point {
    Point { x, y }
}

fn limits(w: u32, h: u32, max_w: u32, max_h: u32) -> Limits {
    Limits::new(Size::new(w, h).unwrap(), Size::new(max_w, max_h).unwrap()).unwrap()
}

fn layout() -> Layout {
    let mut state = Layout::default();
    for id in [A, B, C] {
        state.insert(id, Limits::default());
    }
    state
}

fn split() -> Layout {
    let mut state = Layout::default();
    state.set_mode(Mode::Split);
    for id in [A, B, C] {
        assert!(state.insert(id, Limits::default()));
        assert!(state.focus(id));
    }
    state
}

fn slot(plan: &Plan, id: WindowId) -> Slot {
    *plan.slots.iter().find(|slot| slot.window == id).unwrap()
}

#[test]
fn actual_accepted_clip_defines_target_zones_and_inward_guides() {
    let accepted = Slot {
        window: A,
        layer: Layer::Tile,
        tab: None,
        rect: rect(-72, -11, 80, 61),
        clip: Some(rect(-3, 2, 9, 7)),
    };
    let mut plan = Plan {
        mode: Mode::Scroll,
        work: None,
        slots: vec![accepted],
    };
    for (p, direction, guide) in [
        (point(-1, 8), Direction::Left, rect(-3, 2, 3, 7)),
        (point(0, 5), Direction::Up, rect(-3, 2, 9, 3)),
        (point(3, 6), Direction::Down, rect(-3, 6, 9, 3)),
        (point(4, 3), Direction::Right, rect(3, 2, 3, 7)),
    ] {
        let target = Some(Target {
            window: A,
            direction,
        });
        assert_eq!(accepted.target_at(Mode::Scroll, p), target);
        assert_eq!(plan.target_at(p), target);
        assert_eq!(accepted.guide(direction), Some(guide));
        for units in [120, 180] {
            let scale = Scale::new(units).unwrap();
            let edge = scale.pixels(guide);
            let clip = scale.pixels(accepted.clip.unwrap());
            assert!(clip.left <= edge.left && edge.right <= clip.right);
            assert!(clip.top <= edge.top && edge.bottom <= clip.bottom);
        }
    }
    assert_eq!(
        accepted
            .target_at(Mode::Master, point(-3, 8))
            .unwrap()
            .direction,
        Direction::Down
    );
    assert_eq!(accepted.target_at(Mode::Scroll, point(6, 2)), None);
    assert_eq!(accepted.target_at(Mode::Scroll, point(5, 9)), None);
    plan.slots.push(Slot {
        layer: Layer::Float,
        ..accepted
    });
    assert_eq!(plan.target_at(point(0, 3)), None);
    let tiny = Slot {
        clip: Some(rect(5, 3, 1, 1)),
        ..accepted
    };
    assert_eq!(tiny.guide(Direction::Right), tiny.clip);
    let far = rect(i32::MAX, 0, 10, 5);
    let extreme = Slot {
        rect: far,
        clip: Some(far),
        ..accepted
    };
    assert_eq!(extreme.guide(Direction::Right), None);
}

#[test]
fn centered_group_respects_rows_keeps_opposite_edge_and_does_not_edit_master() {
    let output = rect(-100, 0, 601, 305);
    let mut state = layout();
    state.set_mode(Mode::Master);
    let master = state.solve(output).unwrap();
    state.set_mode(Mode::Scroll);
    state.center = yambaru_core::layout::Center::Always;
    state.place(
        C,
        Target {
            window: A,
            direction: Direction::Down,
        },
    );
    state.placement_mut(C).unwrap().limits = limits(210, 20, 550, 200);
    state.placement_mut(A).unwrap().limits = limits(150, 10, 380, 300);
    let initial = state.solve(output).unwrap();
    let a = slot(&initial, A);
    assert_eq!(a.rect, rect(50, 0, 300, 153));
    let press = point(51, 36);
    let drag = state.begin_resize(output, a, press).unwrap();
    assert_eq!(drag.edges(), (Direction::Left, None));
    let max = state.preview_resize(drag, point(i32::MIN, 36)).unwrap();
    assert_eq!(max.rect, rect(-30, 0, 380, 153));
    let min = state.preview_resize(drag, point(i32::MAX, 36)).unwrap();
    assert_eq!(min.rect, rect(140, 0, 210, 153));
    assert_eq!(state.preview_resize(drag, press), Some(a));
    assert_eq!(state.solve(output).unwrap(), initial);
    assert!(state.resize(drag, point(80, 36)));
    let applied = state.solve(output).unwrap();
    assert_eq!(slot(&applied, A).rect, rect(79, 0, 271, 153));
    assert_eq!(slot(&applied, C).rect, rect(79, 153, 271, 152));
    assert_eq!(slot(&applied, B), slot(&initial, B));
    assert!(!state.resize(drag, press));
    state.set_mode(Mode::Master);
    state.placement_mut(A).unwrap().limits = Limits::default();
    state.placement_mut(C).unwrap().limits = Limits::default();
    assert_eq!(state.solve(output).unwrap(), master);
    state.set_mode(Mode::Scroll);
    assert_eq!(state.solve(output).unwrap(), applied);
}

#[test]
fn vertical_leading_grip_keeps_the_split_band_bottom_and_respects_both_clients() {
    let output = rect(-300, -100, 335, 641);
    let mut state = layout();
    state.reserved.left = 10;
    state.reserved.top = 20;
    state.gaps.outer = 10;
    state.center = yambaru_core::layout::Center::Always;
    state.placement_mut(A).unwrap().limits = limits(10, 150, 300, 380);
    state.placement_mut(C).unwrap().limits = limits(20, 210, 550, 500);
    let horizontal = state.solve(output).unwrap();
    state.set_mode(Mode::Vertical);
    state.place(
        C,
        Target {
            window: A,
            direction: Direction::Right,
        },
    );
    let original = state.solve(output).unwrap();
    let a = slot(&original, A);
    assert_eq!(a.rect, rect(-280, 80, 153, 300));
    let press = point(-128, 80);
    let grip = state.begin_resize(output, a, press).unwrap();
    assert_eq!(grip.edges(), (Direction::Up, None));
    let max = state
        .preview_resize(grip, point(i32::MAX, i32::MIN))
        .unwrap();
    assert_eq!(max.rect, rect(-280, 0, 153, 380));
    let min = state
        .preview_resize(grip, point(i32::MIN, i32::MAX))
        .unwrap();
    assert_eq!(min.rect, rect(-280, 170, 153, 210));
    assert_eq!(state.preview_resize(grip, press), Some(a));
    assert!(state.resize(grip, point(i32::MAX, 109)));
    let applied = state.solve(output).unwrap();
    assert_eq!(slot(&applied, A).rect, rect(-280, 109, 153, 271));
    assert_eq!(slot(&applied, C).rect, rect(-127, 109, 152, 271));
    assert_eq!(slot(&applied, B), slot(&original, B));
    assert!(!state.resize(grip, press));

    let c = slot(&applied, C);
    let held = state.begin_resize(output, c, point(-127, 379)).unwrap();
    assert_eq!(held.edges(), (Direction::Down, None));
    state.set_mode(Mode::Scroll);
    assert_eq!(state.preview_resize(held, point(-127, 420)), None);
    assert!(!state.resize(held, point(-127, 420)));
    assert_eq!(state.solve(output).unwrap(), horizontal);
    state.set_mode(Mode::Vertical);
    assert_eq!(state.solve(output).unwrap(), applied);
}

#[test]
fn vertical_trailing_grip_uses_the_accepted_clip_and_reversal_keeps_the_fraction() {
    let output = rect(-45, -85, 340, 660);
    let mut state = layout();
    state.set_mode(Mode::Vertical);
    state.center = yambaru_core::layout::Center::Never;
    state.reserved.left = 20;
    state.reserved.top = 40;
    state.reserved.bottom = 20;
    let a = slot(&state.solve(output).unwrap(), A);
    let cropped = Slot {
        clip: Some(rect(50, -20, 25, 91)),
        ..a
    };
    assert!(state.begin_resize(output, cropped, point(50, 71)).is_none());
    let grip = state.begin_resize(output, cropped, point(50, 70)).unwrap();
    assert_eq!(grip.edges(), (Direction::Down, None));
    let max = state
        .preview_resize(grip, point(i32::MIN, i32::MAX))
        .unwrap();
    assert_eq!(max.rect, rect(-25, -45, 320, 600));
    let reversed = point(i32::MAX, 70);
    assert_eq!(state.preview_resize(grip, reversed), Some(a));
    assert!(state.resize(grip, reversed));
    let taller = state.solve(rect(-45, -85, 340, 860)).unwrap();
    assert_eq!(slot(&taller, A).rect, rect(-25, -45, 320, 400));

    let original = state.solve(output).unwrap();
    let grip = state
        .begin_resize(output, slot(&original, A), point(50, 254))
        .unwrap();
    assert!(state.resize(grip, point(i32::MIN, 324)));
    let applied = state.solve(output).unwrap();
    assert_eq!(slot(&applied, A).rect, rect(-25, -45, 320, 370));
    assert_eq!(slot(&applied, B).rect, rect(-25, 325, 320, 300));
}

#[test]
fn master_split_moves_from_either_side_inside_both_clients_limits() {
    let mut state = layout();
    state.set_mode(Mode::Master);
    state.gaps.inner = 7;
    state.placement_mut(A).unwrap().limits = limits(150, 1, 421, 500);
    state.placement_mut(B).unwrap().limits = limits(201, 1, 340, 500);
    state.placement_mut(C).unwrap().limits = limits(191, 1, 350, 500);
    let output = rect(-35, -70, 608, 499);
    let original = state.solve(output).unwrap();
    let left = slot(&original, A);
    let right = slot(&original, B);
    let l = state.begin_resize(output, left, point(-35, 120)).unwrap();
    let r = state.begin_resize(output, right, point(550, 120)).unwrap();
    assert_eq!(l.edges(), (Direction::Right, None));
    assert_eq!(r.edges(), (Direction::Left, None));
    let min = state.preview_resize(l, point(i32::MIN, 100)).unwrap();
    assert_eq!(min.rect.size.width(), 251);
    let max = state.preview_resize(r, point(i32::MAX, 120)).unwrap();
    assert_eq!(max.rect.origin.x, 372);
    assert_eq!(max.rect.size.width(), 201);
    assert_eq!(state.solve(output).unwrap(), original);
    assert!(state.resize(r, point(i32::MAX, 120)));
    let solved = state.solve(output).unwrap();
    assert_eq!(slot(&solved, B), max);
    assert_eq!(slot(&solved, A).rect.size.width(), 400);
    assert_eq!(slot(&solved, C).rect.origin.x, 372);
    let tiny = rect(i32::MIN, 0, 1, 1);
    let first = slot(&state.solve(tiny).unwrap(), A);
    assert!(state.begin_resize(tiny, first, tiny.origin).is_none());
}

#[test]
fn split_grips_move_the_nearest_touching_fork_on_its_own_axis() {
    let mut state = split();
    state.gaps.inner = 7;
    let output = rect(-40, -30, 607, 407);
    let initial = state.solve(output).unwrap();
    let b = slot(&initial, B);
    assert_eq!(b.rect, rect(267, -30, 300, 200));
    assert!(state.begin_resize(output, b, point(266, 80)).is_none());
    let left = state.begin_resize(output, b, point(269, 80)).unwrap();
    let bottom = state.begin_resize(output, b, point(440, 169)).unwrap();
    assert_eq!(left.edges(), (Direction::Left, None));
    assert_eq!(bottom.edges(), (Direction::Down, None));
    let wider = state.preview_resize(left, point(219, i32::MAX)).unwrap();
    assert_eq!(wider.rect, rect(217, -30, 350, 200));
    let narrower = state.preview_resize(left, point(309, i32::MIN)).unwrap();
    assert_eq!(narrower.rect, rect(307, -30, 260, 200));
    assert_eq!(state.solve(output).unwrap(), initial);
    assert!(state.resize(left, point(309, i32::MIN)));
    let moved = state.solve(output).unwrap();
    assert_eq!(slot(&moved, A).rect, rect(-40, -30, 340, 407));
    assert_eq!(slot(&moved, B), narrower);
    let c = slot(&moved, C);
    assert_eq!(c.rect, rect(307, 177, 260, 200));

    let top = state.begin_resize(output, c, point(451, 180)).unwrap();
    assert_eq!(top.edges(), (Direction::Up, None));
    let next = point(i32::MAX, 130);
    let preview = state.preview_resize(top, next).unwrap();
    assert_eq!(preview.rect, rect(307, 127, 260, 250));
    assert!(state.resize(top, next));
    let applied = state.solve(output).unwrap();
    assert_eq!(slot(&applied, A), slot(&moved, A));
    assert_eq!(slot(&applied, B).rect, rect(307, -30, 260, 150));
    assert_eq!(slot(&applied, C), preview);
}

#[test]
fn split_preview_rejects_a_changed_row_even_if_its_width_is_identical() {
    let mut state = split();
    let output = rect(0, 0, 640, 480);
    let before = slot(&state.solve(output).unwrap(), B);
    let grip = state.begin_resize(output, before, point(321, 100)).unwrap();
    assert_eq!(grip.edges(), (Direction::Left, None));
    state.placement_mut(C).unwrap().limits = limits(1, 300, 900, 900);
    let live = state.solve(output).unwrap();
    assert_eq!(slot(&live, B).rect, rect(320, 0, 320, 180));
    let next = point(410, 100);
    assert_eq!(state.preview_resize(grip, next), None);
    assert!(!state.resize(grip, next));
    assert_eq!(state.solve(output).unwrap(), live);
}

#[test]
fn split_grips_ignore_forks_separated_by_client_caps_or_accepted_crops() {
    let mut state = split();
    let output = rect(0, 0, 640, 480);
    assert!(state.place(
        C,
        Target {
            window: A,
            direction: Direction::Down
        }
    ));
    let mut a = slot(&state.solve(output).unwrap(), A);
    assert_eq!(a.rect, rect(0, 0, 320, 240));
    let press = point(98, 10);
    a.clip = Some(rect(0, 0, 100, 240));
    assert_eq!(
        state.begin_resize(output, a, press).unwrap().edges(),
        (Direction::Down, None)
    );
    state.placement_mut(A).unwrap().limits = limits(1, 1, 100, 900);
    let a = slot(&state.solve(output).unwrap(), A);
    let grip = state.begin_resize(output, a, press).unwrap();
    assert_eq!(grip.edges(), (Direction::Down, None));
    assert!(state.resize(grip, point(500, 40)));
    let plan = state.solve(output).unwrap();
    assert_eq!(slot(&plan, A).rect, rect(0, 0, 100, 270));
    assert_eq!(slot(&plan, C).rect, rect(0, 270, 320, 210));
    assert_eq!(slot(&plan, B).rect, rect(320, 0, 320, 480));
}

#[test]
fn split_reversal_preserves_half_and_release_saves_only_the_constrained_ratio() {
    let mut state = split();
    state.gaps.inner = 5;
    state.placement_mut(B).unwrap().limits = limits(1, 80, 900, 900);
    state.placement_mut(C).unwrap().limits = limits(1, 110, 900, 900);
    let output = rect(0, 0, 606, 406);
    let taller = rect(0, 0, 606, 807);
    let b = slot(&state.solve(output).unwrap(), B);
    let press = point(440, 199);
    let grip = state.begin_resize(output, b, press).unwrap();
    let shortest = state
        .preview_resize(grip, point(i32::MAX, i32::MIN))
        .unwrap();
    assert_eq!(shortest.rect, rect(305, 0, 301, 80));
    let end = point(i32::MIN, i32::MAX);
    let tallest = state.preview_resize(grip, end).unwrap();
    assert_eq!(tallest.rect, rect(305, 0, 301, 291));
    assert_eq!(state.preview_resize(grip, press), Some(b));
    assert!(state.resize(grip, press));
    assert_eq!(
        slot(&state.solve(taller).unwrap(), B).rect.size.height(),
        401
    );

    let b = slot(&state.solve(output).unwrap(), B);
    let grip = state.begin_resize(output, b, press).unwrap();
    assert!(state.resize(grip, end));
    assert_eq!(slot(&state.solve(output).unwrap(), B), tallest);
    state.placement_mut(C).unwrap().limits = Limits::default();
    let stretched = state.solve(taller).unwrap();
    assert_eq!(slot(&stretched, B).rect, rect(305, 0, 301, 582));
    assert_eq!(slot(&stretched, C).rect, rect(305, 587, 301, 220));
}

#[test]
fn split_rejects_a_replaced_fork_even_when_the_pressed_tile_has_not_moved() {
    const D: WindowId = WindowId::new(4, 4, 1);
    let mut state = split();
    let output = rect(0, 0, 640, 480);
    let b = slot(&state.solve(output).unwrap(), B);
    let grip = state.begin_resize(output, b, point(480, 239)).unwrap();
    assert!(state.remove(C));
    assert!(state.focus(B));
    assert!(state.insert(D, Limits::default()));
    let replaced = state.solve(output).unwrap();
    assert_eq!(slot(&replaced, B), b);
    let next = point(480, 300);
    assert_eq!(state.preview_resize(grip, next), None);
    assert!(!state.resize(grip, next));
    assert_eq!(state.solve(output).unwrap(), replaced);

    state.placement_mut(A).unwrap().visible = false;
    state.placement_mut(D).unwrap().visible = false;
    let only = slot(&state.solve(output).unwrap(), B);
    assert!(state.begin_resize(output, only, next).is_none());
}

#[test]
fn floating_corner_and_side_preserve_the_opposite_edges_and_work_origin() {
    let output = rect(-300, -100, 600, 401);
    let mut state = layout();
    state.reserved.left = 13;
    state.reserved.top = 23;
    assert!(state.set_float_bounds(A, Some(rect(90, 35, 200, 150))));
    state.placement_mut(A).unwrap().limits = limits(135, 95, 260, 280);
    let original = state.solve(output).unwrap();
    let a = slot(&original, A);
    assert_eq!(a.rect, rect(-197, -42, 200, 150));
    let grip = state.begin_resize(output, a, a.rect.origin).unwrap();
    assert_eq!(grip.edges(), (Direction::Left, Some(Direction::Up)));
    let max = state
        .preview_resize(grip, point(i32::MIN, i32::MIN))
        .unwrap();
    assert_eq!(max.rect, rect(-257, -77, 260, 185));
    let min = state
        .preview_resize(grip, point(i32::MAX, i32::MAX))
        .unwrap();
    assert_eq!(min.rect, rect(-132, 13, 135, 95));
    assert_eq!(state.solve(output).unwrap(), original);
    assert!(state.resize(grip, point(i32::MIN, i32::MIN)));
    assert_eq!(
        state.placement(A).unwrap().float_bounds(),
        Some(rect(30, 0, 260, 185))
    );
    for mode in [Mode::Scroll, Mode::Vertical, Mode::Split] {
        state.set_mode(mode);
        assert_eq!(slot(&state.solve(output).unwrap(), A), max);
        let side = state.begin_resize(output, max, point(-107, 107)).unwrap();
        assert_eq!(side.edges(), (Direction::Down, None));
        let result = state.preview_resize(side, point(i32::MIN, 121)).unwrap();
        assert_eq!(result.rect, rect(-257, -77, 260, 199));
        state.expand(Some((A, Expansion::Fullscreen)));
        assert!(!state.resize(side, point(-107, 121)));
        assert_eq!(
            state.placement(A).unwrap().float_bounds(),
            Some(rect(30, 0, 260, 185))
        );
        state.expand(None);
    }
}

#[test]
fn no_op_on_a_cropped_hit_retains_fraction_and_hidden_or_impossible_grips_fail() {
    let mut state = layout();
    let output = rect(0, 0, 600, 400);
    let original = state.solve(output).unwrap();
    let a = Slot {
        clip: Some(rect(150, 0, 100, 120)),
        ..slot(&original, A)
    };
    assert!(state.begin_resize(output, a, point(250, 50)).is_none());
    let drag = state.begin_resize(output, a, point(249, 50)).unwrap();
    assert_eq!(drag.edges(), (Direction::Right, None));
    assert!(state.resize(drag, point(249, 80)));
    let large = state.solve(rect(0, 0, 800, 400)).unwrap();
    assert_eq!(slot(&large, A).rect.size.width(), 400);
    state.placement_mut(A).unwrap().visible = false;
    assert!(!state.resize(drag, point(256, 50)));
    assert_eq!(state.preview_resize(drag, point(256, 50)), None);
    assert!(
        state
            .begin_resize(rect(i32::MAX, 0, 500, 400), a, a.rect.origin)
            .is_none()
    );
}

#[test]
fn relocating_either_anchor_keeps_the_displayed_pan_and_reveals_minimally() {
    const D: WindowId = WindowId::new(4, 4, 1);
    const E: WindowId = WindowId::new(4, 5, 1);
    let output = rect(-100, 0, 600, 400);
    for (moved, direction, delta, x, neighbor, neighbor_x) in [
        (A, Direction::Right, 0, 200, C, -100),
        (A, Direction::Right, 410, 90, C, -210),
        (E, Direction::Left, 0, -100, C, 200),
        (E, Direction::Left, -410, 10, C, 310),
    ] {
        let mut state = layout();
        state.center = yambaru_core::layout::Center::Never;
        state.insert(D, Limits::default());
        state.insert(E, Limits::default());
        state.focus(moved);
        state.solve(output).unwrap();
        assert_eq!(state.clamp_pan(output, delta), Some(delta));
        state.place(
            moved,
            Target {
                window: C,
                direction,
            },
        );
        state.reveal(moved, delta);
        let solved = state.solve(output).unwrap();
        assert_eq!(slot(&solved, moved).rect, rect(x, 0, 300, 400));
        let adjacent = slot(&solved, neighbor);
        assert_eq!(adjacent.rect, rect(neighbor_x, 0, 300, 400));
        assert_eq!(adjacent.clip, adjacent.rect.intersection(output));
        assert_eq!(state.solve(output).unwrap(), solved);
    }
}

#[test]
fn confirmed_move_reveals_from_the_preview_without_recentering_or_drift() {
    let mut state = layout();
    let output = rect(0, 0, 600, 400);
    state.solve(output).unwrap();
    state.place(
        A,
        Target {
            window: C,
            direction: Direction::Right,
        },
    );
    state.reveal(A, 450);
    let applied = state.solve(output).unwrap();
    assert_eq!(slot(&applied, A).rect, rect(300, 0, 300, 400));
    assert_eq!(slot(&applied, C).rect, rect(0, 0, 300, 400));
    assert_eq!(state.solve(output).unwrap(), applied);
    state.place(
        A,
        Target {
            window: B,
            direction: Direction::Left,
        },
    );
    state.reveal(A, 0);
    assert!(state.solve(rect(i32::MAX, 0, 600, 400)).is_err());
    let reversed = state.solve(output).unwrap();
    assert_eq!(slot(&reversed, A).rect, rect(0, 0, 300, 400));
    assert_eq!(state.solve(output).unwrap(), reversed);
}

#[test]
fn accepted_pan_preserves_signed_origins_even_for_invisible_columns() {
    for (x, focus, delta, edge, expected) in [
        (i32::MIN + 100, A, 300, A, i32::MIN),
        (i32::MAX - 400, C, -300, C, i32::MAX),
    ] {
        let mut state = layout();
        state.center = yambaru_core::layout::Center::Never;
        state.focus(focus);
        let output = rect(x, 0, 600, 400);
        let before = state.solve(output).unwrap();
        let movement = state.clamp_pan(output, delta).unwrap();
        assert_eq!(movement, delta.signum() * 100);
        assert_eq!(state.solve(output).unwrap(), before);
        state.pan(delta);
        let shifted = state.solve(output).unwrap();
        assert_eq!(slot(&shifted, edge).rect.origin.x, expected);
        assert_eq!(state.clamp_pan(output, delta), Some(0));
        state.pan(-movement);
        assert_eq!(state.solve(output).unwrap(), before);
    }
}

#[test]
fn autoscroll_clamps_to_actual_centered_edges_then_reverses_immediately() {
    let mut state = layout();
    let output = rect(-10, 0, 603, 400);
    let original = state.solve(output).unwrap();
    assert_eq!(state.clamp_pan(output, i32::MIN), Some(0));
    let end = state.clamp_pan(output, i32::MAX).unwrap();
    assert_eq!(end, 451);
    assert_eq!(state.clamp_pan(output, end + 1), Some(end));
    assert_eq!(state.clamp_pan(output, end - 1), Some(end - 1));
    assert_eq!(state.solve(output).unwrap(), original);
    state.pan(end);
    let last = slot(&state.solve(output).unwrap(), C);
    assert_eq!(last.rect.right(), output.right());
    assert_eq!(state.clamp_pan(output, 1), Some(0));
    assert_eq!(state.clamp_pan(output, -1), Some(-1));
    state.set_mode(Mode::Master);
    assert_eq!(state.clamp_pan(output, 1), None);
    state.set_mode(Mode::Scroll);
    state.expand(Some((A, Expansion::Maximized)));
    assert_eq!(state.clamp_pan(output, -10), None);
}
