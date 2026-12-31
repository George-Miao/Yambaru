use yambaru_core::layout::Mode;

use super::{
    Direct, REPLACE, Role, TestInput, Transfer, configure, ordinary, present, press, setup, start,
    typing,
};

#[test]
fn clicking_the_same_owner_does_not_cancel_a_slow_launch() {
    let mut f = setup();
    let s = &mut f.session;
    let terminal = s.state.focused_target().unwrap();
    let mut viewer = configure(s, "viewer");
    s.input(TestInput::Motion(48., 32., 8));
    s.input(TestInput::Button(0x110, true, 9));
    s.input(TestInput::Button(0x110, false, 10));
    present(s);
    assert_eq!(s.state.focused_target(), Some(terminal));
    press(s, REPLACE);
    assert_eq!(s.take_desktop_request(), None);
    viewer.map(s);
    present(s);
    assert!(viewer.focused(s));
    assert_eq!(s.displayed_role(terminal), None);
}

#[test]
fn a_fresh_press_can_replace_before_a_superseded_peer_maps() {
    let mut f = setup();
    let s = &mut f.session;
    let terminal = s.state.focused_target().unwrap();
    let mut late = configure(s, "viewer");
    let mut other = ordinary(s, "elsewhere");
    assert!(other.focused(s));
    assert_eq!(s.workspace_focus(terminal).unwrap(), Transfer::Applied);
    present(s);
    let mut fresh = configure(s, "viewer");
    late.map(s);
    present(s);
    assert!(!late.focused(s));
    assert_eq!(s.state.focused_target(), Some(terminal));
    assert_eq!(s.displayed_role(terminal), Some(Role::Owner));
    fresh.map(s);
    present(s);
    assert!(fresh.focused(s));
    assert_eq!(s.displayed_role(terminal), None);
    assert_eq!(late.client.focus_edges, 0);
}

#[test]
fn cancelling_undrained_host_actions_releases_the_terminal_immediately() {
    let mut f = setup();
    let s = &mut f.session;
    let terminal = s.state.focused_target().unwrap();
    press(s, REPLACE);
    assert!(s.state.direct_launch_deadline().is_some());
    s.state.cancel_keys();
    assert_eq!(s.take_desktop_request(), None);
    assert_eq!(s.state.direct_launch_deadline(), None);
    let mut child = configure(s, "viewer");
    child.map(s);
    present(s);
    assert!(child.focused(s));
    assert_eq!(s.displayed_role(terminal), None);
}

#[test]
fn first_buffer_not_registration_order_selects_the_viewer_on_a_shared_connection() {
    for reverse in [false, true] {
        let mut f = setup();
        let s = &mut f.session;
        let terminal = s.state.focused_target().unwrap();
        let mut app = configure(s, "viewer");
        let first = app.map_pair(s, reverse, false);
        assert_eq!(app.focused(s), !reverse);
        assert_eq!(app.client.focused.as_ref(), Some(&first));
        let owner = s.state.focused_target().unwrap();
        let desktop = s.workspace_scene().unwrap().desktop();
        assert_eq!(
            desktop.terminal_for(owner.placement.window),
            Some(terminal.placement.window)
        );
        assert_eq!(desktop.windows().count(), 3);
        assert_eq!(app.client.focus_edges, 1);
    }
}

#[test]
fn exit_releases_the_slot_even_when_a_helper_holds_the_wayland_socket() {
    let mut f = setup();
    let s = &mut f.session;
    let terminal = s.state.focused_target().unwrap();
    let mut viewer = configure(s, "viewer");
    viewer.map(s);
    present(s);
    assert!(viewer.focused(s));
    let child = s.state.focused_target().unwrap().placement.window;
    // Keep the entire connection alive past exit. No client unmap or EOF
    // is responsible for returning focus to the original terminal.
    drop(viewer.program.take().unwrap());
    s.server.dispatch(&mut s.state).unwrap();
    present(s);
    assert!(
        !s.workspace_scene()
            .unwrap()
            .desktop()
            .windows()
            .any(|w| w == child)
    );
    typing(&mut f, terminal);
    drop(viewer);
}

#[test]
fn a_cancelled_sibling_cannot_rewrite_a_later_workspace_return() {
    for (reverse, retire) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut f = setup();
        let s = &mut f.session;
        let home = s.state.focused_target().unwrap().placement.workspace;
        s.workspace_layout(home, Mode::Grid).unwrap();
        present(s);
        let (peer, _program) = start(s);
        let mut owner = ordinary(s, "elsewhere");
        assert!(owner.focused(s));
        let chosen = s.state.focused_target().unwrap();
        let mut late = Direct::configure(s, peer, "viewer");
        late.map_pair(s, reverse, retire);
        assert!(owner.focused(s));
        let tail = *s
            .workspace_scene()
            .unwrap()
            .desktop()
            .list(chosen.output)
            .unwrap()
            .last()
            .unwrap();
        s.workspace_activate(tail).unwrap();
        present(s);
        assert!(!owner.focused(s));
        s.workspace_activate(home).unwrap();
        present(s);
        assert_eq!(s.state.focused_target(), Some(chosen));
        assert!(owner.focused(s));
        assert!(!late.focused(s));
        assert_eq!(late.client.focus_edges, 0);
    }
}
