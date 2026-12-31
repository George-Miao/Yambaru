use super::*;

const E: WindowId = WindowId::new(1, 5, 1);

#[test]
fn masters_keep_their_lanes_and_the_stack_wraps_from_the_displayed_tab() {
    let mut state = layout(&[A, B, C, D, E]);
    let output = rect(-400, 10, 806, 606);
    state.masters = NonZeroUsize::new(2).unwrap();
    state.gaps.inner = 6;
    state.placement_mut(E).unwrap().limits.max = Size::new(400, 130).unwrap();
    state.focus(E);
    state.toggle_mode(Mode::Deck);
    let last = state.solve(output).unwrap();
    assert_eq!(slot(&last, A).clip, Some(rect(-400, 10, 400, 300)));
    assert_eq!(slot(&last, B).clip, Some(rect(-400, 316, 400, 300)));
    assert_eq!(slot(&last, E).clip, Some(rect(6, 10, 400, 130)));
    assert_eq!(slot(&last, E).tab_position(), Some((3, 3)));
    assert_eq!(last.neighbor(E, Direction::Up), Some(D));
    assert_eq!(last.neighbor(E, Direction::Down), Some(C));
    assert_eq!(last.neighbor(E, Direction::Left), Some(A));
    assert_eq!(last.neighbor(A, Direction::Down), Some(B));
    assert_eq!(last.neighbor(B, Direction::Right), Some(E));
    assert_eq!(last.neighbor(B, Direction::Down), None);
    for id in [C, D] {
        assert_eq!(slot(&last, id).clip, None);
        assert_eq!(last.neighbor(id, Direction::Left), None);
    }

    state.focus(C);
    state.focus(A);
    state.focus(B);
    let first = state.solve(output).unwrap();
    assert_eq!(state.deck_focus(), Some(B));
    assert_eq!(slot(&first, A), slot(&last, A));
    assert_eq!(slot(&first, B), slot(&last, B));
    assert_eq!(slot(&first, C).tab_position(), Some((1, 3)));
    assert_eq!(first.neighbor(C, Direction::Up), Some(E));
    assert_eq!(first.neighbor(C, Direction::Down), Some(D));
    assert_eq!(first.neighbor(A, Direction::Right), Some(C));
}

#[test]
fn returning_restores_the_decks_drop_order_tab_and_insertion_point() {
    let mut state = layout(&[A, B, C, D]);
    let output = rect(0, 0, 800, 600);
    state.set_mode(Mode::Master);
    state.swap_groups(A, B);
    state.focus(B);
    state.toggle_mode(Mode::Deck);
    state.resume(D);
    let initial = state.solve(output).unwrap();
    let target = initial.target_at(Point { x: 799, y: 10 }).unwrap();
    assert_eq!(target, at(D, Direction::Up));
    assert!(state.place(B, target));
    state.reveal(B, 0);
    assert!(state.swap_groups(C, D));
    let deck = state.solve(output).unwrap();
    assert_eq!(order(&deck), [A, D, B, C]);
    assert_eq!(slot(&deck, B).tab_position(), Some((2, 3)));

    state.toggle_mode(Mode::Grid);
    state.focus(C);
    assert_eq!(state.deck_focus(), None);
    state.toggle_mode(Mode::Grid);
    state.resume(C);
    assert_eq!(state.deck_focus(), Some(B));
    assert_eq!(state.solve(output).unwrap(), deck);
    state.toggle_mode(Mode::Deck);
    assert_eq!(state.mode(), Mode::Master);
    state.focus(C);
    state.remove(D);
    state.insert(E, Limits::default());
    let master = state.solve(output).unwrap();
    assert_eq!(order(&master), [B, A, C, E]);
    state.toggle_mode(Mode::Deck);
    state.resume(C);
    let restored = state.solve(output).unwrap();
    assert_eq!(order(&restored), [A, B, E, C]);
    assert_eq!(slot(&restored, B).tab_position(), Some((1, 3)));
    assert_eq!(restored.neighbor(B, Direction::Down), Some(E));
    state.toggle_mode(Mode::Deck);
    assert_eq!(state.solve(output).unwrap(), master);
}

