use std::fs::File;
use std::io::Write;
use std::time::{Duration, Instant};

use wayland_client::Proxy;
use wayland_server::Resource;
use yambaru_core::control::Target;

use super::Action::{
    CycleHeight, FocusLeft, FocusRight, StackLeft, ToggleGrid, ToggleLayout, ToggleMonocle,
    ToggleSplit, ToggleTabs, ToggleVertical,
};
use super::{Action, Fixture, HEAD, Mode, TestInput, add_right, attach, desktop, ms, two_tiles};
use crate::session::tests::configure_window;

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

#[test]
fn a_virtual_desktop_keeps_the_visible_tile_until_the_next_workspace_frame() {
    let mut f = two_tiles();
    let right = f.session.state.keyboard.current_focus().unwrap();
    f.session.input(TestInput::Motion(72., 48., 1));
    assert_eq!(f.session.state.pointer.current_focus(), Some(right.clone()));

    // The cursor lies outside both clients' unprojected 64x64 buffers.
    // Register a third tile, but leave the displayed stack untouched.
    f.session.next_frame = Instant::now() + Duration::from_secs(5);
    let third = configure_window(&mut f.session, &f.conn, &mut f.queue, &mut f.client);
    f.session.input(TestInput::Motion(73., 48., 2));
    assert_eq!(f.session.state.pointer.current_focus(), Some(right));

    f.client
        .attach_buffer(&f.queue.handle(), &third, &buffer(209));
    f.dispatch();
    f.session.state.update_workspaces().unwrap();
    f.session.present_workspaces().unwrap();
    assert_eq!(
        f.session.state.pointer.current_focus(),
        f.session.state.keyboard.current_focus()
    );
    assert_eq!(
        f.session
            .state
            .pointer
            .current_focus()
            .unwrap()
            .id()
            .protocol_id(),
        third.id().protocol_id()
    );
}

#[cfg(feature = "test-input")]
#[test]
fn workspace_return_shows_the_committed_tile_on_the_first_frame() {
    let mut f = super::desktop_at(128, 64);
    f.session.workspace_time(Duration::ZERO).unwrap();
    let start = f.session.state.started;
    let mut keys = f.conn.new_event_queue();
    f.client
        .seat
        .as_ref()
        .unwrap()
        .get_keyboard(&keys.handle(), ());
    let mut focused = |f: &mut Fixture| {
        assert_eq!(f.done(), []);
        keys.dispatch_pending(&mut f.client).unwrap();
        f.client.focused.as_ref() == Some(&f.surface)
    };

    // Answer the initial placement with a 64x64 tile. From here on, read
    // only the keyboard queue so no further XDG configure is acknowledged.
    assert!(focused(&mut f));
    f.queue.dispatch_pending(&mut f.client).unwrap();
    f.client
        .attach_buffer(&f.queue.handle(), &f.surface, &buffer(73));
    f.dispatch();
    f.session.state.prepare_workspaces().unwrap();
    f.session.dispatch_virtual(start).unwrap();
    assert_eq!(f.session.workspace_pixel(HEAD, 32, 32), Some([73; 3]));

    super::shortcut(&mut f.session, Action::NextWorkspace);
    f.session.state.prepare_workspaces().unwrap();
    f.session.dispatch_virtual(start + ms(8)).unwrap();
    assert_ne!(f.session.workspace_pixel(HEAD, 32, 32), Some([73; 3]));
    assert!(!focused(&mut f));

    super::shortcut(&mut f.session, Action::PreviousWorkspace);
    f.session.state.prepare_workspaces().unwrap();
    assert!(!focused(&mut f));
    f.session.dispatch_virtual(start + ms(16)).unwrap();
    assert_eq!(f.session.workspace_pixel(HEAD, 32, 32), Some([73; 3]));
    assert!(focused(&mut f));
}

