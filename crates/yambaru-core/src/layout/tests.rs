use super::*;
use crate::geometry::{Point, Scale};

mod columns;
mod deck;
mod heights;
mod replacement;
mod split;
mod tabs;
mod vertical;

const A: WindowId = WindowId::new(1, 1, 1);
const B: WindowId = WindowId::new(1, 2, 1);
const C: WindowId = WindowId::new(1, 3, 1);
const D: WindowId = WindowId::new(1, 4, 1);

fn rect(x: i32, y: i32, width: u32, height: u32) -> Rect {
    Rect {
        origin: Point { x, y },
        size: Size::new(width, height).unwrap(),
    }
}

fn layout(ids: &[WindowId]) -> Layout {
    let mut layout = Layout::default();
    for &id in ids {
        assert!(layout.insert(id, Limits::default()));
    }
    layout
}

fn logical(width: u32) -> Width {
    Width::Logical(NonZeroU32::new(width).unwrap())
}

fn at(window: WindowId, direction: Direction) -> Target {
    Target { window, direction }
}

fn slot(plan: &Plan, id: WindowId) -> Slot {
    *plan.slots.iter().find(|s| s.window == id).unwrap()
}

fn order(plan: &Plan) -> Vec<WindowId> {
    plan.slots.iter().map(|s| s.window).collect()
}

#[test]
fn shared_placement_keeps_independent_widths_and_common_pixel_edges() {
    let mut first = layout(&[A, B]);
    let mut second = layout(&[C, A]);
    second.set_mode(Mode::Master);
    let output = rect(-500, 3, 1001, 701);
    let before = first.solve(output).unwrap();
    assert_eq!(slot(&before, A).rect, rect(-500, 3, 500, 701));
    let other = second.solve(rect(-456, 8, 907, 803)).unwrap();
    assert_eq!(slot(&other, A).rect, rect(-3, 8, 454, 803));
    for units in [120, 180] {
        let scale = Scale::new(units).unwrap();
        let left = scale.pixels(slot(&other, C).clip.unwrap());
        let right = scale.pixels(slot(&other, A).clip.unwrap());
        assert_eq!(left.right, right.left);
        assert_eq!(right.right - left.left, scale.edge(451) - scale.edge(-456));
    }
    second.remove(A);
    let alone = second.solve(rect(-456, 8, 907, 803)).unwrap();
    assert_eq!(slot(&alone, C).rect.size.width(), 907);
    assert_eq!(first.solve(output).unwrap(), before);
}

#[test]
fn split_expel_and_fit_recover_each_members_preset() {
    let mut state = layout(&[A, B]);
    let output = rect(0, 0, 900, 601);
    state.set_width(A, logical(270));
    state.set_width(B, Width::Fraction(Ratio::new(1, 3).unwrap()));
    assert!(state.place(B, at(A, Direction::Up)));
    let split = state.solve(output).unwrap();
    assert_eq!(slot(&split, B).rect, rect(0, 0, 270, 301));
    assert_eq!(slot(&split, A).rect, rect(0, 301, 270, 300));
    assert_eq!(split.neighbor(A, Direction::Up), Some(B));
    state.toggle_fit(B);
    assert_eq!(
        slot(&state.solve(output).unwrap(), A).rect.size.width(),
        900
    );
    state.toggle_fit(A);
    assert_eq!(state.solve(output).unwrap(), split);
    state.place(B, at(A, Direction::Right));
    let wide = state.solve(rect(0, 0, 1200, 601)).unwrap();
    assert_eq!(slot(&wide, A).rect.size.width(), 270);
    assert_eq!(slot(&wide, B).rect, rect(270, 0, 400, 601));
    state.toggle_fit(B);
    state.focus(B);
    assert_eq!(slot(&state.solve(output).unwrap(), B).rect, output);
    state.toggle_fit(B);
    assert_eq!(
        slot(&state.solve(output).unwrap(), B).rect.size.width(),
        300
    );
}