#[test]
fn filtered_slots_leave_a_live_stack_and_overlays_keep_their_layers() {
    let mut state = layout(&[A, B, C, D, E]);
    let output = rect(0, 0, 800, 600);
    state.set_mode(Mode::Deck);
    state.focus(C);
    state.focus(A);
    state.placement_mut(C).unwrap().visible = false;
    let hidden = state.solve(output).unwrap();
    assert_eq!(order(&hidden), [A, B, D, E]);
    assert_eq!(slot(&hidden, B).tab_position(), Some((1, 3)));
    state.placement_mut(C).unwrap().visible = true;
    assert_eq!(
        slot(&state.solve(output).unwrap(), B).tab_position(),
        Some((1, 4))
    );
    assert!(state.toggle_floating(B, output, output.size));
    let floated = state.solve(output).unwrap();
    assert_eq!(slot(&floated, B).layer, Layer::Float);
    assert_eq!(slot(&floated, C).tab_position(), Some((1, 3)));
    assert!(state.toggle_always_on_top(C, output, output.size));
    let pinned = state.solve(output).unwrap();
    assert_eq!(order(&pinned), [A, D, E, B, C]);
    assert_eq!(slot(&pinned, C).layer, Layer::Float);
    assert_eq!(slot(&pinned, D).tab_position(), Some((1, 2)));
    assert!(state.remove(D));
    let alone = state.solve(output).unwrap();
    assert_eq!(slot(&alone, E).clip, Some(rect(400, 0, 400, 600)));
    assert_eq!(slot(&alone, E).tab_position(), None);
    assert_eq!(alone.neighbor(E, Direction::Up), None);
    assert_eq!(alone.neighbor(E, Direction::Down), None);
    state.placement_mut(A).unwrap().visible = false;
    let single = state.solve(output).unwrap();
    assert_eq!(slot(&single, E).clip, Some(output));
    assert!(
        state
            .begin_resize(output, slot(&single, E), output.origin)
            .is_none()
    );
}

#[test]
fn a_deck_divider_edit_is_fractional_and_local_to_that_layout() {
    let mut state = layout(&[A, B, C]);
    let output = rect(0, 0, 1000, 600);
    state.set_mode(Mode::Master);
    state.ratio = Ratio::new(3, 5).unwrap();
    let master = state.solve(output).unwrap();
    state.toggle_mode(Mode::Deck);
    state.focus(C);
    let deck = state.solve(output).unwrap();
    assert_eq!(slot(&deck, A), slot(&master, A));
    let press = Point { x: 600, y: 100 };
    let drag = state.begin_resize(output, slot(&deck, C), press).unwrap();
    let moved = Point { x: 700, ..press };
    let preview = state.preview_resize(drag, moved).unwrap();
    assert_eq!(preview.clip, Some(rect(700, 0, 300, 600)));
    assert_eq!(state.solve(output).unwrap(), deck);
    assert!(state.resize(drag, moved));
    assert_eq!(slot(&state.solve(output).unwrap(), C), preview);
    state.toggle_mode(Mode::Deck);
    assert_eq!(state.solve(output).unwrap(), master);
    state.toggle_mode(Mode::Deck);
    let narrower = state.solve(rect(0, 0, 500, 400)).unwrap();
    assert_eq!(slot(&narrower, A).clip, Some(rect(0, 0, 350, 400)));
    assert_eq!(slot(&narrower, C).clip, Some(rect(350, 0, 150, 400)));
}

#[test]
fn master_resize_does_not_change_an_untouched_deck() {
    let mut state = layout(&[A, B, C]);
    state.ratio = Ratio::new(3, 5).unwrap();
    let output = rect(0, 0, 1000, 600);
    state.set_mode(Mode::Master);
    state.toggle_mode(Mode::Deck);
    let deck = state.solve(output).unwrap();
    state.toggle_mode(Mode::Deck);
    let press = Point { x: 599, y: 100 };
    let a = slot(&state.solve(output).unwrap(), A);
    let grip = state.begin_resize(output, a, press).unwrap();
    assert!(state.resize(grip, Point { x: 399, ..press }));
    let master = state.solve(output).unwrap();
    assert_eq!(slot(&master, A).clip, Some(rect(0, 0, 400, 600)));
    state.toggle_mode(Mode::Deck);
    assert_eq!(state.solve(output).unwrap(), deck);
    state.toggle_mode(Mode::Deck);
    assert_eq!(state.solve(output).unwrap(), master);
}

#[test]
fn restoring_master_geometry_does_not_reauthorize_an_old_grip() {
    let mut state = layout(&[A, B, C]);
    let output = rect(0, 0, 800, 400);
    state.set_mode(Mode::Deck);
    state.focus(C);
    let plan = state.solve(output).unwrap();
    let press = Point { x: 400, y: 50 };
    let moved = Point { x: 500, ..press };
    let grip = state.begin_resize(output, slot(&plan, C), press).unwrap();
    assert!(!state.edit_master(C, MasterEdit::DecreaseCount, output, |_| true));
    assert_eq!(
        state.preview_resize(grip, moved).unwrap().rect.origin.x,
        500
    );
    assert!(state.edit_master(C, MasterEdit::IncreaseCount, output, |_| true));
    assert!(state.edit_master(C, MasterEdit::DecreaseCount, output, |_| true));
    assert_eq!(state.solve(output).unwrap(), plan);
    assert_eq!(state.preview_resize(grip, moved), None);
    assert!(!state.resize(grip, moved));
}