#[cfg(feature = "test-input")]
#[test]
fn focus_and_swaps_reveal_static_columns_on_the_first_frame_in_both_directions() {
    let mut f = super::desktop_at(128, 64);
    f.session.workspace_time(Duration::ZERO).unwrap();
    assert_eq!(f.done(), []);
    f.queue.dispatch_pending(&mut f.client).unwrap();
    f.client
        .attach_buffer(&f.queue.handle(), &f.surface, &buffer(73));
    f.dispatch();
    let _middle = attach(&mut f.session, &buffer(145));
    let _last = attach(&mut f.session, &buffer(220));
    f.session.present_workspaces().unwrap();

    // The leftmost tile is fully clipped. Leave all three clients idle:
    // movement must not require another configure response from any of them.
    let start = f.session.state.started;
    let pixels = |f: &Fixture| [16, 64].map(|x| f.session.workspace_pixel(HEAD, x, 16).unwrap());
    assert_eq!(pixels(&f), [[145; 3], [220; 3]]);
    for (at, action, left, center) in [
        (8, FocusLeft, 73, 145),
        (16, FocusRight, 145, 220),
        (24, Action::MoveColumnLeft, 73, 220),
        (32, Action::MoveColumnRight, 145, 220),
    ] {
        super::shortcut(&mut f.session, action);
        f.session.state.prepare_workspaces().unwrap();
        f.session.dispatch_virtual(start + ms(at)).unwrap();
        assert_eq!(pixels(&f), [[left; 3], [center; 3]], "at {at} ms");
        assert_eq!(
            f.session.state.workspace_target_at((64., 32.).into()),
            f.session.state.focused_target()
        );
    }
}

#[test]
fn deck_needs_a_replacement_flip_before_the_hidden_tab_can_receive_input() {
    let mut f = two_tiles();
    f.session.input(TestInput::Motion(94., 62., 1));
    let master = f
        .session
        .state
        .workspace_target_at((24., 32.).into())
        .unwrap();
    let first = f.session.state.focused_target().unwrap();
    let _last = attach(&mut f.session, &buffer(220));
    let mut frame = 0;
    show(&mut f, &mut frame);
    let last = f.session.state.focused_target().unwrap();
    assert_ne!(last, first);
    act(&mut f, &mut frame, Action::ToggleDeck);
    tile(&f, 24, 32, 73, master);
    tile(&f, 72, 32, 220, last);
    assert_eq!(f.session.displayed_tab(last), Some((2, 2)));
    let owner = f.session.state.keyboard.current_focus().unwrap();

    f.session.state.shortcut(Action::FocusDown, None);
    f.session.state.update_workspaces().unwrap();
    f.submit(1, 3);
    assert!(f.session.state.discard_scanout(1, 3));
    f.submit(1, 4);
    assert_eq!(
        f.session.state.keyboard.current_focus().as_ref(),
        Some(&owner)
    );
    assert_eq!(f.session.displayed_role(first), None);
    assert_ne!(
        f.session.state.workspace_target_at((72., 32.).into()),
        Some(first)
    );
    assert!(f.session.state.flipped(1, 4, ms(40)));
    assert_eq!(
        f.session.workspace_keyboard(),
        Some((first.output, Some(first)))
    );
    assert_eq!(f.session.displayed_tab(first), Some((1, 2)));
    assert_eq!(f.session.displayed_role(last), None);
    tile(&f, 24, 32, 73, master);
    tile(&f, 72, 32, 185, first);
}

#[test]
fn fullscreen_requires_a_live_receipt_not_a_simulation_or_submission() {
    let mut f = desktop();
    let mut frame = 0;
    act(&mut f, &mut frame, Action::ToggleSimulatedFullscreen);
    assert!(!f.session.state.fullscreen_presented(HEAD));

    f.session.state.shortcut(Action::ToggleFullscreen, None);
    f.session.state.update_workspaces().unwrap();
    f.submit(1, 2);
    assert!(!f.session.state.fullscreen_presented(HEAD));
    assert!(f.session.state.discard_scanout(1, 2));
    assert!(!f.session.state.fullscreen_presented(HEAD));
    f.submit(1, 3);
    assert!(f.session.state.flipped(1, 3, ms(30)));
    assert!(f.session.state.fullscreen_presented(HEAD));

    // A later flip for the same client cannot resurrect an unmapped role.
    f.submit(1, 4);
    assert!(f.session.state.fullscreen_presented(HEAD));
    f.surface.attach(None, 0, 0);
    f.surface.commit();
    f.dispatch();
    assert!(!f.session.state.fullscreen_presented(HEAD));
    assert!(f.session.state.flipped(1, 4, ms(40)));
    assert!(!f.session.state.fullscreen_presented(HEAD));
}