#[test]
fn sizing_keeps_automatic_centering_and_a_deliberate_pan_distinct() {
    let mut state = layout(&[A, B, C, D]);
    let output = rect(0, 0, 900, 600);
    state.place(B, at(A, Direction::Down));
    state.focus(A);
    let initial = state.solve(output).unwrap();
    assert_eq!(slot(&initial, A).rect, rect(225, 0, 450, 300));
    assert!(state.edit_column(A, ColumnEdit::ToggleFit, |_| true));
    assert_eq!(
        slot(&state.solve(output).unwrap(), A).rect,
        rect(0, 0, 900, 300)
    );
    assert!(state.edit_column(A, ColumnEdit::ToggleFit, |_| true));
    assert_eq!(state.solve(output).unwrap(), initial);
    assert!(state.edit_column(A, ColumnEdit::CycleWidth, |_| true));
    assert_eq!(
        slot(&state.solve(output).unwrap(), A).rect,
        rect(150, 0, 600, 300)
    );

    state.pan(75);
    let panned = state.solve(output).unwrap();
    assert_eq!(slot(&panned, A).rect, rect(75, 0, 600, 300));
    assert!(state.edit_column(A, ColumnEdit::CycleHeight, |_| true));
    assert_eq!(
        slot(&state.solve(output).unwrap(), A).rect,
        rect(75, 0, 600, 400)
    );
    assert!(state.edit_column(A, ColumnEdit::ResetHeight, |_| true));
    assert_eq!(state.solve(output).unwrap(), panned);
    assert!(state.edit_column(A, ColumnEdit::CycleWidth, |_| true));
    assert_eq!(
        slot(&state.solve(output).unwrap(), A).rect,
        rect(75, 0, 300, 300)
    );
}

#[test]
fn rejecting_a_fit_preserves_the_rows_own_width_after_leaving_a_fitted_group() {
    let output = rect(0, 0, 600, 300);
    let mut state = layout(&[A, B, C]);
    assert!(state.place(B, at(A, Direction::Down)));
    assert!(state.edit_column(A, ColumnEdit::ToggleFit, |_| true));
    assert!(state.remove(B));
    assert_eq!(
        slot(&state.solve(output).unwrap(), A).rect.size.width(),
        600
    );

    // The remaining singleton still remembers its original half-width.
    let geometry = rect(0, 0, 1350, 450);
    state.set_client(
        A,
        Limits::new(Size::new(1, 750).unwrap(), Size::new(1500, 750).unwrap()).unwrap(),
        Some(geometry),
    );
    let visible = |rect, clip| crate::presented::Fit::new(geometry, rect, clip).is_some();
    assert!(!state.activate_edge(A, Direction::Right, output, Some((A, visible))));
    assert_eq!(
        slot(&state.solve(output).unwrap(), A).rect.size.width(),
        600
    );
    assert!(state.place(A, at(C, Direction::Right)));
    assert_eq!(
        slot(&state.solve(output).unwrap(), A).rect.size.width(),
        300
    );
}

#[test]
fn unstack_after_pan_shows_both_columns_when_their_resolved_widths_fit() {
    let output = rect(0, 0, 800, 400);
    for width in [400, 690, 800] {
        let mut state = layout(&[A, B, C, D]);
        state.center = Center::Never;
        state.gaps.inner = 10;
        state.placement_mut(A).unwrap().limits =
            Limits::new(Size::new(1, 1).unwrap(), Size::new(100, 400).unwrap()).unwrap();
        state.set_width(B, logical(width));
        state.place(B, at(A, Direction::Down));
        state.focus(B);
        state.pan(200);
        let before = state.solve(output).unwrap();
        assert_eq!(slot(&before, B).rect.origin.x, -200);

        assert!(state.edit_column(B, ColumnEdit::Unstack, |_| true));
        let plan = state.solve(output).unwrap();
        if width == 800 {
            assert_eq!(slot(&plan, B).clip, Some(output));
            assert_eq!(slot(&plan, A).clip, None);
        } else {
            assert_eq!(slot(&plan, A).clip, Some(rect(0, 0, 100, 400)));
            assert_eq!(slot(&plan, B).clip, Some(rect(110, 0, width, 400)));
        }
        assert_eq!(state.solve(output).unwrap(), plan);
    }
}

