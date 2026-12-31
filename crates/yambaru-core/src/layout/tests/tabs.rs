use super::*;

fn group() -> Layout {
    let mut state = layout(&[A, B, C, D]);
    state.place(B, at(A, Direction::Down));
    state.place(C, at(B, Direction::Down));
    state.focus(B);
    state
}

#[test]
fn only_the_selected_tab_accepts_hits_and_horizontal_focus() {
    let mut state = group();
    let output = rect(-400, 10, 800, 600);
    assert!(state.edit_column(B, ColumnEdit::CycleHeight, |_| true));
    let split = state.solve(output).unwrap();
    assert_eq!(slot(&split, B).rect, rect(-400, 110, 400, 400));
    assert!(state.edit_column(B, ColumnEdit::ToggleTabs, |_| true));
    let tabs = state.solve(output).unwrap();
    assert_eq!(slot(&tabs, B).tab_position(), Some((2, 3)));
    assert_eq!(slot(&tabs, B).clip, Some(rect(-400, 10, 400, 600)));
    assert_eq!(slot(&tabs, D), slot(&split, D));
    for id in [A, C] {
        assert_eq!(slot(&tabs, id).clip, None);
        assert_eq!(tabs.neighbor(id, Direction::Right), None);
    }
    assert_eq!(
        tabs.target_at(Point { x: -1, y: 609 }),
        Some(at(B, Direction::Right))
    );
    assert_eq!(tabs.neighbor(D, Direction::Left), Some(B));
    assert_eq!(tabs.neighbor(B, Direction::Right), Some(D));
    assert_eq!(tabs.neighbor(B, Direction::Up), Some(A));
    assert_eq!(tabs.neighbor(B, Direction::Down), Some(C));
    assert!(!state.edit_column(B, ColumnEdit::CycleHeight, |_| true));
    assert!(!state.edit_column(B, ColumnEdit::ResetHeight, |_| true));
    state.focus(C);
    let last = state.solve(output).unwrap();
    assert_eq!(last.neighbor(C, Direction::Down), Some(A));
    assert_eq!(slot(&last, C).tab_position(), Some((3, 3)));
    state.focus(D);
    state.set_mode(Mode::Grid);
    let grid = state.solve(output).unwrap();
    assert!(
        grid.slots
            .iter()
            .all(|s| s.tab.is_none() && s.clip.is_some())
    );
    state.set_mode(Mode::Scroll);
    assert_eq!(state.solve(output).unwrap(), last);
    state.focus(A);
    assert_eq!(
        state.solve(output).unwrap().neighbor(A, Direction::Up),
        Some(C)
    );
    assert!(state.edit_column(A, ColumnEdit::ToggleTabs, |_| true));
    assert_eq!(state.solve(output).unwrap(), split);
}

#[test]
fn an_unmapped_preference_gets_a_proposal_without_hiding_live_tabs() {
    let mut state = group();
    let output = rect(0, 0, 800, 600);
    assert!(state.edit_column(B, ColumnEdit::ToggleTabs, |_| true));
    state.set_client(B, Limits::default(), None);
    let proposals = state.solve(output).unwrap();
    assert_eq!(slot(&proposals, A).tab_position(), Some((1, 2)));
    assert_eq!(slot(&proposals, B).clip, Some(rect(0, 0, 400, 600)));
    assert_eq!(slot(&proposals, B).tab_position(), None);
    assert_eq!(slot(&proposals, C).clip, None);
    assert_eq!(proposals.neighbor(A, Direction::Down), Some(C));
    let grip = state
        .begin_resize(output, slot(&proposals, A), Point { x: 399, y: 30 })
        .unwrap();
    let moved = Point { x: 449, y: 30 };
    let preview = state.preview_resize(grip, moved).unwrap();
    assert_eq!(preview.clip, Some(rect(0, 0, 450, 600)));
    assert!(state.resize(grip, moved));
    assert_eq!(slot(&state.solve(output).unwrap(), A), preview);

    state.set_client(B, Limits::default(), Some(preview.rect));
    state.focus(C);
    let all = state.solve(output).unwrap();
    assert_eq!(slot(&all, C).tab_position(), Some((3, 3)));
    assert_eq!(slot(&all, B).clip, None);
    assert!(state.toggle_floating(B, output, output.size));
    let floated = state.solve(output).unwrap();
    assert_eq!(slot(&floated, B).layer, Layer::Float);
    assert_eq!(slot(&floated, B).tab_position(), None);
    assert_eq!(slot(&floated, C).tab_position(), Some((2, 2)));
    assert_eq!(floated.neighbor(C, Direction::Up), Some(A));
}

