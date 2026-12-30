use std::fs::File;
use std::io::Write;

use yambaru_core::control::Target;

use super::Action::{
    CycleHeight, FocusLeft, FocusRight, StackLeft, ToggleGrid, ToggleLayout, ToggleMonocle,
    ToggleSplit, ToggleTabs, ToggleVertical,
};
use super::{Action, Fixture, Mode, TestInput, attach, ms, two_tiles};

fn buffer(gray: u8) -> File {
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&[gray; 16384]).unwrap();
    file
}

fn tile(f: &Fixture, x: usize, y: usize, gray: u8, owner: Target) {
    let offset = y * 400 + x * 4;
    assert_eq!(f.slot.0[offset..offset + 3], [gray; 3], "({x}, {y})");
    assert_eq!(
        f.session
            .state
            .workspace_target_at((x as f64, y as f64).into()),
        Some(owner)
    );
}

fn show(f: &mut Fixture, frame: &mut u32) {
    *frame += 1;
    f.session.state.update_workspaces().unwrap();
    f.submit(1, (*frame).into());
    assert!(f.session.state.flipped(1, (*frame).into(), ms(*frame * 10)));
}

fn act(f: &mut Fixture, frame: &mut u32, action: Action) {
    f.session.state.shortcut(action, None);
    show(f, frame);
}

fn round_trip(f: &mut Fixture, frame: &mut u32, tiles: [(Target, u8); 3]) {
    let [(first, _), ..] = tiles;
    let head = first.output;
    let home = first.placement.workspace;
    for (action, mode, points) in [
        (
            ToggleVertical,
            Mode::Vertical,
            [(24, 16), (72, 16), (48, 48)],
        ),
        (ToggleSplit, Mode::Split, [(24, 32), (72, 16), (72, 48)]),
        (ToggleGrid, Mode::Grid, [(24, 16), (24, 48), (72, 32)]),
        (ToggleLayout, Mode::Master, [(24, 32), (72, 16), (72, 48)]),
    ] {
        act(f, frame, action.clone());
        assert_eq!(
            f.session.displayed_workspace(head),
            Some((home, mode, false))
        );
        assert_eq!(f.session.workspace_scene().unwrap().views(head).count(), 3);
        for ((x, y), (owner, gray)) in points.into_iter().zip(tiles) {
            tile(f, x, y, gray, owner);
        }
        act(f, frame, action);
        assert_eq!(
            f.session.displayed_workspace(head),
            Some((home, Mode::Scroll, false))
        );
    }
}

#[test]
fn layout_round_trips_keep_survivors_and_insert_the_new_client_once() {
    // Both master and grid must survive an edit made outside that layout.
    for (away, mode) in [(ToggleLayout, Mode::Master), (ToggleGrid, Mode::Grid)] {
        let mut f = two_tiles();
        // Keep the cursor crosshair out of the client samples.
        f.session.input(TestInput::Motion(94., 62., 1));
        let mut frame = 0;
        let a = f
            .session
            .state
            .workspace_target_at((24., 32.).into())
            .unwrap();
        let b = f.session.state.focused_target().unwrap();
        let head = b.output;
        let home = b.placement.workspace;
        // Horizontal: a/b tabs with b at two thirds when expanded.
        // Vertical: a and b side by side on the same band.
        for action in [
            ToggleLayout,
            StackLeft,
            CycleHeight,
            ToggleTabs,
            ToggleVertical,
            StackLeft,
            ToggleVertical,
        ] {
            act(&mut f, &mut frame, action);
        }
        assert_eq!(f.session.displayed_tab(b), Some((2, 2)));
        let (conn, _queue, mut old, _root) = attach(&mut f.session, &buffer(220));
        show(&mut f, &mut frame);
        let c = f.session.state.focused_target().unwrap();
        round_trip(&mut f, &mut frame, [(a, 73), (b, 185), (c, 220)]);

        // Leave monocle's insertion point at a rather than the last tile.
        act(&mut f, &mut frame, ToggleMonocle);
        tile(&f, 48, 32, 220, c);
        act(&mut f, &mut frame, FocusRight);
        tile(&f, 48, 32, 73, a);
        act(&mut f, &mut frame, ToggleMonocle);
        act(&mut f, &mut frame, away.clone());
        assert_eq!(
            f.session.displayed_workspace(head),
            Some((home, mode, false))
        );
        old.toplevel.take().unwrap().destroy();
        conn.flush().unwrap();
        f.dispatch();
        show(&mut f, &mut frame);
        let _new = attach(&mut f.session, &buffer(135));
        show(&mut f, &mut frame);
        let d = f.session.state.focused_target().unwrap();
        assert_ne!(c, d);
        assert_eq!(f.session.displayed_role(c), None);
        act(&mut f, &mut frame, away);
        round_trip(&mut f, &mut frame, [(a, 73), (b, 185), (d, 135)]);

        act(&mut f, &mut frame, ToggleMonocle);
        assert_eq!(
            f.session.displayed_workspace(head),
            Some((home, Mode::Monocle, false))
        );
        tile(&f, 48, 32, 135, d);
        for (owner, gray) in [(b, 185), (a, 73), (d, 135)] {
            act(&mut f, &mut frame, FocusRight);
            tile(&f, 48, 32, gray, owner);
            assert_eq!(f.session.workspace_keyboard(), Some((head, Some(owner))));
        }
        act(&mut f, &mut frame, ToggleMonocle);
        assert_eq!(f.session.displayed_tab(b), Some((2, 2)));
        tile(&f, 24, 32, 185, b);
        tile(&f, 72, 32, 135, d);
        act(&mut f, &mut frame, FocusLeft);
        act(&mut f, &mut frame, ToggleTabs);
        tile(&f, 24, 21, 73, a);
        tile(&f, 24, 22, 185, b);
        tile(&f, 72, 32, 135, d);
    }
}