#[test]
fn switching_keeps_orders_groups_and_anchor_by_surviving_identity() {
    let mut state = layout(&[A, B, C]);
    let output = rect(0, 0, 500, 600);
    state.center = Center::Never;
    state.set_width(A, logical(400));
    state.set_width(B, logical(400));
    state.place(C, at(B, Direction::Down));
    state.focus(B);
    state.solve(output).unwrap();
    state.pan(-55);
    let before = state.solve(output).unwrap();
    assert_eq!(slot(&before, B).rect.origin.x, 155);
    state.set_mode(Mode::Master);
    state.masters = NonZeroUsize::new(2).unwrap();
    state.ratio = Ratio::new(3, 5).unwrap();
    state.swap_groups(A, C);
    state.focus(C);
    state.insert(D, Limits::default());
    assert!(!state.insert(D, Limits::default()));
    let master = state.solve(output).unwrap();
    assert_eq!(order(&master), [C, D, B, A]);
    assert_eq!(slot(&master, C).rect, rect(0, 0, 300, 300));
    assert_eq!(slot(&master, B).rect, rect(300, 0, 200, 300));
    state.set_mode(Mode::Scroll);
    let restored = state.solve(output).unwrap();
    assert_eq!(order(&restored), [A, B, C, D]);
    assert_eq!(slot(&restored, B), slot(&before, B));
    assert_eq!(slot(&restored, C), slot(&before, C));
    state.set_mode(Mode::Master);
    assert_eq!(state.solve(output).unwrap(), master);
    state.remove(B);
    state.set_mode(Mode::Scroll);
    let after = state.solve(output).unwrap();
    assert_eq!(order(&after), [A, C, D]);
    assert_eq!(slot(&after, C).rect, rect(155, 0, 400, 600));
    assert!(!state.place(C, at(B, Direction::Down)));
    assert_eq!(state.solve(output).unwrap(), after);
}

#[test]
fn monocle_preserves_the_grid_and_its_master_return_path() {
    let mut state = layout(&[A, B, C, D]);
    let output = rect(-10, 5, 600, 420);
    state.reserved.top = 20;
    state.gaps.outer = 9;
    state.gaps.single = Some(4);
    state.set_mode(Mode::Master);
    state.swap_groups(A, B);
    state.focus(A);
    let master = state.solve(output).unwrap();
    state.toggle_mode(Mode::Grid);
    state.swap_groups(B, C);
    state.focus(C);
    let grid = state.solve(output).unwrap();

    state.toggle_mode(Mode::Monocle);
    state.swap_groups(A, D);
    let stack = state.solve(output).unwrap();
    assert_eq!(order(&stack), [D, B, C, A]);
    assert_eq!(slot(&stack, C).clip, Some(rect(-6, 29, 592, 392)));
    assert_eq!(stack.target_at(Point { x: 4, y: 96 }).unwrap().window, C);
    assert_eq!(stack.neighbor(C, Direction::Left), Some(B));
    assert_eq!(stack.neighbor(C, Direction::Right), Some(A));
    assert_eq!(stack.neighbor(C, Direction::Down), None);
    state.focus(A);
    state.toggle_mode(Mode::Monocle);
    assert_eq!(state.solve(output).unwrap(), grid);
    state.toggle_mode(Mode::Grid);
    assert_eq!(state.solve(output).unwrap(), master);

    // Change membership while the stack is inactive. Its successor and
    // insertion point need not agree with either other layout's.
    state.remove(A);
    state.insert(A, Limits::default());
    state.toggle_mode(Mode::Monocle);
    let reopened = state.solve(output).unwrap();
    assert_eq!(order(&reopened), [D, B, C, A]);
    assert_eq!(slot(&reopened, C).clip, Some(rect(-6, 29, 592, 392)));
    assert_eq!(reopened.neighbor(C, Direction::Right), Some(A));
    state.toggle_mode(Mode::Monocle);
    assert_eq!(state.mode(), Mode::Master);
}

