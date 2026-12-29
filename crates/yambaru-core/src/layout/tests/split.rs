use super::*;

#[test]
fn a_deep_edit_is_local_and_a_hidden_sibling_does_not_absorb_the_next_edit() {
    let mut state = layout(&[A, B, C]);
    let output = rect(-600, -80, 900, 601);
    state.set_mode(Mode::Split);
    let initial = state.solve(output).unwrap();
    assert_eq!(slot(&initial, A).rect, rect(-600, -80, 450, 601));
    assert_eq!(slot(&initial, B).rect, rect(-150, -80, 450, 300));
    assert_eq!(slot(&initial, C).rect, rect(-150, 220, 450, 301));
    assert!(state.edit_split(C, SplitEdit::CycleRatio, |_| true));
    assert!(state.edit_split(B, SplitEdit::Rotate, |_| true));
    let row = state.solve(output).unwrap();
    assert_eq!(slot(&row, A), slot(&initial, A));
    assert_eq!(slot(&row, B).rect, rect(-150, -80, 150, 601));
    assert_eq!(slot(&row, C).rect, rect(0, -80, 300, 601));
    state.placement_mut(C).unwrap().visible = false;
    assert!(!state.edit_split(C, SplitEdit::Rotate, |_| true));
    assert!(state.edit_split(B, SplitEdit::Rotate, |_| true));
    let pair = state.solve(output).unwrap();
    assert_eq!(order(&pair), [A, B]);
    assert_eq!(slot(&pair, B).rect, rect(-600, 220, 900, 301));
    state.placement_mut(C).unwrap().visible = true;
    let restored = state.solve(output).unwrap();
    assert_eq!(slot(&restored, A).rect, rect(-600, -80, 900, 300));
    assert_eq!(slot(&restored, B).rect, rect(-600, 220, 300, 301));
    assert_eq!(slot(&restored, C).rect, rect(-300, 220, 600, 301));
    assert_eq!(restored.neighbor(B, Direction::Up), Some(A));
    assert_eq!(restored.neighbor(B, Direction::Right), Some(C));
}

#[test]
fn a_detached_leaf_collapses_only_its_parent_and_rejoins_once() {
    let mut state = layout(&[A, B, C]);
    let output = rect(0, 0, 900, 600);
    state.focus(B);
    assert!(state.edit_column(B, ColumnEdit::StackLeft, |_| true));
    assert!(state.edit_column(B, ColumnEdit::ToggleTabs, |_| true));
    let tabs = state.solve(output).unwrap();
    state.toggle_mode(Mode::Split);
    assert!(state.edit_split(A, SplitEdit::CycleRatio, |_| true));
    assert!(state.focus(B));
    assert!(state.insert(D, Limits::default()));
    assert!(!state.insert(D, Limits::default()));
    let branch = state.solve(output).unwrap();
    assert_eq!(order(&branch), [A, B, D, C]);
    assert_eq!(slot(&branch, A).rect, rect(0, 0, 600, 600));
    assert_eq!(slot(&branch, B).rect, rect(600, 0, 150, 300));
    assert_eq!(slot(&branch, D).rect, rect(750, 0, 150, 300));
    assert_eq!(slot(&branch, C).rect, rect(600, 300, 300, 300));
    state.toggle_mode(Mode::Monocle);
    state.toggle_mode(Mode::Grid);
    assert!(state.remove(B));
    assert!(!state.remove(B));
    state.toggle_mode(Mode::Grid);
    state.toggle_mode(Mode::Monocle);
    let collapsed = state.solve(output).unwrap();
    assert_eq!(order(&collapsed), [A, D, C]);
    assert_eq!(slot(&collapsed, C), slot(&branch, C));
    assert_eq!(slot(&collapsed, D).rect, rect(600, 0, 300, 300));
    assert!(state.insert(B, Limits::default()));
    let rejoined = state.solve(output).unwrap();
    assert_eq!(order(&rejoined), [A, D, B, C]);
    assert_eq!(slot(&rejoined, B).rect, slot(&branch, D).rect);
    assert!(state.swap_groups(B, D));
    assert_eq!(state.solve(output).unwrap(), branch);
    assert!(state.remove(D));
    state.toggle_mode(Mode::Split);
    let scroll = state.solve(output).unwrap();
    assert_eq!(order(&scroll), [A, B, C]);
    assert_eq!(slot(&scroll, A).tab_position(), None);
    assert_ne!(slot(&scroll, B).tab, slot(&tabs, B).tab);
}

#[test]
fn floats_and_expansions_collapse_without_consuming_the_underlying_fork() {
    let mut state = layout(&[A, B]);
    let output = rect(60, -20, 601, 401);
    state.reserved.top = 20;
    state.gaps.outer = 4;
    state.gaps.inner = 3;
    state.gaps.single = Some(11);
    state.set_mode(Mode::Split);
    let pair = state.solve(output).unwrap();
    assert_eq!(slot(&pair, A).rect, rect(64, 4, 295, 373));
    assert_eq!(slot(&pair, B).rect, rect(362, 4, 295, 373));
    assert!(state.toggle_floating(A, output, Size::new(50, 80).unwrap()));
    let floated = state.solve(output).unwrap();
    assert_eq!(slot(&floated, A).layer, Layer::Float);
    assert_eq!(slot(&floated, B).rect, rect(71, 11, 579, 359));
    for id in [A, B] {
        assert!(!state.edit_split(id, SplitEdit::Rotate, |_| true));
    }
    assert!(state.toggle_floating(A, output, output.size));
    assert!(state.expand(Some((B, Expansion::Fullscreen))));
    assert!(!state.edit_split(B, SplitEdit::CycleRatio, |_| true));
    assert_eq!(slot(&state.solve(output).unwrap(), B).rect, output);
    assert!(state.expand(None));
    assert_eq!(state.solve(output).unwrap(), pair);
}

