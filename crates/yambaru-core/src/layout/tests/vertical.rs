use super::*;

#[test]
fn vertical_bands_apply_physical_reservations_and_asymmetric_limits_before_splitting() {
    let mut state = layout(&[A, B, C]);
    state.set_mode(Mode::Vertical);
    state.reserved = Insets {
        left: 9,
        right: 14,
        top: 23,
        bottom: 10,
    };
    state.gaps.outer = 8;
    state.gaps.inner = 6;
    state.set_width(A, logical(180));
    state.set_width(C, logical(220));
    state.placement_mut(B).unwrap().limits =
        Limits::new(Size::new(10, 205).unwrap(), Size::new(210, 380).unwrap()).unwrap();
    assert!(state.place(B, at(A, Direction::Right)));
    let plan = state.solve(rect(-450, -70, 655, 497)).unwrap();
    assert_eq!(plan.work, Some(rect(-441, -47, 632, 464)));
    assert_eq!(slot(&plan, A).clip, Some(rect(-433, -39, 400, 205)));
    assert_eq!(slot(&plan, B).clip, Some(rect(-27, -39, 210, 205)));
    assert_eq!(slot(&plan, C).clip, Some(rect(-433, 172, 616, 220)));
    assert_eq!(plan.neighbor(A, Direction::Right), Some(B));
    assert_eq!(plan.neighbor(B, Direction::Down), Some(C));
    for (x, y, side) in [
        (-432, -39, Direction::Up),
        (-432, 165, Direction::Down),
        (-234, 80, Direction::Left),
        (-233, 80, Direction::Right),
    ] {
        assert_eq!(plan.target_at(Point { x, y }), Some(at(A, side)));
    }
    assert_eq!(plan.target_at(Point { x: -30, y: 80 }), None);
    assert_eq!(plan.target_at(Point { x: 30, y: 169 }), None);
}

#[test]
fn first_entry_seeds_insertion_but_resume_does_not_steal_another_strips_tab() {
    let mut state = layout(&[A, B]);
    let output = rect(0, 0, 800, 600);
    state.focus(B);
    assert!(state.edit_column(B, ColumnEdit::StackLeft, |_| true));
    assert!(state.edit_column(B, ColumnEdit::ToggleTabs, |_| true));
    let tabs = state.solve(output).unwrap();
    state.toggle_mode(Mode::Vertical);
    state.resume(A);
    assert!(state.insert(C, Limits::default()));
    let vertical = state.solve(output).unwrap();
    assert_eq!(order(&vertical), [A, C, B]);
    assert!(slot(&vertical, C).clip.is_some());
    state.remove(C);
    state.toggle_mode(Mode::Vertical);
    state.resume(A);
    assert_eq!(state.solve(output).unwrap(), tabs);
}

#[test]
fn a_retained_owner_inserts_below_its_band_without_recentering_the_view() {
    let output = rect(0, 0, 800, 600);
    let mut state = layout(&[A, B]);
    state.center = Center::Always;
    state.toggle_mode(Mode::Vertical);
    state.focus(A);
    let original = state.solve(output).unwrap();
    assert!(slot(&original, B).clip.is_some());
    state.toggle_mode(Mode::Vertical);
    state.focus(B);
    state.toggle_mode(Mode::Vertical);
    state.resume(B);
    assert_eq!(state.solve(output).unwrap(), original);
    state.insert(C, Limits::default());
    assert_eq!(order(&state.solve(output).unwrap()), [A, B, C]);
}

#[test]
fn a_capped_row_cannot_reach_the_next_band_by_moving_across_its_own() {
    let mut state = layout(&[A, B, C]);
    state.set_mode(Mode::Vertical);
    assert!(state.place(B, at(A, Direction::Right)));
    for id in [A, B] {
        state.placement_mut(id).unwrap().limits =
            Limits::new(Size::new(1, 1).unwrap(), Size::new(100, 600).unwrap()).unwrap();
    }
    let plan = state.solve(rect(0, 0, 800, 600)).unwrap();
    assert_eq!(plan.neighbor(A, Direction::Right), Some(B));
    assert_eq!(plan.neighbor(B, Direction::Right), None);
    assert_eq!(plan.neighbor(B, Direction::Down), Some(C));
}