#[test]
fn focus_reveal_centering_lone_rule_and_clipped_drop_zones() {
    let mut state = layout(&[A]);
    let output = rect(0, 0, 600, 400);
    state.center = Center::Always;
    assert_eq!(slot(&state.solve(output).unwrap(), A).rect.origin.x, 0);
    state.center_lone = true;
    assert_eq!(slot(&state.solve(output).unwrap(), A).rect.origin.x, 150);
    state.focus(A);
    state.insert(B, Limits::default());
    assert_eq!(slot(&state.solve(output).unwrap(), A).rect.origin.x, 150);
    state.center = Center::Overflow;
    assert_eq!(slot(&state.solve(output).unwrap(), A).rect.origin.x, 0);
    state.insert(C, Limits::default());
    let plan = state.solve(output).unwrap();
    assert_eq!(order(&plan), [A, C, B]);
    assert_eq!(slot(&plan, A).rect.origin.x, 150);
    assert_eq!(slot(&plan, C).clip, Some(rect(450, 0, 150, 400)));
    assert_eq!(slot(&plan, B).clip, None);
    assert_eq!(plan.neighbor(C, Direction::Right), Some(B));
    assert_eq!(
        plan.target_at(Point { x: 450, y: 12 }),
        Some(at(C, Direction::Left))
    );
    assert_eq!(
        plan.target_at(Point { x: 520, y: 200 }),
        Some(at(C, Direction::Down))
    );
    assert_eq!(
        plan.target_at(Point { x: 599, y: 12 }),
        Some(at(C, Direction::Right))
    );
    assert_eq!(plan.target_at(Point { x: 600, y: 12 }), None);
    state.center = Center::Never;
    state.focus(B);
    assert_eq!(slot(&state.solve(output).unwrap(), B).rect.origin.x, 300);
}

#[test]
fn panels_single_gap_floats_and_expansion_restore_logical_positions() {
    let mut state = layout(&[A, B]);
    let large = rect(-100, 10, 1000, 600);
    state.reserved = Insets {
        left: 20,
        top: 30,
        ..Insets::default()
    };
    state.gaps = Gaps {
        outer: 10,
        inner: 5,
        single: Some(0),
    };
    state.placement_mut(B).unwrap().floating = Some(rect(720, 460, 200, 90));
    let original = state.solve(large).unwrap();
    assert_eq!(slot(&original, A).rect, rect(-80, 40, 490, 570));
    assert_eq!(slot(&original, B).rect, rect(640, 500, 200, 90));
    let small = rect(10, 30, 200, 100);
    let clamped = state.solve(small).unwrap();
    assert_eq!(slot(&clamped, B).clip, Some(rect(178, 98, 32, 32)));
    assert_eq!(clamped.target_at(Point { x: 179, y: 99 }), None);
    state.expand(Some((B, Expansion::Maximized)));
    let max = state.solve(small).unwrap();
    assert_eq!(slot(&max, B).rect, rect(30, 60, 180, 70));
    assert_eq!(order(&max), [B]);
    state.expand(Some((B, Expansion::Fullscreen)));
    assert_eq!(slot(&state.solve(small).unwrap(), B).rect, small);
    state.expand(None);
    assert_eq!(state.solve(large).unwrap(), original);
    state.placement_mut(B).unwrap().floating = None;
    state.center = Center::Never;
    let tiled = state.solve(large).unwrap();
    assert_eq!(slot(&tiled, A).rect, rect(-70, 50, 480, 550));
    assert_eq!(slot(&tiled, B).rect.origin.x, 415);
}

#[test]
fn floating_preserves_both_layouts_and_restores_the_last_unclipped_request() {
    let mut state = layout(&[A, B, C]);
    let output = rect(-825, 11, 825, 632);
    state.reserved.left = 24;
    state.reserved.top = 31;
    let client = Size::new(321, 600).unwrap();
    state.set_mode(Mode::Master);
    state.focus(C);
    let master = state.solve(output).unwrap();
    state.set_mode(Mode::Scroll);
    state.set_width(A, logical(257));
    state.place(B, at(A, Direction::Down));
    state.focus(B);
    let grouped = state.solve(output).unwrap();
    assert!(state.toggle_floating(B, output, client));
    let plan = state.solve(output).unwrap();
    assert_eq!(order(&plan), [A, C, B]);
    assert_eq!(slot(&plan, B).rect, rect(-561, 117, 321, 450));
    assert_eq!(slot(&plan, A).rect, rect(-801, 42, 257, 601));

    // A move and resize write a new request. Toggling on a smaller output
    // must not overwrite it with the visible title-bar handle.
    let requested = rect(480, 425, 218, 143);
    state.placement_mut(B).unwrap().floating = Some(requested);
    let small = rect(11, -40, 150, 121);
    let visible = slot(&state.solve(small).unwrap(), B).clip.unwrap();
    assert_eq!(visible, rect(129, 49, 32, 32));
    assert!(state.toggle_floating(B, small, visible.size));
    assert_eq!(state.solve(output).unwrap(), grouped);
    state.set_mode(Mode::Master);
    assert_eq!(state.solve(output).unwrap(), master);
    assert!(state.toggle_floating(B, output, client));
    assert_eq!(
        slot(&state.solve(output).unwrap(), B).rect,
        rect(-321, 467, 218, 143)
    );
    assert!(state.toggle_floating(B, output, client));
    state.remove(B);
    state.insert(B, Limits::default());
    assert!(state.toggle_floating(B, output, client));
    assert_eq!(
        slot(&state.solve(output).unwrap(), B).rect,
        rect(-561, 117, 321, 450)
    );
}

