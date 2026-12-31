use super::*;

const E: WindowId = WindowId::new(2, 1, 1);
const F: WindowId = WindowId::new(2, 2, 1);

fn occupied(mut plan: Plan, from: WindowId, to: WindowId) -> Plan {
    plan.slots
        .iter_mut()
        .find(|s| s.window == from)
        .unwrap()
        .window = to;
    plan
}

fn retire(state: &mut Layout, terminal: WindowId, child: WindowId) {
    // Membership retention runs before eligibility is refreshed.
    state.retain(|id| id != child, |id| id == terminal);
    state.placement_mut(terminal).unwrap().visible = true;
}

#[test]
fn both_panned_strips_keep_their_own_width_share_and_tab_order() {
    let mut state = layout(&[A, B, C, D]);
    let output = rect(-44, 27, 900, 600);
    assert!(state.place(B, at(A, Direction::Down)));
    state.set_width(B, logical(316));
    state.focus(B);
    assert!(state.edit_column(B, ColumnEdit::CycleHeight, |_| true));
    state.solve(output).unwrap();
    state.pan(47);
    let rows = state.solve(output).unwrap();
    assert_eq!(slot(&rows, B).rect.size, Size::new(316, 400).unwrap());

    state.set_mode(Mode::Vertical);
    assert!(state.place(C, at(B, Direction::Left)));
    state.set_width(B, logical(271));
    state.focus(B);
    assert!(state.edit_column(B, ColumnEdit::ToggleTabs, |_| true));
    state.solve(output).unwrap();
    state.pan(-29);
    let tabs = state.solve(output).unwrap();
    assert_eq!(slot(&tabs, B).rect.size, Size::new(900, 271).unwrap());
    assert_eq!(slot(&tabs, C).tab, Some(Tab::Hidden));

    state.placement_mut(B).unwrap().visible = false;
    assert!(state.insert_replacement(B, E));
    assert_eq!(state.solve(output).unwrap(), occupied(tabs.clone(), B, E));
    state.set_mode(Mode::Scroll);
    assert_eq!(state.solve(output).unwrap(), occupied(rows.clone(), B, E));
    retire(&mut state, B, E);
    assert_eq!(state.solve(output).unwrap(), rows);
    state.set_mode(Mode::Vertical);
    assert_eq!(state.solve(output).unwrap(), tabs);
}

#[test]
fn a_distant_viewer_returns_to_its_original_strip_slot_unless_focus_moved_on() {
    let output = rect(0, 0, 600, 600);
    for (mode, edge) in [
        (Mode::Scroll, Direction::Right),
        (Mode::Vertical, Direction::Down),
    ] {
        for owner in [A, D] {
            let mut state = layout(&[A, B, C, D]);
            state.set_mode(mode);
            state.focus(A);
            state.solve(output).unwrap();
            assert!(state.insert_replacement(A, E));
            state.solve(output).unwrap();
            assert!(state.place(E, at(D, edge)));
            state.reveal(E, 0);
            state.solve(output).unwrap();
            if owner == D {
                state.focus(D);
            }
            state.pan(-37);
            let moved = state.solve(output).unwrap();
            assert!(slot(&moved, E).clip.is_some());
            assert!(slot(&moved, B).clip.is_none());

            state.retain(|id| id != E, |id| id == owner);
            state.placement_mut(A).unwrap().visible = true;
            let returned = state.solve(output).unwrap();
            assert_eq!(order(&returned), [A, B, C, D]);
            assert!(slot(&returned, owner).clip.is_some());
            if owner == A {
                let terminal = slot(&returned, A);
                assert_eq!(terminal.clip, Some(terminal.rect));
            } else {
                assert!(slot(&returned, A).clip.is_none());
            }
            state.insert(F, Limits::default());
            let order = order(&state.solve(output).unwrap());
            let index = order.iter().position(|&id| id == owner).unwrap();
            assert_eq!(order[index + 1], F);
        }
    }
}