#[test]
fn fullscreen_stops_for_a_queued_overview_even_after_cancellation() {
    let mut f = desktop();
    let mut frame = 0;
    act(&mut f, &mut frame, Action::ToggleFullscreen);
    assert!(f.session.state.fullscreen_presented(HEAD));
    f.session.state.shortcut(Action::Overview, None);
    f.submit(1, 2);
    f.session.state.cancel_navigation();
    assert!(!f.session.state.fullscreen_presented(HEAD));
    assert!(f.session.state.discard_scanout(1, 2));
    // Retiring a queue entry alone is not a physical replacement. When
    // KMS confirms that it actually latched, withdraw the prior authority.
    assert!(f.session.state.fullscreen_presented(HEAD));
    f.session.state.withdraw_scanout(HEAD);
    assert!(!f.session.state.fullscreen_presented(HEAD));
    f.submit(1, 3);
    assert!(!f.session.state.fullscreen_presented(HEAD));
    assert!(f.session.state.flipped(1, 3, ms(30)));
    assert!(f.session.state.fullscreen_presented(HEAD));
    assert!(f.session.state.request_lock());
    assert!(!f.session.state.fullscreen_presented(HEAD));
}

#[test]
fn latched_unverified_replacement_withdraws_only_the_affected_heads_input() {
    let mut f = desktop();
    add_right(&mut f.session);
    f.session.state.shortcut(Action::ToggleFullscreen, None);
    f.session.state.update_workspaces().unwrap();
    f.session.present_workspaces().unwrap();
    let point = (48., 32.).into();
    f.session.input(TestInput::Motion(48., 32., 1));
    let selected = f.session.state.focused_target().unwrap();
    assert_eq!(f.session.state.workspace_target_at(point), Some(selected));
    assert!(f.session.state.pointer.current_focus().is_some());
    let before = f.session.workspace_status(HEAD).unwrap();
    let peer = f.session.workspace_status(1).unwrap();
    f.submit(1, 2);
    assert!(f.session.state.discard_scanout(1, 2));
    f.session.state.withdraw_scanout(HEAD);
    assert!(f.session.workspace_status(HEAD).is_none());
    assert_eq!(f.session.workspace_status(1), Some(peer));
    assert!(f.session.state.workspace_target_at(point).is_none());
    assert!(f.session.state.window_at(point).is_none());
    assert!(f.session.state.focused().is_none());
    f.session.input(TestInput::Motion(48., 32., 12));
    assert!(f.session.state.pointer.current_focus().is_none());
    f.submit(1, 3);
    assert!(f.session.state.workspace_target_at(point).is_none());
    assert!(f.session.state.flipped(1, 3, ms(30)));
    assert_eq!(f.session.workspace_status(HEAD), Some(before));
    assert_eq!(f.session.workspace_status(1), Some(peer));
    assert_eq!(f.session.state.workspace_target_at(point), Some(selected));
}

#[test]
fn fullscreen_follows_only_the_presented_head_and_stops_for_overview() {
    let mut f = desktop();
    let s = &mut f.session;
    add_right(s);
    s.state.shortcut(Action::ToggleFullscreen, None);
    s.state.update_workspaces().unwrap();
    s.present_workspaces().unwrap();
    s.input(TestInput::Motion(48., 32., 1));
    assert!(s.state.fullscreen_presented(HEAD));
    assert!(!s.state.fullscreen_presented(1));

    s.state.shortcut(Action::Overview, None);
    assert!(!s.state.fullscreen_presented(HEAD));
    s.present_workspaces().unwrap();
    assert_eq!(
        s.workspace_status(HEAD).unwrap().mode,
        crate::WorkspaceMode::Overview
    );
    assert!(!s.state.fullscreen_presented(HEAD));
    s.state.cancel_navigation();
    assert!(!s.state.fullscreen_presented(HEAD));
    s.present_workspaces().unwrap();
    assert!(s.state.fullscreen_presented(HEAD));

    s.state.shortcut(Action::ToggleFullscreen, None);
    assert!(!s.state.fullscreen_presented(HEAD));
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