#[test]
fn pins_keep_their_own_stack_and_restore_their_underlying_layers() {
    let mut state = layout(&[A, B, C, D]);
    let output = rect(-300, 10, 800, 600);
    state.reserved.top = 40;
    let size = Size::new(400, 420).unwrap();
    let bounds = rect(10, 20, 180, 160);
    assert!(state.set_float_bounds(A, Some(bounds)));
    assert!(state.toggle_floating(C, output, size));
    assert!(state.toggle_always_on_top(A, output, size));
    assert!(state.toggle_always_on_top(B, output, size));
    state.focus(C);
    let plan = state.solve(output).unwrap();
    assert_eq!(order(&plan), [D, C, A, B]);
    assert_eq!(slot(&plan, A).rect, rect(-290, 70, 180, 160));
    assert_eq!(slot(&plan, B).rect, rect(-100, 120, 400, 420));
    state.focus(A);
    assert_eq!(order(&state.solve(output).unwrap()), [D, C, B, A]);

    for kind in [Expansion::Maximized, Expansion::Fullscreen] {
        assert!(state.expand(Some((D, kind))));
        assert!(!state.expand(Some((B, kind))));
        assert!(!state.toggle_always_on_top(D, output, size));
        let expanded = state.solve(output).unwrap();
        assert_eq!(order(&expanded), [D, B, A]);
        assert_eq!(slot(&expanded, A), slot(&plan, A));
        let b = slot(&expanded, B);
        assert_eq!(b, slot(&plan, B));
        let resize = state.begin_resize(output, b, b.rect.origin).unwrap();
        assert_eq!(
            state
                .preview_resize(resize, Point { x: 0, y: 180 })
                .unwrap()
                .rect,
            rect(0, 180, 300, 360)
        );
        assert_eq!(state.expansion(), Some((D, kind)));
    }
    state.placement_mut(A).unwrap().visible = false;
    assert_eq!(order(&state.solve(output).unwrap()), [D, B]);
    state.placement_mut(A).unwrap().visible = true;
    assert!(state.toggle_always_on_top(B, output, size));
    assert_eq!(order(&state.solve(output).unwrap()), [D, A]);
    assert!(state.toggle_always_on_top(A, output, size));
    state.expand(None);
    assert_eq!(order(&state.solve(output).unwrap()), [B, D, C, A]);
    assert_eq!(state.placement(A).unwrap().float_bounds(), Some(bounds));
    assert_eq!(state.placement(B).unwrap().float_bounds(), None);
    assert!(state.toggle_always_on_top(A, output, size));
    assert!(state.toggle_floating(A, output, size));
    assert!(!state.always_on_top(A));
    assert_eq!(state.placement(A).unwrap().float_bounds(), None);
    assert!(state.toggle_always_on_top(A, output, size));
    assert_eq!(state.placement(A).unwrap().float_bounds(), Some(bounds));
    assert!(state.set_float_bounds(A, None));
    assert!(!state.always_on_top(A));
}