#[test]
fn toggling_strips_restores_each_anchor_and_tracks_churn_in_both_orders() {
    let e = WindowId::new(1, 5, 1);
    let output = rect(0, 0, 600, 400);
    let mut state = layout(&[A, B, C, D]);
    state.center = Center::Never;
    state.set_width(B, logical(342));
    state.focus(A);
    state.pan(100);
    let horizontal = state.solve(output).unwrap();
    assert_eq!(slot(&horizontal, B).clip, Some(rect(200, 0, 342, 400)));
    state.toggle_mode(Mode::Vertical);
    state.set_width(B, logical(144));
    state.focus(B);
    assert!(state.edit_column(B, ColumnEdit::StackLeft, |_| true));
    assert!(state.edit_column(B, ColumnEdit::ToggleTabs, |_| true));
    state.focus(C);
    state.pan(75);
    let vertical = state.solve(output).unwrap();
    assert_eq!(slot(&vertical, B).clip, Some(rect(0, 0, 600, 125)));
    assert_eq!(slot(&vertical, C).rect, rect(0, 125, 600, 200));
    assert_eq!(slot(&vertical, B).tab_position(), Some((2, 2)));
    assert_eq!(vertical.neighbor(B, Direction::Left), Some(A));
    state.toggle_mode(Mode::Vertical);
    state.resume(A);
    assert_eq!(state.solve(output).unwrap(), horizontal);
    state.toggle_mode(Mode::Vertical);
    state.resume(C);
    assert_eq!(state.solve(output).unwrap(), vertical);

    state.toggle_mode(Mode::Grid);
    state.toggle_mode(Mode::Monocle);
    state.remove(D);
    assert!(state.insert(e, Limits::default()));
    assert!(!state.insert(e, Limits::default()));
    state.toggle_mode(Mode::Monocle);
    assert_eq!(state.mode(), Mode::Grid);
    state.toggle_mode(Mode::Grid);
    let bands = state.solve(output).unwrap();
    assert_eq!(bands.mode, Mode::Vertical);
    assert_eq!(order(&bands), [A, B, C, e]);
    assert_eq!(slot(&bands, B), slot(&vertical, B));
    assert!(state.edit_column(B, ColumnEdit::Unstack, |_| true));
    let separated = state.solve(output).unwrap();
    assert_eq!(slot(&separated, B).clip, Some(rect(0, 200, 600, 144)));
    state.toggle_mode(Mode::Vertical);
    let restored = state.solve(output).unwrap();
    assert_eq!(restored.mode, Mode::Scroll);
    assert_eq!(order(&restored), [A, e, B, C]);
    assert_eq!(slot(&restored, A), slot(&horizontal, A));
    assert_eq!(slot(&restored, B).rect.size.width(), 342);
}

#[test]
fn nested_toggles_unwind_and_never_transpose_floats_pins_or_expansions() {
    let output = rect(-320, 70, 900, 470);
    let work = rect(-320, 100, 900, 440);
    let mut state = layout(&[A, B, C]);
    state.reserved.top = 30;
    state.set_mode(Mode::Master);
    assert!(state.toggle_floating(B, output, Size::new(215, 94).unwrap()));
    let float = slot(&state.solve(output).unwrap(), B);
    assert_eq!(float.clip, Some(rect(22, 273, 215, 94)));
    for mode in [Mode::Grid, Mode::Monocle, Mode::Vertical] {
        state.toggle_mode(mode);
        assert_eq!(slot(&state.solve(output).unwrap(), B), float);
    }
    assert!(state.toggle_always_on_top(B, output, float.rect.size));
    for (request, area) in [
        (Expansion::Maximized, work),
        (Expansion::Fullscreen, output),
    ] {
        state.expand(Some((A, request)));
        let plan = state.solve(output).unwrap();
        assert_eq!(slot(&plan, A).clip, Some(area));
        assert_eq!(slot(&plan, B), float);
        assert_eq!(state.clamp_pan(output, 20), None);
    }
    state.expand(None);
    for (current, prior) in [
        (Mode::Vertical, Mode::Monocle),
        (Mode::Monocle, Mode::Grid),
        (Mode::Grid, Mode::Master),
    ] {
        state.toggle_mode(current);
        assert_eq!(state.mode(), prior);
        assert_eq!(slot(&state.solve(output).unwrap(), B), float);
    }
}

#[test]
fn a_vertical_tab_shares_the_single_gap_and_a_split_preserves_the_only_pixel() {
    let mut state = layout(&[A, B]);
    state.set_mode(Mode::Vertical);
    state.gaps.outer = 9;
    state.gaps.single = Some(0);
    assert!(state.place(B, at(A, Direction::Right)));
    state.focus(B);
    assert!(state.edit_column(B, ColumnEdit::ToggleTabs, |_| true));
    let plan = state.solve(rect(4, 0, 220, 100)).unwrap();
    assert_eq!(slot(&plan, B).rect, rect(4, 0, 220, 50));
    assert_eq!(slot(&plan, A).clip, None);
    assert!(state.edit_column(B, ColumnEdit::ToggleTabs, |_| true));
    let pixel = rect(-8, 9, 1, 1);
    let plan = state.solve(pixel).unwrap();
    assert_eq!(slot(&plan, B).clip, Some(pixel));
    assert_eq!(slot(&plan, A).clip, None);
}