#[test]
fn a_new_float_owner_outweighs_the_strips_remembered_viewer() {
    let mut state = layout(&[A, B, C, D, F]);
    let output = rect(0, 0, 600, 600);
    state.set_float_bounds(F, Some(rect(30, 30, 130, 90)));
    state.focus(A);
    assert!(state.insert_replacement(A, E));
    assert!(state.place(E, at(D, Direction::Right)));
    state.reveal(E, 0);
    state.solve(output).unwrap();
    state.focus(F);
    state.retain(|id| id != E, |id| id == F);
    state.placement_mut(A).unwrap().visible = true;
    let returned = state.solve(output).unwrap();
    assert!(slot(&returned, A).clip.is_none());
    assert!(slot(&returned, D).clip.is_some());
    assert_eq!(slot(&returned, F).clip, Some(rect(30, 30, 130, 90)));
}

#[test]
fn a_handoff_keeps_a_partial_pan_unless_only_letterbox_bars_are_visible() {
    let output = rect(0, 0, 600, 600);
    for width in [300, 40] {
        let mut state = layout(&[A, B, C, D]);
        state.focus(A);
        state.pan(250);
        let partial = state.solve(output).unwrap();
        assert_eq!(slot(&partial, A).clip, Some(rect(0, 0, 50, 600)));
        assert!(state.insert_replacement(A, E));
        let geometry = rect(0, 0, width, 600);
        state.set_client(E, Limits::default(), Some(geometry));
        let admitted = state.solve(output).unwrap();
        let viewer = slot(&admitted, E);
        assert!(state.mapping(E).fits(viewer.rect, viewer.clip.unwrap()));
        if width == 300 {
            assert_eq!(admitted, occupied(partial, A, E));
        }
        assert_eq!(state.solve(output).unwrap(), admitted);
    }
}

#[test]
fn an_unpaintable_replacement_cannot_commit_a_new_anchor() {
    let mut state = layout(&[A, B, C, D]);
    let output = rect(0, 0, 600, 600);
    state.focus(A);
    state.pan(250);
    let before = state.solve(output).unwrap();
    assert!(state.insert_replacement(A, E));
    let narrow = Size::new(40, 600).unwrap();
    state.set_client(E, Limits::new(narrow, narrow).unwrap(), None);
    state.solve(output).unwrap();
    retire(&mut state, A, E);
    assert_eq!(state.solve(output).unwrap(), before);
}

#[test]
fn drops_before_a_borrowed_slot_survive_the_viewer_in_flat_and_stacked_orders() {
    let output = rect(0, 0, 900, 600);
    for mode in [
        Mode::Master,
        Mode::Deck,
        Mode::Grid,
        Mode::Monocle,
        Mode::Scroll,
        Mode::Vertical,
    ] {
        let mut state = layout(&[A, B, C]);
        state.set_mode(mode);
        let after = mode.direction(Direction::Down);
        let before = mode.direction(Direction::Up);
        if mode.is_strip() {
            assert!(state.place(B, at(A, after)));
        }
        state.focus(A);
        assert!(state.insert_replacement(A, D));
        assert!(state.place(B, at(D, before)));
        assert!(state.place(C, at(D, before)));
        let edited = state.solve(output).unwrap();
        assert_eq!(order(&edited), [B, C, D]);
        retire(&mut state, A, D);
        assert_eq!(state.solve(output).unwrap(), occupied(edited, D, A));
    }
}

#[test]
fn keyboard_moves_cross_the_whole_borrowed_row_in_either_direction() {
    let output = rect(0, 0, 900, 600);
    for mode in [Mode::Scroll, Mode::Vertical] {
        for (terminal, moved, edit, expected) in [
            (A, B, ColumnEdit::MoveUp, [B, D]),
            (B, A, ColumnEdit::MoveDown, [D, A]),
        ] {
            let mut state = layout(&[A, B]);
            state.set_mode(mode);
            assert!(state.place(B, at(A, mode.direction(Direction::Down))));
            assert!(state.insert_replacement(terminal, D));
            state.focus(moved);
            assert!(state.edit_column(moved, edit, |_| true));
            let reordered = state.solve(output).unwrap();
            assert_eq!(order(&reordered), expected);
            state.retain(|id| id != D, |id| id == moved);
            state.placement_mut(terminal).unwrap().visible = true;
            assert_eq!(
                state.solve(output).unwrap(),
                occupied(reordered, D, terminal)
            );
        }
    }
}

