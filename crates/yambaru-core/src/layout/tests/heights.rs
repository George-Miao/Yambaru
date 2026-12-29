use super::*;

fn column() -> Layout {
    let mut state = layout(&[A, B, C]);
    assert!(state.place(B, at(A, Direction::Down)));
    assert!(state.place(C, at(B, Direction::Down)));
    state.focus(B);
    assert!(state.edit_column(B, ColumnEdit::CycleHeight, |_| true));
    state
}

fn limits(min: u32, max: u32) -> Limits {
    Limits::new(Size::new(1, min).unwrap(), Size::new(500, max).unwrap()).unwrap()
}

#[test]
fn requested_row_yields_to_sibling_minima_and_absorbs_excess_above_their_caps() {
    let mut state = column();
    let output = rect(0, 0, 200, 300);
    state.placement_mut(A).unwrap().limits = limits(80, 300);
    state.placement_mut(C).unwrap().limits = limits(60, 300);
    let tight = state.solve(output).unwrap();
    assert_eq!(slot(&tight, A).rect, rect(0, 0, 100, 80));
    assert_eq!(slot(&tight, B).rect, rect(0, 80, 100, 160));
    assert_eq!(slot(&tight, C).rect, rect(0, 240, 100, 60));

    state.placement_mut(A).unwrap().limits = limits(1, 40);
    state.placement_mut(C).unwrap().limits = limits(1, 50);
    let capped = state.solve(output).unwrap();
    assert_eq!(slot(&capped, A).rect, rect(0, 0, 100, 40));
    assert_eq!(slot(&capped, B).rect, rect(0, 40, 100, 210));
    assert_eq!(slot(&capped, C).rect, rect(0, 250, 100, 50));
}

#[test]
fn height_rounds_down_after_visible_gaps_and_survives_a_hidden_sibling() {
    let mut state = column();
    state.gaps.inner = 3;
    let output = rect(0, 0, 200, 107);
    let full = state.solve(output).unwrap();
    assert_eq!(slot(&full, A).rect, rect(0, 0, 100, 17));
    assert_eq!(slot(&full, B).rect, rect(0, 20, 100, 67));
    assert_eq!(slot(&full, C).rect, rect(0, 90, 100, 17));

    state.placement_mut(A).unwrap().visible = false;
    let pair = state.solve(output).unwrap();
    assert_eq!(slot(&pair, B).rect, rect(0, 0, 100, 69));
    assert_eq!(slot(&pair, C).rect, rect(0, 72, 100, 35));
    state.placement_mut(A).unwrap().visible = true;
    assert_eq!(state.solve(output).unwrap(), full);
}

#[test]
fn the_requested_row_survives_a_reorder_but_not_leaving_the_column() {
    let mut state = column();
    let output = rect(0, 0, 900, 600);
    assert!(state.place(B, at(A, Direction::Up)));
    let moved = state.solve(output).unwrap();
    assert_eq!(slot(&moved, B).rect, rect(0, 0, 450, 400));
    assert_eq!(slot(&moved, A).rect, rect(0, 400, 450, 100));

    state.placement_mut(B).unwrap().visible = false;
    let hidden = state.solve(output).unwrap();
    assert_eq!(slot(&hidden, A).rect, rect(0, 0, 450, 300));
    state.placement_mut(B).unwrap().visible = true;
    assert_eq!(state.solve(output).unwrap(), moved);
    assert!(state.edit_column(B, ColumnEdit::Unstack, |_| true));
    assert!(state.edit_column(B, ColumnEdit::StackLeft, |_| true));
    let rejoined = state.solve(output).unwrap();
    assert_eq!(slot(&rejoined, B).rect, rect(0, 400, 450, 200));
    assert_eq!(slot(&rejoined, A).rect, rect(0, 0, 450, 200));
}

#[test]
fn a_new_request_replaces_the_old_share_and_reset_applies_to_the_whole_column() {
    let mut state = column();
    let output = rect(0, 0, 900, 600);
    assert!(state.edit_column(C, ColumnEdit::CycleHeight, |_| true));
    let moved = state.solve(output).unwrap();
    assert_eq!(slot(&moved, B).rect, rect(0, 100, 450, 100));
    assert_eq!(slot(&moved, C).rect, rect(0, 200, 450, 400));
    assert!(state.edit_column(A, ColumnEdit::ResetHeight, |_| true));
    let auto = state.solve(output).unwrap();
    assert_eq!(slot(&auto, C).rect, rect(0, 400, 450, 200));
    assert!(!state.edit_column(A, ColumnEdit::CycleHeight, |id| id == A));
    assert_eq!(state.solve(output).unwrap(), auto);
}

#[test]
fn impossible_minima_give_the_last_pixel_to_focus_not_the_requested_row() {
    let mut state = column();
    state.placement_mut(B).unwrap().limits = limits(20, 100);
    state.focus(C);
    let tiny = state.solve(rect(0, 0, 200, 1)).unwrap();
    assert_eq!(slot(&tiny, A).clip, None);
    assert_eq!(slot(&tiny, B).rect.size.height(), 20);
    assert_eq!(slot(&tiny, B).clip, None);
    assert_eq!(slot(&tiny, C).clip, Some(rect(0, 0, 100, 1)));
}
