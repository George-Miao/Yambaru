use super::*;

#[test]
fn column_moves_preserve_order_selection_and_offscreen_reachability() {
    let output = rect(0, 0, 800, 600);
    let mut state = layout(&[A, B, C, D]);
    state.place(C, at(B, Direction::Down));
    state.focus(C);
    state.edit_column(C, ColumnEdit::ToggleTabs, |_| true);
    state.solve(output).unwrap();
    for (edit, expected) in [
        (ColumnEdit::MoveLeft, [B, C, A, D]),
        (ColumnEdit::MoveLast, [A, D, B, C]),
        (ColumnEdit::MoveFirst, [B, C, A, D]),
        (ColumnEdit::MoveRight, [A, B, C, D]),
    ] {
        assert!(state.edit_column(C, edit, |_| true));
        let plan = state.solve(output).unwrap();
        assert_eq!(order(&plan), expected);
        assert_eq!(slot(&plan, C).tab_position(), Some((2, 2)));
        assert_eq!(slot(&plan, C).clip, Some(slot(&plan, C).rect));
        assert_eq!(slot(&plan, B).clip, None);
        assert_eq!(state.column_members(C), Some([B, C].as_slice()));
    }
    assert!(state.edit_column(C, ColumnEdit::MoveUp, |_| true));
    assert!(!state.edit_column(C, ColumnEdit::MoveUp, |_| true));
    let plan = state.solve(output).unwrap();
    assert_eq!(slot(&plan, C).tab_position(), Some((1, 2)));
    assert_eq!(state.column_members(B), Some([C, B].as_slice()));
    state.set_mode(Mode::Grid);
    assert_eq!(state.column_members(C), None);
    assert!(!state.edit_column(C, ColumnEdit::MoveFirst, |_| true));
    state.set_mode(Mode::Scroll);
    assert_eq!(state.solve(output).unwrap(), plan);
}

#[test]
fn jumps_skip_ineligible_columns_and_return_to_the_active_row() {
    let mut state = layout(&[A, B, C, D]);
    state.place(C, at(B, Direction::Down));
    state.focus(C);
    state.focus(D);
    assert_eq!(state.column_end(D, false, |id| id != A), Some(C));
    assert_eq!(state.column_end(D, false, |id| id != A && id != C), Some(B));
    state.set_float_bounds(A, Some(rect(0, 0, 20, 20)));
    assert_eq!(state.column_members(A), None);
    assert!(!state.edit_column(A, ColumnEdit::MoveRight, |_| true));
    assert!(state.edit_column(C, ColumnEdit::ToggleTabs, |_| true));
    assert_eq!(state.column_end(D, false, |_| true), Some(C));
    assert_eq!(state.column_end(C, false, |_| true), None);
    state.placement_mut(D).unwrap().visible = false;
    assert_eq!(state.column_end(C, true, |_| true), None);
    assert!(!state.edit_column(C, ColumnEdit::MoveRight, |_| true));
    state.expand(Some((C, Expansion::Fullscreen)));
    assert_eq!(state.column_members(C), None);
    assert!(!state.edit_column(C, ColumnEdit::MoveDown, |_| true));
}

#[test]
fn direction_chooses_the_neighbor_or_the_side_of_expulsion() {
    let output = rect(0, 0, 800, 500);
    let mut state = layout(&[A, B, C]);
    state.set_width(B, logical(260));
    state.focus(B);
    state.solve(output).unwrap();
    assert!(state.edit_column(B, ColumnEdit::ConsumeOrExpelRight, |_| true));
    assert_eq!(state.column_members(B), Some([C, B].as_slice()));
    assert!(state.edit_column(B, ColumnEdit::ConsumeOrExpelLeft, |_| true));
    let plan = state.solve(output).unwrap();
    assert_eq!(order(&plan), [A, B, C]);
    for id in [B, C] {
        assert_eq!(slot(&plan, id).clip, Some(slot(&plan, id).rect));
    }
    assert_eq!(slot(&plan, B).rect.size.width(), 260);
    assert!(state.edit_column(B, ColumnEdit::ConsumeOrExpelLeft, |_| true));
    assert_eq!(state.column_members(B), Some([A, B].as_slice()));
    assert!(state.edit_column(B, ColumnEdit::ConsumeOrExpelRight, |_| true));
    assert_eq!(order(&state.solve(output).unwrap()), [A, B, C]);
}