#[test]
fn sibling_minima_cross_a_nested_fork_and_gaps_yield_before_clipping_clients() {
    let mut state = layout(&[A, B, C]);
    state.set_mode(Mode::Split);
    state.gaps.inner = 20;
    for (id, width, height) in [(A, 100, 25), (B, 170, 110), (C, 210, 130)] {
        state.placement_mut(id).unwrap().limits = Limits::new(
            Size::new(width, height).unwrap(),
            Size::new(1000, 1000).unwrap(),
        )
        .unwrap();
    }
    let exact = state.solve(rect(-52, -19, 314, 240)).unwrap();
    assert_eq!(slot(&exact, A).clip, Some(rect(-52, -19, 100, 240)));
    assert_eq!(slot(&exact, B).clip, Some(rect(52, -19, 210, 110)));
    assert_eq!(slot(&exact, C).clip, Some(rect(52, 91, 210, 130)));
    for units in [120, 150, 180, 240] {
        let scale = Scale::new(units).unwrap();
        let top = scale.pixels(slot(&exact, B).clip.unwrap());
        let bottom = scale.pixels(slot(&exact, C).clip.unwrap());
        assert_eq!(top.bottom, bottom.top);
    }
    let too_small = state.solve(rect(0, 0, 150, 100)).unwrap();
    assert_eq!(slot(&too_small, B).rect, rect(75, 0, 170, 110));
    assert_eq!(slot(&too_small, B).clip, Some(rect(75, 0, 75, 50)));
    assert_eq!(slot(&too_small, C).clip, Some(rect(75, 50, 75, 50)));
    assert_eq!(too_small.neighbor(B, Direction::Left), Some(A));
    assert_eq!(too_small.neighbor(B, Direction::Down), Some(C));
    state.placement_mut(A).unwrap().limits =
        Limits::new(Size::new(500, 25).unwrap(), Size::new(1000, 1000).unwrap()).unwrap();
    let clipped = state.solve(rect(0, 0, 150, 100)).unwrap();
    assert_eq!(clipped.neighbor(A, Direction::Right), Some(B));
    for id in [A, B, C] {
        state.focus(id);
        let pixel = rect(4, 5, 1, 1);
        let tiny = state.solve(pixel).unwrap();
        assert_eq!(slot(&tiny, id).clip, Some(pixel));
        assert_eq!(tiny.slots.iter().filter(|s| s.clip.is_some()).count(), 1);
    }
}

#[test]
fn a_fixed_width_sibling_never_consumes_extra_space_when_both_minima_cannot_fit() {
    let mut state = layout(&[A, B]);
    let output = rect(10, 10, 200, 80);
    let fixed = Limits::new(Size::new(10, 1).unwrap(), Size::new(10, 500).unwrap()).unwrap();
    let wide = Limits::new(Size::new(195, 1).unwrap(), Size::new(400, 500).unwrap()).unwrap();
    for mode in [Mode::Split, Mode::Master] {
        state.set_mode(mode);
        for (small, large, start) in [(A, B, 20), (B, A, 10)] {
            state.placement_mut(small).unwrap().limits = fixed;
            state.placement_mut(large).unwrap().limits = wide;
            let plan = state.solve(output).unwrap();
            assert_eq!(slot(&plan, small).rect.size.width(), 10);
            assert_eq!(slot(&plan, large).rect.size.width(), 195);
            assert_eq!(slot(&plan, large).clip, Some(rect(start, 10, 190, 80)));
        }
    }
}

#[test]
fn repeated_subdivision_keeps_the_focused_leaf_reachable_on_a_tiny_head() {
    let mut state = layout(&[A]);
    state.set_mode(Mode::Split);
    state.focus(A);
    for i in 1..=512 {
        state.insert(WindowId::new(2, i, 1), Limits::default());
    }
    let pixel = rect(-1, 4, 1, 1);
    let crowded = state.solve(pixel).unwrap();
    assert_eq!(slot(&crowded, A).clip, Some(pixel));
    assert!(crowded.slots.iter().skip(1).all(|slot| slot.clip.is_none()));
    assert!(state.remove(A));
    let collapsed = state.solve(pixel).unwrap();
    assert_eq!(slot(&collapsed, WindowId::new(2, 512, 1)).clip, Some(pixel));
}

#[test]
fn a_failed_signed_projection_leaves_all_saved_ratios_intact() {
    let mut state = layout(&[A, B, C]);
    state.set_mode(Mode::Split);
    state.edit_split(A, SplitEdit::CycleRatio, |_| true);
    assert_eq!(
        state.solve(rect(i32::MAX - 2, 0, 9, 9)),
        Err(CoordinateOverflow)
    );
    assert_eq!(
        state.solve(rect(0, i32::MAX, 9, 9)),
        Err(CoordinateOverflow)
    );
    let plan = state.solve(rect(-10, 4, 9, 9)).unwrap();
    assert_eq!(slot(&plan, A).rect, rect(-10, 4, 6, 9));
    assert_eq!(slot(&plan, C).clip, Some(rect(-4, 8, 3, 5)));
}