#[test]
fn moving_the_viewer_by_keyboard_leaves_its_terminal_at_home() {
    let output = rect(0, 0, 900, 600);
    for (terminal, edit, expected) in [
        (A, ColumnEdit::MoveDown, [B, D]),
        (B, ColumnEdit::MoveUp, [D, A]),
    ] {
        let mut state = layout(&[A, B]);
        assert!(state.place(B, at(A, Direction::Down)));
        state.focus(terminal);
        let before = state.solve(output).unwrap();
        assert!(state.insert_replacement(terminal, D));
        assert!(state.edit_column(D, edit, |_| true));
        assert_eq!(order(&state.solve(output).unwrap()), expected);
        retire(&mut state, terminal, D);
        assert_eq!(state.solve(output).unwrap(), before);
    }
}

#[test]
fn a_drop_before_a_moved_viewer_does_not_follow_the_terminal() {
    let output = rect(0, 0, 900, 600);
    for mode in [Mode::Master, Mode::Scroll] {
        let mut state = layout(&[A, B, C]);
        state.set_mode(mode);
        assert!(state.insert_replacement(A, D));
        assert!(state.place(D, at(C, Direction::Down)));
        assert!(state.place(B, at(D, Direction::Up)));
        assert_eq!(order(&state.solve(output).unwrap()), [C, B, D]);
        retire(&mut state, A, D);
        assert_eq!(order(&state.solve(output).unwrap()), [A, C, B]);
    }
}

#[test]
fn the_last_other_tab_leaves_the_borrowed_slot_ready_to_split() {
    let mut state = layout(&[A, B, C]);
    let output = rect(0, 0, 800, 600);
    assert!(state.place(B, at(A, Direction::Down)));
    assert!(state.edit_column(A, ColumnEdit::ToggleTabs, |_| true));
    assert!(state.insert_replacement(A, D));
    assert!(state.remove(B));
    assert!(state.place(C, at(D, Direction::Down)));
    state.reveal(C, 0);
    let stacked = state.solve(output).unwrap();
    assert_eq!(slot(&stacked, D).clip, Some(rect(0, 0, 400, 300)));
    assert_eq!(slot(&stacked, C).clip, Some(rect(0, 300, 400, 300)));
    retire(&mut state, A, D);
    assert_eq!(state.solve(output).unwrap(), occupied(stacked, D, A));
}

#[test]
fn a_shared_row_keeps_edits_but_an_expelled_child_has_its_own_slot() {
    let mut state = layout(&[A, B, C]);
    let output = rect(0, 0, 900, 600);
    state.place(B, at(A, Direction::Down));
    state.place(C, at(B, Direction::Down));
    state.focus(B);
    state.edit_column(B, ColumnEdit::CycleHeight, |_| true);
    state.edit_column(B, ColumnEdit::CycleHeight, |_| true);
    assert!(state.insert_replacement(B, D));
    assert!(state.edit_column(D, ColumnEdit::CycleHeight, |_| true));
    state.set_width(D, logical(319));
    let edited = state.solve(output).unwrap();
    assert_eq!(slot(&edited, D).rect, rect(0, 150, 319, 300));
    assert!(state.place(D, at(A, Direction::Right)));
    state.set_width(D, logical(270));
    let expelled = state.solve(output).unwrap();
    assert_eq!(slot(&expelled, D).rect, rect(319, 0, 270, 600));
    assert_eq!(slot(&expelled, A).rect.size.width(), 319);
    retire(&mut state, B, D);
    assert_eq!(state.solve(output).unwrap(), occupied(edited, D, B));
}