#[test]
fn manual_centering_excludes_partial_columns_and_survives_another_solve() {
    let output = rect(-50, 0, 1020, 600);
    let mut state = layout(&[A, B, C, D]);
    state.center = Center::Never;
    state.gaps.outer = 10;
    state.gaps.inner = 10;
    for id in [A, B, C, D] {
        state.set_width(id, logical(350));
    }
    state.focus(B);
    state.solve(output).unwrap();
    state.pan(230);
    let before = state.solve(output).unwrap();
    assert_eq!(slot(&before, A).clip.unwrap().size.width(), 120);
    assert_eq!(slot(&before, D).clip.unwrap().size.width(), 150);
    assert!(state.edit_column(B, ColumnEdit::CenterVisible(output), |_| true));
    let both = state.solve(output).unwrap();
    assert_eq!(slot(&both, B).rect.origin.x, 105);
    assert_eq!(slot(&both, C).rect.right(), 815);
    assert_eq!(state.solve(output).unwrap(), both);
    assert!(state.edit_column(B, ColumnEdit::Center(output), |_| true));
    let single = state.solve(output).unwrap();
    assert_eq!(slot(&single, B).rect.origin.x, 285);
    assert_eq!(state.solve(output).unwrap(), single);
    state.focus(A);
    assert_eq!(slot(&state.solve(output).unwrap(), A).rect.origin.x, -40);
}

#[test]
fn odd_width_steps_reach_fit_without_accumulating_rounding_errors() {
    let output = rect(0, 0, 641, 480);
    let mut state = layout(&[A]);
    for width in [384, 448, 512, 576, 641] {
        assert!(state.edit_column(A, ColumnEdit::IncreaseWidth(output), |_| true));
        assert_eq!(
            slot(&state.solve(output).unwrap(), A).rect.size.width(),
            width
        );
    }
    assert!(!state.edit_column(A, ColumnEdit::IncreaseWidth(output), |_| true));
    assert!(state.edit_column(A, ColumnEdit::DecreaseWidth(output), |_| true));
    let larger = rect(0, 0, 1000, 480);
    assert_eq!(
        slot(&state.solve(larger).unwrap(), A).rect.size.width(),
        900
    );
}

#[test]
fn ten_point_steps_start_at_real_sizes_and_stop_at_constraints() {
    let output = rect(0, 0, 800, 620);
    let mut state = layout(&[A, B, C]);
    state.gaps.inner = 10;
    state.place(B, at(A, Direction::Down));
    state.place(C, at(B, Direction::Down));
    state.focus(C);
    state.set_width(C, logical(310));
    state.placement_mut(A).unwrap().limits.min = Size::new(260, 180).unwrap();
    state.placement_mut(B).unwrap().limits.min = Size::new(1, 150).unwrap();
    let down = ColumnEdit::DecreaseWidth(output);
    assert!(state.edit_column(C, down, |_| true));
    assert!(!state.edit_column(C, down, |_| true));
    assert_eq!(
        slot(&state.solve(output).unwrap(), C).rect.size.width(),
        260
    );
    assert!(state.edit_column(C, ColumnEdit::IncreaseWidth(output), |_| true));
    assert!(state.edit_column(C, ColumnEdit::IncreaseHeight(output), |_| true));
    let taller = state.solve(output).unwrap();
    assert_eq!(slot(&taller, C).rect, rect(0, 360, 340, 260));
    assert!(state.edit_column(C, ColumnEdit::IncreaseHeight(output), |_| true));
    assert_eq!(
        slot(&state.solve(output).unwrap(), C).rect.size.height(),
        270
    );
    assert!(!state.edit_column(C, ColumnEdit::IncreaseHeight(output), |_| true));
    assert!(state.edit_column(C, ColumnEdit::DecreaseHeight(output), |_| true));
    assert_eq!(
        slot(&state.solve(output).unwrap(), C).rect.size.height(),
        210
    );
    assert!(state.edit_column(C, ColumnEdit::ToggleTabs, |_| true));
    assert!(!state.edit_column(C, ColumnEdit::DecreaseHeight(output), |_| true));
    assert_eq!(
        slot(&state.solve(output).unwrap(), C).rect.size.height(),
        620
    );
}