#[test]
fn master_edits_share_the_dragged_divider_but_not_another_layouts_presets() {
    let mut state = layout(&[A, B, C, D]);
    state.masters = NonZeroUsize::new(2).unwrap();
    state.ratio = Ratio::new(3, 5).unwrap();
    let output = rect(0, 0, 900, 600);
    state.focus(B);
    state.pan(50);
    let strip = state.solve(output).unwrap();

    state.set_mode(Mode::Master);
    state.swap_groups(C, D);
    assert!(state.edit_master(B, MasterEdit::DecreaseCount, output, |_| true));
    assert!(state.edit_master(B, MasterEdit::CycleWidth, output, |_| true));
    let left = slot(&state.solve(output).unwrap(), A);
    assert_eq!(left.rect, rect(0, 0, 450, 600));
    let press = Point { x: 449, y: 20 };
    let grip = state.begin_resize(output, left, press).unwrap();
    assert!(state.resize(grip, Point { x: 599, ..press }));
    // A drag to 600/900 must advance from two thirds to one third.
    assert!(state.edit_master(A, MasterEdit::CycleWidth, output, |_| true));
    let master = state.solve(output).unwrap();
    assert_eq!(slot(&master, A).rect, rect(0, 0, 300, 600));
    assert_eq!(order(&master), [A, B, D, C]);

    state.toggle_mode(Mode::Deck);
    let initial = state.solve(output).unwrap();
    assert_eq!(slot(&initial, B).rect, rect(0, 300, 540, 300));
    assert!(state.edit_master(A, MasterEdit::IncreaseCount, output, |_| true));
    assert!(state.edit_master(A, MasterEdit::CycleWidth, output, |_| true));
    let deck = state.solve(output).unwrap();
    assert_eq!(slot(&deck, C).rect, rect(0, 400, 450, 200));
    assert_eq!(slot(&deck, D).clip, Some(rect(450, 0, 450, 600)));
    state.toggle_mode(Mode::Deck);
    assert_eq!(state.solve(output).unwrap(), master);
    state.toggle_mode(Mode::Deck);
    assert_eq!(state.solve(output).unwrap(), deck);
    state.set_mode(Mode::Scroll);
    assert_eq!(state.solve(output).unwrap(), strip);
}

#[test]
fn a_temporary_master_recovers_its_tab_unless_another_was_selected() {
    let mut state = layout(&[A, B, C, D]);
    let output = rect(0, 0, 800, 400);
    state.set_mode(Mode::Deck);
    state.focus(B);
    state.set_client(C, Limits::default(), None);
    let initial = state.solve(output).unwrap();
    assert_eq!(slot(&initial, B).tab_position(), Some((1, 2)));
    state.placement_mut(A).unwrap().visible = false;
    let promoted = state.solve(output).unwrap();
    assert_eq!(slot(&promoted, B).clip, Some(rect(0, 0, 400, 400)));
    assert_eq!(slot(&promoted, D).clip, Some(rect(400, 0, 400, 400)));
    state.set_client(C, Limits::default(), Some(output));
    assert_eq!(
        slot(&state.solve(output).unwrap(), D).tab_position(),
        Some((2, 2))
    );
    state.placement_mut(A).unwrap().visible = true;
    let restored = state.solve(output).unwrap();
    assert_eq!(slot(&restored, B).tab_position(), Some((1, 3)));
    state.masters = NonZeroUsize::new(2).unwrap();
    assert_eq!(
        slot(&state.solve(output).unwrap(), C).tab_position(),
        Some((1, 2))
    );
    state.masters = NonZeroUsize::MIN;
    assert_eq!(state.solve(output).unwrap(), restored);
    state.masters = NonZeroUsize::new(2).unwrap();
    state.focus(D);
    state.masters = NonZeroUsize::MIN;
    assert_eq!(
        slot(&state.solve(output).unwrap(), D).tab_position(),
        Some((3, 3))
    );
}

#[test]
fn a_single_pixel_follows_focus_without_losing_the_selected_tab() {
    let mut state = layout(&[A, B, C]);
    let pixel = rect(-5, 10, 1, 1);
    let oversized = Size::new(300, 200).unwrap();
    state.placement_mut(C).unwrap().limits = Limits::new(oversized, oversized).unwrap();
    state.set_mode(Mode::Deck);
    state.focus(C);
    let right = state.solve(pixel).unwrap();
    assert_eq!(slot(&right, A).clip, None);
    assert_eq!(slot(&right, C).clip, Some(pixel));
    assert_eq!(right.neighbor(C, Direction::Left), Some(A));
    state.focus(A);
    let left = state.solve(pixel).unwrap();
    assert_eq!(slot(&left, A).clip, Some(pixel));
    assert_eq!(slot(&left, C).clip, None);
    assert_eq!(left.neighbor(A, Direction::Right), Some(C));
    let both = state.solve(rect(-5, 10, 2, 1)).unwrap();
    assert_eq!(slot(&both, A).clip, Some(pixel));
    assert_eq!(slot(&both, C).rect.size, oversized);
    assert_eq!(slot(&both, C).clip, Some(rect(-4, 10, 1, 1)));
    assert_eq!(both.neighbor(C, Direction::Left), Some(A));
}