#[test]
fn initial_pin_over_an_expansion_returns_to_an_ordinary_float() {
    let output = rect(-300, 10, 800, 600);
    let bounds = rect(10, 20, 180, 160);
    for kind in [Expansion::Maximized, Expansion::Fullscreen] {
        let mut state = layout(&[A, B]);
        state.reserved.top = 40;
        assert!(state.expand(Some((A, kind))));
        let resident = state.solve(output).unwrap();
        assert!(state.insert(C, Limits::default()));
        assert!(!state.toggle_always_on_top(C, output, bounds.size));
        assert!(state.set_pinned_bounds(C, rect(0, 0, 120, 80)));
        assert!(state.set_pinned_bounds(C, bounds));
        let plan = state.solve(output).unwrap();
        assert_eq!(order(&plan), [A, C]);
        assert_eq!(slot(&plan, A), slot(&resident, A));
        let pin = slot(&plan, C);
        assert_eq!(pin.layer, Layer::Float);
        assert_eq!(pin.rect, rect(-290, 70, 180, 160));
        assert_eq!(pin.clip, Some(pin.rect));

        assert!(state.toggle_always_on_top(C, output, bounds.size));
        assert!(!state.always_on_top(C));
        assert_eq!(state.expansion(), Some((A, kind)));
        assert_eq!(state.solve(output).unwrap(), resident);
        assert!(state.expand(None));
        let ordinary = state.solve(output).unwrap();
        assert_eq!(order(&ordinary), [A, B, C]);
        assert_eq!(slot(&ordinary, C), pin);
    }
}

#[test]
fn initial_pin_rejects_missing_expanded_and_summoned_windows_without_moving_them() {
    let mut state = layout(&[A, B]);
    let output = rect(0, 0, 800, 600);
    let bounds = rect(40, 30, 220, 180);
    assert!(state.expand(Some((A, Expansion::Fullscreen))));
    state.scratchpad = Some((B, rect(10, 20, 300, 200)));
    let original = state.solve(output).unwrap();
    for id in [A, B, C] {
        assert!(!state.set_pinned_bounds(id, bounds));
        assert!(!state.always_on_top(id));
    }
    assert_eq!(state.solve(output).unwrap(), original);
    state.scratchpad = None;
    assert!(state.expand(None));
    let restored = state.solve(output).unwrap();
    assert_eq!(slot(&restored, A).layer, Layer::Tile);
    assert_eq!(slot(&restored, B).layer, Layer::Tile);
}

#[test]
fn floating_respects_constraints_visibility_and_the_available_work_area() {
    let mut state = layout(&[A, B]);
    let output = rect(5, 30, 401, 201);
    let client = output.size;
    let fixed = Size::new(320, 75).unwrap();
    state.placement_mut(A).unwrap().limits = Limits::new(fixed, fixed).unwrap();
    assert!(!state.toggle_floating(C, output, client));
    state.placement_mut(A).unwrap().visible = false;
    assert!(!state.toggle_floating(A, output, client));
    state.placement_mut(A).unwrap().visible = true;
    state.reserved.top = 201;
    assert!(!state.toggle_floating(A, output, client));
    state.reserved.top = 0;
    for (id, kind) in [(B, Expansion::Maximized), (A, Expansion::Fullscreen)] {
        state.expand(Some((id, kind)));
        assert!(!state.toggle_floating(A, output, client));
        assert_eq!(state.expansion(), Some((id, kind)));
    }
    state.expand(None);
    assert!(state.toggle_floating(A, output, client));
    assert_eq!(
        slot(&state.solve(output).unwrap(), A).rect,
        rect(45, 93, 320, 75)
    );
    let tiny = rect(-1, -1, 1, 1);
    assert!(state.toggle_floating(B, tiny, client));
    let plan = state.solve(tiny).unwrap();
    assert_eq!(order(&plan), [A, B]);
    assert_eq!(slot(&plan, B).rect, tiny);
}

#[test]
fn retiling_reveals_the_old_column_even_after_panning_away() {
    let mut state = layout(&[A, B, C, D]);
    let output = rect(0, 0, 600, 400);
    state.center = Center::Never;
    state.focus(D);
    let tiled = state.solve(output).unwrap();
    assert!(state.toggle_floating(D, output, slot(&tiled, D).rect.size));
    state.pan(-600);
    assert_eq!(
        slot(&state.solve(output).unwrap(), A)
            .clip
            .unwrap()
            .origin
            .x,
        0
    );
    assert!(state.toggle_floating(D, output, output.size));
    assert_eq!(state.solve(output).unwrap(), tiled);
}