#[test]
fn a_later_map_and_divider_edit_survive_either_split_leaf_retiring() {
    let output = rect(32, 15, 900, 600);
    for terminal_first in [false, true] {
        let mut ordinary = layout(&[A, B, C]);
        let mut paired = layout(&[A, B, C]);
        for state in [&mut ordinary, &mut paired] {
            state.set_mode(Mode::Split);
            state.focus(B);
            assert!(state.edit_split(B, SplitEdit::CycleRatio, |_| true));
        }
        assert!(paired.insert_replacement(B, D));
        assert_eq!(
            paired.solve(output).unwrap(),
            occupied(ordinary.solve(output).unwrap(), B, D)
        );
        for (state, id) in [(&mut ordinary, B), (&mut paired, D)] {
            assert!(state.insert(E, Limits::default()));
            assert!(state.edit_split(id, SplitEdit::Rotate, |_| true));
            assert!(state.edit_split(id, SplitEdit::CycleRatio, |_| true));
        }
        let mapped = ordinary.solve(output).unwrap();
        assert_eq!(paired.solve(output).unwrap(), occupied(mapped, B, D));
        for (state, id) in [(&mut ordinary, B), (&mut paired, D)] {
            assert!(state.place(A, at(id, Direction::Left)));
            assert!(state.edit_split(id, SplitEdit::CycleRatio, |_| true));
        }
        let edited = ordinary.solve(output).unwrap();
        let replaced = occupied(edited.clone(), B, D);
        assert_eq!(paired.solve(output).unwrap(), replaced);
        if terminal_first {
            assert!(paired.remove(B));
            assert_eq!(paired.solve(output).unwrap(), replaced);
            assert!(paired.edit_split(D, SplitEdit::Rotate, |_| true));
            assert!(paired.insert(B, Limits::default()));
            assert_eq!(order(&paired.solve(output).unwrap()), [A, D, B, E, C]);
        } else {
            retire(&mut paired, B, D);
            assert_eq!(paired.solve(output).unwrap(), edited);
        }
    }
}

#[test]
fn flat_orders_keep_later_insertions_and_an_independent_deck_master_focus() {
    let output = rect(12, -28, 903, 603);
    for mode in [Mode::Deck, Mode::Master, Mode::Grid, Mode::Monocle] {
        let mut state = layout(&[A, B, C, D]);
        state.set_mode(mode);
        state.place(B, at(C, Direction::Down));
        state.focus(B);
        if matches!(mode, Mode::Deck | Mode::Master) {
            assert!(state.edit_master(B, MasterEdit::CycleWidth, output, |_| true));
        }
        let original = state.solve(output).unwrap();
        assert!(state.insert_replacement(B, E));
        assert_eq!(state.solve(output).unwrap(), occupied(original, B, E));
        assert!(state.insert(F, Limits::default()));
        if mode == Mode::Deck {
            assert!(state.edit_master(E, MasterEdit::IncreaseCount, output, |_| true));
            state.focus(A);
        }
        let with_map = state.solve(output).unwrap();
        assert_eq!(order(&with_map), [A, C, E, F, D]);
        retire(&mut state, B, E);
        assert_eq!(state.solve(output).unwrap(), occupied(with_map, E, B));
        if mode == Mode::Deck {
            assert_eq!(state.deck_focus(), Some(A));
        }
    }
}

#[test]
fn float_stacking_and_bounds_are_not_a_client_snapshot() {
    let mut state = layout(&[A, B, C]);
    let output = rect(10, 25, 960, 600);
    let bounds = rect(41, 52, 220, 130);
    state.set_float_bounds(B, Some(bounds));
    state.set_float_bounds(C, Some(rect(60, 69, 350, 210)));
    let limits = Limits::new(bounds.size, bounds.size).unwrap();
    state.set_client(B, limits, Some(bounds));
    state.set_simulated_fullscreen(B, true);
    let before = state.solve(output).unwrap();
    assert!(state.insert_replacement(B, D));
    assert_eq!(state.solve(output).unwrap(), occupied(before.clone(), B, D));
    assert!(!state.simulated_fullscreen(D));
    assert!(matches!(state.mapping(D), Mapping::Direct));
    let wider = rect(30, 23, 420, 230);
    state.set_float_bounds(D, Some(wider));
    assert_eq!(slot(&state.solve(output).unwrap(), D).rect.size, wider.size);
    retire(&mut state, B, D);
    assert_eq!(state.solve(output).unwrap(), before);
    assert!(matches!(state.mapping(B), Mapping::Surface(Some(r)) if r == bounds));
    assert!(state.simulated_fullscreen(B));
}

