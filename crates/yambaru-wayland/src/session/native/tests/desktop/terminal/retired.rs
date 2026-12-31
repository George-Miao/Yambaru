use wayland_client::delegate_noop;
use yambaru_core::geometry::{Point, Size};

use super::{
    A, Pressed, Rect, Released, Session, TestInput, Transfer, configure, focused, ms, ordinary,
    present, press, setup, typing,
};
use crate::session::tests::{Client, receive};

delegate_noop!(Client: ignore wayland_client::protocol::wl_region::WlRegion);

fn click(s: &mut Session, x: f64) {
    s.input(TestInput::Motion(x, 32., 11));
    s.input(TestInput::Button(0x110, true, 12));
    s.input(TestInput::Button(0x110, false, 13));
}

#[test]
fn an_early_terminal_flip_cannot_turn_a_click_into_a_dismissal() {
    let mut f = setup();
    let mut child = configure(&mut f.session, "viewer");
    f.submit(1, 1);
    child.map(&mut f.session);
    assert!(f.session.state.flipped(1, 1, ms(10)));
    f.session.state.update_workspaces().unwrap();
    f.submit(1, 2);
    click(&mut f.session, 48.);
    assert!(focused(&mut f));
    assert!(!child.focused(&mut f.session));
    assert!(child.client.pointer_enter.is_none());
    assert!(f.session.state.flipped(1, 2, ms(20)));
    press(&mut f.session, A);
    assert!(child.focused(&mut f.session));
    assert_eq!(child.client.keys, [(A, Pressed), (A, Released)]);
}

#[test]
fn a_rejected_return_keeps_only_the_fitted_viewer_inert() {
    for (x, restore) in [(48., true), (8., false)] {
        let mut f = setup();
        let terminal = f.session.state.focused_target().unwrap();
        let mut child = configure(&mut f.session, "viewer");
        child.map(&mut f.session);
        present(&mut f.session);
        assert!(child.focused(&mut f.session));
        child.close(&mut f.session);
        f.submit(1, 1);
        assert!(f.session.state.discard_scanout(1, 1));
        // The square buffer leaves a real background strip inside its slot.
        click(&mut f.session, x);
        assert!(!focused(&mut f));
        f.submit(1, 2);
        assert!(f.session.state.flipped(1, 2, ms(20)));
        if !restore {
            assert!(!focused(&mut f));
            click(&mut f.session, 48.);
        }
        typing(&mut f, terminal);
    }
}

#[test]
fn a_rejected_return_keeps_the_viewers_dialog_overhang_inert() {
    let mut f = setup();
    let s = &mut f.session;
    let terminal = s.state.focused_target().unwrap();
    let mut neighbor = ordinary(s, "neighbor");
    let under = s.state.focused_target().unwrap();
    s.workspace_float(
        terminal.placement,
        Some(Rect {
            origin: Point { x: 24, y: 16 },
            size: Size::new(32, 32).unwrap(),
        }),
    )
    .unwrap();
    assert_eq!(s.workspace_focus(terminal).unwrap(), Transfer::Applied);
    present(s);
    let mut viewer = configure(s, "viewer");
    viewer.root.set_buffer_scale(2);
    viewer.map(s);
    present(s);
    assert!(viewer.focused(s));
    let owner = s.state.focused_target().unwrap();
    assert_eq!(s.state.workspace_target_at((20., 32.).into()), Some(under));

    // The 64-wide dialog on the 32-wide viewer spans [8, 72), over
    // background on the left and the neighbor on both sides.
    let qh = viewer.queue.handle();
    let (dialog, hint) = viewer.client.dialog(&qh);
    hint.set_modal();
    viewer.conn.flush().unwrap();
    s.dispatch().unwrap();
    receive(&mut viewer.queue, &mut viewer.client);
    let mask = viewer
        .client
        .compositor
        .as_ref()
        .unwrap()
        .create_region(&qh, ());
    mask.add(0, 0, 48, 64);
    dialog.set_input_region(Some(&mask));
    let file = tempfile::tempfile().unwrap();
    file.set_len(16384).unwrap();
    viewer.client.attach_buffer(&qh, &dialog, &file);
    viewer.conn.flush().unwrap();
    s.server.dispatch(&mut s.state).unwrap();
    present(s);
    assert_eq!(s.state.workspace_target_at((12., 32.).into()), Some(owner));
    assert_eq!(s.state.workspace_target_at((20., 32.).into()), Some(owner));
    assert_eq!(s.state.workspace_target_at((60., 32.).into()), Some(under));

    for root in [&viewer.root, &dialog] {
        root.attach(None, 0, 0);
        root.commit();
    }
    viewer.conn.flush().unwrap();
    s.server.dispatch(&mut s.state).unwrap();
    s.state.update_workspaces().unwrap();
    f.submit(1, 1);
    assert!(f.session.state.discard_scanout(1, 1));
    let s = &mut f.session;
    click(s, 12.);
    click(s, 20.);
    assert!(!neighbor.focused(s));
    assert!(neighbor.client.pointer_enter.is_none());
    assert_eq!(s.state.workspace_target_at((72., 32.).into()), Some(under));
    f.submit(1, 2);
    assert!(f.session.state.flipped(1, 2, ms(20)));
    typing(&mut f, terminal);
    click(&mut f.session, 20.);
    assert!(neighbor.focused(&mut f.session));
    assert!(neighbor.client.pointer_enter.is_some());
}

#[test]
fn a_retired_float_does_not_expose_the_window_under_it() {
    let mut f = setup();
    let s = &mut f.session;
    let terminal = s.state.focused_target().unwrap();
    let mut neighbor = ordinary(s, "neighbor");
    s.workspace_float(
        terminal.placement,
        Some(Rect {
            origin: Point { x: 32, y: 16 },
            size: Size::new(32, 32).unwrap(),
        }),
    )
    .unwrap();
    assert_eq!(s.workspace_focus(terminal).unwrap(), Transfer::Applied);
    present(s);
    let mut child = configure(s, "viewer");
    child.map(s);
    present(s);
    assert!(child.focused(s));
    child.close(s);
    click(s, 48.);
    assert!(!neighbor.focused(s));
    assert!(neighbor.client.pointer_enter.is_none());
    click(s, 24.);
    assert!(neighbor.focused(s));
    assert!(neighbor.client.pointer_enter.is_some());
}