#[test]
fn simulation_returns_to_float_bounds_and_does_not_replace_a_neighbors_expansion() {
    let mut state = layout(&[A, B]);
    let output = rect(0, 0, 800, 560);
    state.reserved.top = 24;
    state.placement_mut(B).unwrap().floating = Some(rect(10, 18, 300, 211));
    let ordinary = state.solve(output).unwrap();
    for kind in [Expansion::Maximized, Expansion::Fullscreen] {
        assert!(state.expand(Some((B, kind))));
        assert!(!state.simulated_fullscreen(B));
        assert_eq!(state.client_expansion(B), Some(kind));
        assert!(state.set_simulated_fullscreen(B, true));
        assert_eq!(state.expansion(), None);
        assert_eq!(state.client_expansion(B), Some(Expansion::Fullscreen));
        assert_eq!(state.solve(output).unwrap(), ordinary);
    }
    state.expand(Some((A, Expansion::Maximized)));
    state.set_simulated_fullscreen(B, false);
    assert_eq!(state.client_expansion(B), None);
    assert_eq!(state.expansion(), Some((A, Expansion::Maximized)));
    assert_eq!(
        slot(&state.solve(output).unwrap(), A).rect,
        rect(0, 24, 800, 536)
    );
    state.expand(None);
    assert_eq!(state.solve(output).unwrap(), ordinary);
}

#[test]
fn constrained_rows_redistribute_and_impossible_minima_clip_without_overlap() {
    let mut state = layout(&[A, B, C]);
    let output = rect(0, 0, 200, 200);
    state.place(B, at(A, Direction::Down));
    state.place(C, at(B, Direction::Down));
    let limits =
        |min, max| Limits::new(Size::new(1, min).unwrap(), Size::new(500, max).unwrap()).unwrap();
    state.placement_mut(A).unwrap().limits = limits(100, 200);
    state.placement_mut(B).unwrap().limits = limits(10, 20);
    let plan = state.solve(output).unwrap();
    assert_eq!(slot(&plan, A).rect, rect(0, 0, 100, 100));
    assert_eq!(slot(&plan, B).rect, rect(0, 100, 100, 20));
    assert_eq!(slot(&plan, C).rect, rect(0, 120, 100, 80));
    state.gaps.inner = u32::MAX;
    state.gaps.outer = u32::MAX;
    state.focus(C);
    let tiny = state.solve(rect(-1, -1, 1, 1)).unwrap();
    assert_eq!(slot(&tiny, A).rect.size.height(), 100);
    assert_eq!(slot(&tiny, A).clip, None);
    assert_eq!(slot(&tiny, B).clip, None);
    assert_eq!(slot(&tiny, C).clip, Some(rect(-1, -1, 1, 1)));
    state.reserved.left = u32::MAX;
    assert_eq!(state.solve(output).unwrap().work, None);
    state.expand(Some((A, Expansion::Fullscreen)));
    assert_eq!(slot(&state.solve(output).unwrap(), A).clip, Some(output));
}

#[test]
fn extreme_master_ratio_and_constraints_do_not_cross_clips() {
    let mut state = layout(&[A, B]);
    state.set_mode(Mode::Master);
    state.ratio = Ratio::new(u32::MAX - 1, u32::MAX).unwrap();
    state.gaps.inner = u32::MAX;
    let size = Size::new(i32::MAX as u32, i32::MAX as u32).unwrap();
    for id in [A, B] {
        state.placement_mut(id).unwrap().limits = Limits::new(size, size).unwrap();
    }
    let plan = state.solve(rect(0, 0, 3, 2)).unwrap();
    assert_eq!(slot(&plan, A).clip, Some(rect(0, 0, 2, 2)));
    assert_eq!(slot(&plan, B).clip, Some(rect(2, 0, 1, 2)));
    state.focus(B);
    let narrow = state.solve(rect(0, 0, 1, 1)).unwrap();
    assert_eq!(slot(&narrow, A).clip, None);
    assert_eq!(slot(&narrow, B).clip, Some(rect(0, 0, 1, 1)));
}