#[test]
fn a_surviving_viewer_keeps_the_float_stack_across_raises_and_later_replacements() {
    let mut state = layout(&[A, B, C]);
    let output = rect(0, 0, 900, 600);
    let overlap = rect(50, 50, 200, 180);
    state.set_float_bounds(A, Some(overlap));
    state.set_float_bounds(B, Some(rect(90, 80, 200, 180)));
    state.set_float_bounds(C, Some(rect(500, 40, 160, 120)));
    state.focus(A);
    assert!(state.insert_replacement(A, D));
    assert_eq!(order(&state.solve(output).unwrap()), [B, C, D]);
    state.focus(C);
    let unraised = state.solve(output).unwrap();
    assert_eq!(order(&unraised), [D, B, C]);
    assert!(state.remove(A));
    assert_eq!(state.solve(output).unwrap(), unraised);

    state.focus(D);
    assert_eq!(order(&state.solve(output).unwrap()), [B, C, D]);
    assert!(state.insert_replacement(D, E));
    state.focus(C);
    let next = occupied(unraised.clone(), D, E);
    assert_eq!(state.solve(output).unwrap(), next);
    retire(&mut state, D, E);
    assert_eq!(state.solve(output).unwrap(), unraised);

    assert!(state.insert_replacement(D, F));
    assert!(state.remove(D));
    assert_eq!(state.solve(output).unwrap(), occupied(unraised, D, F));
    assert!(state.remove(F));
    assert!(state.insert(F, Limits::default()));
    state.set_float_bounds(F, Some(overlap));
    assert_eq!(order(&state.solve(output).unwrap()), [B, F, C]);
}

#[test]
fn independent_float_slots_survive_reverse_retirement_and_a_returning_donor() {
    let mut state = layout(&[A, B, C, D]);
    let output = rect(0, 0, 900, 600);
    let bounds = rect(50, 50, 200, 180);
    for id in [A, B, C, D] {
        state.set_float_bounds(id, Some(bounds));
    }
    assert!(state.insert_replacement(A, F));
    assert!(state.insert_replacement(C, E));
    let before = state.solve(output).unwrap();
    assert_eq!(order(&before), [F, B, E, D]);
    assert!(state.remove(C));
    assert!(state.remove(A));
    assert_eq!(state.solve(output).unwrap(), before);

    assert!(state.insert(A, Limits::default()));
    state.set_float_bounds(A, Some(bounds));
    assert!(state.remove(F));
    assert_eq!(order(&state.solve(output).unwrap()), [A, B, E, D]);
}

#[test]
fn expansion_and_pins_retire_independently_without_chaining_or_replaying() {
    let mut state = layout(&[A, B, C]);
    let output = rect(10, 35, 960, 601);
    state.set_pinned_bounds(B, rect(31, 25, 200, 160));
    state.set_pinned_bounds(C, rect(95, 46, 300, 200));
    state.expand(Some((A, Expansion::Fullscreen)));
    let before = state.solve(output).unwrap();
    assert!(!state.insert_replacement(E, D));
    assert!(!state.insert_replacement(A, A));
    assert!(state.insert_replacement(A, D));
    assert!(state.insert_replacement(B, E));
    assert!(!state.insert_replacement(B, E));
    assert!(!state.insert_replacement(E, F));
    assert!(!state.insert_replacement(A, F));
    assert!(!state.insert_replacement(C, D));
    let expanded = occupied(before.clone(), A, D);
    assert_eq!(
        state.solve(output).unwrap(),
        occupied(expanded.clone(), B, E)
    );
    retire(&mut state, B, E);
    assert_eq!(state.solve(output).unwrap(), expanded);
    retire(&mut state, A, D);
    assert_eq!(state.solve(output).unwrap(), before);
    assert!(state.insert(D, Limits::default()));
    state.expand(None);
    assert_eq!(order(&state.solve(output).unwrap()), [A, D, B, C]);
}

#[test]
fn a_borrowed_singleton_keeps_its_fit_when_dragged_after_donor_exit() {
    let output = rect(0, 0, 900, 600);
    for mode in [Mode::Scroll, Mode::Vertical] {
        let mut state = layout(&[A, B, C]);
        state.set_mode(mode);
        state.set_width(A, logical(271));
        state.focus(A);
        assert!(state.insert_replacement(A, D));
        assert!(state.edit_column(D, ColumnEdit::ToggleFit, |_| true));
        assert_eq!(slot(&state.solve(output).unwrap(), D).rect, output);
        assert!(state.remove(A));
        assert!(state.place(D, at(C, mode.direction(Direction::Right))));
        state.focus(D);
        assert_eq!(slot(&state.solve(output).unwrap(), D).rect, output);
        assert!(state.toggle_fit(D));
        let size = slot(&state.solve(output).unwrap(), D).rect.size;
        let extent = if mode == Mode::Scroll {
            size.width()
        } else {
            size.height()
        };
        assert_eq!(extent, 271);
    }
}