#[test]
fn a_single_live_tab_keeps_vertical_arrows_local_until_the_group_dissolves() {
    let output = rect(0, 0, 800, 600);
    let mut state = layout(&[A, B, C, D]);
    state.place(B, at(A, Direction::Down));
    state.place(D, at(C, Direction::Down));
    assert!(state.edit_column(A, ColumnEdit::ToggleTabs, |_| true));
    state.placement_mut(B).unwrap().visible = false;
    let one = state.solve(output).unwrap();
    assert_eq!(slot(&one, A).tab_position(), None);
    assert_eq!(one.neighbor(A, Direction::Up), None);
    assert_eq!(one.neighbor(A, Direction::Down), None);
    state.remove(B);
    state.place(C, at(A, Direction::Down));
    let split = state.solve(output).unwrap();
    assert_eq!(slot(&split, A).clip, Some(rect(0, 0, 400, 300)));
    assert_eq!(slot(&split, C).clip, Some(rect(0, 300, 400, 300)));
}

#[test]
fn horizontal_navigation_enters_the_next_column_even_when_the_tab_is_capped() {
    let last = WindowId::new(1, 5, 1);
    let mut state = layout(&[A, B, C, D, last]);
    state.place(B, at(A, Direction::Down));
    state.place(D, at(C, Direction::Down));
    assert!(state.edit_column(C, ColumnEdit::ToggleTabs, |_| true));
    for id in [A, C, last] {
        state.set_width(id, logical(400));
    }
    state.placement_mut(C).unwrap().limits.max = Size::new(400, 150).unwrap();
    let plan = state.solve(rect(0, 0, 1200, 600)).unwrap();
    assert_eq!(slot(&plan, C).clip, Some(rect(400, 0, 400, 150)));
    assert_eq!(plan.neighbor(B, Direction::Right), Some(C));
    assert_eq!(plan.neighbor(C, Direction::Right), Some(last));
    assert_eq!(plan.neighbor(last, Direction::Left), Some(C));
}

#[test]
fn a_wide_sibling_cannot_center_the_active_tab_offscreen() {
    let mut state = layout(&[A, B, C]);
    let output = rect(0, 0, 800, 600);
    state.place(B, at(A, Direction::Down));
    state.placement_mut(A).unwrap().limits.min = Size::new(1600, 1).unwrap();
    state.placement_mut(B).unwrap().limits.max = Size::new(200, 600).unwrap();
    state.center = Center::Overflow;
    assert!(state.edit_column(A, ColumnEdit::ToggleTabs, |_| true));
    let first = state.solve(output).unwrap();
    assert_eq!(slot(&first, A).clip, Some(output));
    state.focus(B);
    let second = state.solve(output).unwrap();
    assert_eq!(slot(&second, B).clip, Some(rect(0, 0, 200, 600)));
    assert_eq!(slot(&second, C).rect, slot(&first, C).rect);
    state.pan(500);
    assert_eq!(slot(&state.solve(output).unwrap(), B).clip, None);
    state.reveal(B, 0);
    assert_eq!(
        slot(&state.solve(output).unwrap(), B).clip,
        Some(rect(0, 0, 200, 600))
    );
}

#[test]
fn removing_the_active_tab_selects_a_survivor_and_leaves_other_columns_alone() {
    let output = rect(0, 0, 800, 600);
    let mut state = group();
    assert!(state.edit_column(B, ColumnEdit::ToggleTabs, |_| true));
    state.remove(B);
    let closed = state.solve(output).unwrap();
    assert_eq!(slot(&closed, C).tab_position(), Some((2, 2)));
    assert_eq!(slot(&closed, A).clip, None);
    assert_eq!(slot(&closed, D).rect, rect(400, 0, 400, 600));
    state.gaps.single = Some(0);
    state.gaps.outer = 10;
    state.remove(D);
    assert_eq!(
        slot(&state.solve(output).unwrap(), C).rect,
        rect(0, 0, 400, 600)
    );
    state.remove(C);
    let sole = state.solve(output).unwrap();
    assert_eq!(slot(&sole, A).tab_position(), None);
    assert_eq!(slot(&sole, A).clip, Some(rect(0, 0, 400, 600)));
}

#[test]
fn dropping_into_another_tab_group_selects_the_arrival_only_there() {
    let mut state = layout(&[A, B, C, D]);
    state.place(B, at(A, Direction::Down));
    state.place(D, at(C, Direction::Down));
    assert!(state.edit_column(A, ColumnEdit::ToggleTabs, |_| true));
    assert!(state.edit_column(D, ColumnEdit::ToggleTabs, |_| true));
    let output = rect(0, 0, 800, 600);
    let before = state.solve(output).unwrap();
    assert_eq!(before.neighbor(A, Direction::Down), Some(B));
    assert_eq!(before.neighbor(A, Direction::Right), Some(D));
    assert_eq!(before.neighbor(D, Direction::Up), Some(C));
    state.place(B, at(D, Direction::Up));
    state.reveal(B, 0);
    let after = state.solve(output).unwrap();
    assert_eq!(slot(&after, A).tab_position(), None);
    assert_eq!(slot(&after, A).clip, slot(&before, A).clip);
    assert_eq!(slot(&after, B).tab_position(), Some((2, 3)));
    assert_eq!(slot(&after, D).clip, None);
    assert_eq!(after.neighbor(B, Direction::Left), Some(A));
}