#[test]
fn raising_overlapping_floats_preserves_manual_pan_and_blocks_tile_drops() {
    let mut state = layout(&[A, B, C, D]);
    let output = rect(0, 0, 500, 500);
    state.set_width(A, logical(400));
    state.set_width(B, logical(400));
    for id in [C, D] {
        state.placement_mut(id).unwrap().floating = Some(rect(100, 100, 200, 200));
    }
    state.pan(135);
    let before = state.solve(output).unwrap();
    assert_eq!(order(&before), [A, B, C, D]);
    state.focus(C);
    let after = state.solve(output).unwrap();
    assert_eq!(order(&after), [A, B, D, C]);
    assert_eq!(slot(&before, A), slot(&after, A));
    assert_eq!(after.target_at(Point { x: 101, y: 101 }), None);
    assert_eq!(
        after.target_at(Point { x: 101, y: 99 }),
        Some(at(A, Direction::Up))
    );
}

#[test]
fn exchanged_groups_keep_rows_and_geometric_ties_use_stable_ids() {
    let mut state = layout(&[A, C, B]);
    state.place(B, at(C, Direction::Down));
    let output = rect(0, 0, 600, 500);
    let plan = state.solve(output).unwrap();
    assert_eq!(plan.neighbor(A, Direction::Right), Some(B));
    state.swap_groups(A, B);
    let swapped = state.solve(output).unwrap();
    assert_eq!(order(&swapped), [C, B, A]);
    assert_eq!(swapped.neighbor(A, Direction::Left), Some(B));
    assert_eq!(swapped.neighbor(C, Direction::Down), Some(B));
    state.set_mode(Mode::Master);
    assert_eq!(order(&state.solve(output).unwrap()), [A, C, B]);
}

#[test]
fn surviving_tiled_sibling_keeps_the_anchor_on_close_hide_or_float() {
    let last = WindowId::new(1, 5, 1);
    let output = rect(0, 0, 500, 600);
    for change in ["close", "hide", "float"] {
        let mut state = layout(&[A, B, C, D, last]);
        for id in [A, B, last] {
            state.set_width(id, logical(400));
        }
        state.place(C, at(B, Direction::Down));
        state.place(D, at(C, Direction::Down));
        state.placement_mut(B).unwrap().visible = false;
        state.pan(450);
        assert_eq!(slot(&state.solve(output).unwrap(), D).rect.origin.x, -50);
        match change {
            "close" => assert!(state.remove(C)),
            "hide" => state.placement_mut(C).unwrap().visible = false,
            _ => state.placement_mut(C).unwrap().floating = Some(rect(5, 5, 100, 100)),
        }
        let after = state.solve(output).unwrap();
        assert_eq!(slot(&after, D).rect.origin.x, -50, "{change}");
        assert_eq!(slot(&after, last).rect.origin.x, 350, "{change}");
    }
}

#[test]
fn capped_rows_at_the_equal_share_leave_all_spare_height_to_the_free_row() {
    let mut state = layout(&[A, B, C]);
    state.place(B, at(A, Direction::Down));
    state.place(C, at(B, Direction::Down));
    let cap = Limits::new(Size::new(1, 1).unwrap(), Size::new(100, 33).unwrap()).unwrap();
    for id in [A, B] {
        state.placement_mut(id).unwrap().limits = cap;
    }
    let plan = state.solve(rect(0, 0, 100, 101)).unwrap();
    assert_eq!(slot(&plan, A).rect, rect(0, 0, 50, 33));
    assert_eq!(slot(&plan, B).rect, rect(0, 33, 50, 33));
    assert_eq!(slot(&plan, C).rect, rect(0, 66, 50, 35));
}

#[test]
fn failed_solve_does_not_consume_pan_and_hidden_members_survive() {
    let mut state = layout(&[A, B, C]);
    state.center = Center::Never;
    let output = rect(0, 0, 200, 300);
    state.pan(75);
    assert_eq!(
        state.solve(rect(i32::MAX, 0, 200, 300)),
        Err(CoordinateOverflow)
    );
    let panned = state.solve(output).unwrap();
    assert_eq!(slot(&panned, A).rect.origin.x, -75);
    state.placement_mut(B).unwrap().visible = false;
    assert_eq!(order(&state.solve(output).unwrap()), [A, C]);
    state.placement_mut(B).unwrap().visible = true;
    assert_eq!(order(&state.solve(output).unwrap()), [A, B, C]);
}
