use std::io::Read;
use std::os::unix::net::UnixStream;

use wayland_client::protocol::wl_keyboard::KeyState::{Pressed, Released};
use yambaru_core::WindowId;
use yambaru_core::control::{Role, Target, Transfer};

use super::direct::{Direct, present};
use super::{
    Action, Binding, Fixture, HEAD, Key, Profile, Rect, Request, Session, TestInput, Trigger,
    desktop, left_tile, ms, press,
};

mod handoff;
mod launch;
mod retired;

const REPLACE: u32 = 21;
const A: u32 = 30;

fn app_id(f: &mut Fixture, id: &str) {
    f.client.toplevel.as_ref().unwrap().set_app_id(id.into());
    f.surface.commit();
    f.dispatch();
}

fn focused(f: &mut Fixture) -> bool {
    assert_eq!(f.done(), []);
    f.queue.dispatch_pending(&mut f.client).unwrap();
    f.client.focused.as_ref() == Some(&f.surface)
}

fn setup() -> Fixture {
    let mut f = desktop();
    left_tile(&mut f);
    f.client
        .seat
        .as_ref()
        .unwrap()
        .get_keyboard(&f.queue.handle(), ());
    app_id(&mut f, "foot");
    present(&mut f.session);
    assert!(focused(&mut f));
    let mut profile = Profile::desktop();
    profile.bindings.as_mut().unwrap().push(Binding {
        key: Key::Code(REPLACE),
        action: Action::ReplaceTerminal {
            app_id: "foot".into(),
            command: ["program".to_owned(), "literal $HOME".to_owned()].into(),
        },
        modifiers: Default::default(),
        trigger: Trigger::Press,
        cooldown_ms: 0,
        label: None,
    });
    f.session.install_keyboard(profile.prepare().unwrap());
    f
}

fn request(s: &mut Session) -> WindowId {
    let terminal = s.state.focused_target().unwrap();
    press(s, REPLACE);
    press(s, REPLACE);
    let Some(Request::ReplaceTerminal { window, command }) = s.take_desktop_request() else {
        panic!("expected a replacement launch");
    };
    assert_eq!(window, terminal.placement.window);
    assert_eq!(&*command, ["program", "literal $HOME"]);
    assert_eq!(s.take_desktop_request(), None);
    window
}

fn start(s: &mut Session) -> (UnixStream, impl Drop + Send + use<>) {
    let window = request(s);
    let socket = s.open_terminal_child(window).unwrap().unwrap();
    assert!(s.open_terminal_child(window).unwrap().is_none());
    press(s, REPLACE);
    assert_eq!(s.take_desktop_request(), None);
    socket
}

fn configure(s: &mut Session, app_id: &str) -> Direct {
    let (socket, program) = start(s);
    let mut child = Direct::configure(s, socket, app_id);
    child.program = Some(Box::new(program));
    child
}

fn ordinary(s: &mut Session, app_id: &str) -> Direct {
    let (server, peer) = UnixStream::pair().unwrap();
    s.server.connect(None, server).unwrap();
    let client = Direct::configure(s, peer, app_id);
    client.map(s);
    present(s);
    client
}

fn slot(s: &Session, target: Target) -> Rect {
    s.workspace_surface(target.placement.window)
        .unwrap()
        .displayed(target.output)
        .unwrap()
        .fit()
        .slot()
}

fn typing(f: &mut Fixture, terminal: Target) {
    assert_eq!(f.session.state.focused_target(), Some(terminal));
    assert!(focused(f));
    f.client.keys.clear();
    press(&mut f.session, A);
    assert!(focused(f));
    assert_eq!(f.client.keys, [(A, Pressed), (A, Released)]);
}

#[test]
fn only_the_confirmed_terminal_with_the_committed_id_can_launch() {
    let mut f = setup();
    let terminal = f.session.state.focused_target().unwrap();
    app_id(&mut f, "Foot");
    present(&mut f.session);
    press(&mut f.session, REPLACE);
    assert_eq!(f.session.take_desktop_request(), None);
    app_id(&mut f, "foot");
    present(&mut f.session);
    f.session.input(TestInput::Motion(48., 32., 1));
    f.session.input(TestInput::Button(0x110, true, 2));
    assert!(f.session.state.grabbed());
    press(&mut f.session, REPLACE);
    assert_eq!(f.session.take_desktop_request(), None);
    f.session.input(TestInput::Button(0x110, false, 3));
    let queued = request(&mut f.session);
    app_id(&mut f, "editor");
    assert!(f.session.open_terminal_child(queued).unwrap().is_none());
    app_id(&mut f, "foot");
    let s = &mut f.session;
    let tail = *s
        .workspace_scene()
        .unwrap()
        .desktop()
        .list(terminal.output)
        .unwrap()
        .last()
        .unwrap();
    s.workspace_activate(tail).unwrap();
    present(s);
    s.workspace_activate(terminal.placement.workspace).unwrap();
    s.state.update_workspaces().unwrap();
    f.submit(1, 1);
    assert!(!focused(&mut f));
    press(&mut f.session, REPLACE);
    assert_eq!(f.session.take_desktop_request(), None);
    assert!(f.session.state.flipped(1, 1, ms(10)));
    typing(&mut f, terminal);
    let queued = request(&mut f.session);
    assert!(f.session.request_lock());
    assert!(f.session.open_terminal_child(queued).unwrap().is_none());
}

#[test]
fn failed_exec_disconnect_and_timeout_keep_the_terminal_available_for_retry() {
    let mut f = setup();
    let terminal = f.session.state.focused_target().unwrap();
    let original = slot(&f.session, terminal);
    drop(start(&mut f.session));
    f.session.dispatch().unwrap();
    typing(&mut f, terminal);
    drop(configure(&mut f.session, "editor"));
    f.session.dispatch().unwrap();
    typing(&mut f, terminal);
    let (mut slow, _program) = start(&mut f.session);
    let until = f.session.state.direct_launch_deadline().unwrap();
    f.session.state.retire_direct_launches(|| until);
    f.session.dispatch().unwrap();
    slow.set_nonblocking(true).unwrap();
    assert_eq!(slow.read(&mut [0]).unwrap(), 0);
    present(&mut f.session);
    typing(&mut f, terminal);
    assert_eq!(slot(&f.session, terminal), original);
    let mut retry = configure(&mut f.session, "editor");
    retry.map(&mut f.session);
    present(&mut f.session);
    assert!(retry.focused(&mut f.session));
    assert_eq!(f.session.displayed_role(terminal), None);
}

#[test]
fn the_terminal_slot_and_keyboard_change_hands_only_on_confirmed_frames() {
    let mut f = setup();
    let s = &mut f.session;
    let terminal = s.state.focused_target().unwrap();
    let _neighbor = ordinary(s, "neighbor");
    let right = s.state.focused_target().unwrap();
    assert_ne!(terminal, right);
    assert_eq!(s.workspace_focus(terminal).unwrap(), Transfer::Applied);
    present(s);
    let left_slot = slot(s, terminal);
    let right_slot = slot(s, right);
    let mut child = configure(s, "editor");
    typing(&mut f, terminal);
    f.submit(1, 1);
    child.map(&mut f.session);
    // A frame prepared before the map cannot authorize the new surface.
    assert!(f.session.state.flipped(1, 1, ms(10)));
    assert!(!child.focused(&mut f.session));
    f.session.state.update_workspaces().unwrap();
    f.submit(1, 2);
    assert!(f.session.state.discard_scanout(1, 2));
    f.submit(1, 3);
    f.session.input(TestInput::Motion(24., 32., 21));
    press(&mut f.session, A);
    assert!(!child.focused(&mut f.session));
    assert_eq!(child.client.focus_edges, 0);
    assert!(child.client.keys.is_empty());
    assert!(child.client.pointer_enter.is_none());
    assert!(f.session.state.flipped(1, 3, ms(30)));
    let s = &mut f.session;
    let replacement = s.state.focused_target().unwrap();
    assert_ne!(replacement.placement.window, terminal.placement.window);
    assert_eq!(
        s.state.workspace_target_at((24., 32.).into()),
        Some(replacement)
    );
    assert_eq!(s.state.workspace_target_at((72., 32.).into()), Some(right));
    assert_eq!(slot(s, replacement), left_slot);
    assert_eq!(slot(s, right), right_slot);
    assert_eq!(s.displayed_role(terminal), None);
    assert_eq!(s.state.direct_launch_deadline(), None);
    s.input(TestInput::Motion(25., 32., 31));
    press(s, A);
    assert!(child.focused(s));
    assert!(child.client.pointer_enter.is_some());
    assert_eq!(child.client.keys, [(A, Pressed), (A, Released)]);
    assert!(!focused(&mut f));
    let edges = f.client.focus_edges;
    f.client.keys.clear();
    child.close(&mut f.session);
    f.submit(1, 4);
    press(&mut f.session, A);
    assert!(!focused(&mut f));
    assert_eq!(f.client.focus_edges, edges);
    assert!(f.client.keys.is_empty());
    assert!(f.session.state.flipped(1, 4, ms(40)));
    typing(&mut f, terminal);
    assert_eq!(slot(&f.session, terminal), left_slot);
    assert_eq!(slot(&f.session, right), right_slot);
    assert_eq!(
        f.session.state.workspace_target_at((24., 32.).into()),
        Some(terminal)
    );
}

#[test]
fn changing_the_committed_app_id_during_startup_revokes_the_replacement() {
    let mut f = setup();
    let terminal = f.session.state.focused_target().unwrap();
    let mut child = configure(&mut f.session, "editor");
    app_id(&mut f, "other");
    child.map(&mut f.session);
    present(&mut f.session);
    assert!(!child.focused(&mut f.session));
    assert_eq!(f.session.displayed_role(terminal), Some(Role::Owner));
    typing(&mut f, terminal);
    app_id(&mut f, "foot");
    present(&mut f.session);
    request(&mut f.session);
}

#[test]
fn an_unrelated_peer_cannot_claim_the_launch_and_its_focus_cancels_a_late_map() {
    let mut f = setup();
    let s = &mut f.session;
    let terminal = s.state.focused_target().unwrap();
    let mut child = configure(s, "foot");
    let mut other = ordinary(s, "foot");
    assert!(other.focused(s));
    let winner = s.state.focused_target().unwrap();
    assert_ne!(winner, terminal);
    assert_eq!(s.displayed_role(terminal), Some(Role::Owner));
    child.map(s);
    present(s);
    assert!(other.focused(s));
    assert!(!child.focused(s));
    assert_eq!(child.client.focus_edges, 0);
    assert_eq!(s.state.focused_target(), Some(winner));
    assert_eq!(s.displayed_role(terminal), Some(Role::Owner));
    let scene = s.workspace_scene().unwrap();
    let late = scene
        .desktop()
        .windows()
        .find(|&id| id != terminal.placement.window && id != winner.placement.window)
        .unwrap();
    assert_eq!(
        s.displayed_role(scene.control().owner(late).unwrap()),
        Some(Role::Owner)
    );
    assert_eq!(s.workspace_focus(terminal).unwrap(), Transfer::Applied);
    present(s);
    typing(&mut f, terminal);
    request(&mut f.session);
}

#[test]
fn replug_preserves_the_child_and_restores_the_terminal_on_exit() {
    let mut f = setup();
    let s = &mut f.session;
    let terminal = s.state.focused_target().unwrap();
    let original = slot(s, terminal);
    let mut child = configure(s, "editor");
    child.map(s);
    present(s);
    assert!(child.focused(s));
    let replacement = s.state.focused_target().unwrap();
    f.submit(1, 1);
    let s = &mut f.session;
    s.outputs.clear();
    s.state.retire_scanout(HEAD);
    s.state.update_workspaces().unwrap();
    assert!(!child.focused(s));
    let output = s.state.virtual_output(HEAD, 0, 1.0, 96, 64).unwrap();
    s.state
        .connect_workspace(HEAD, &output.head, "Virtual-1")
        .unwrap();
    s.outputs.push(output);
    s.state.update_workspaces().unwrap();
    let fresh = s.workspace_output(HEAD).unwrap();
    assert_ne!(fresh, terminal.output);
    f.submit(2, 2);
    let s = &mut f.session;
    assert!(!s.state.flipped(1, 1, ms(10)));
    assert!(!child.focused(s));
    assert!(s.state.flipped(2, 2, ms(20)));
    s.state.enter_scanout();
    assert!(child.focused(s));
    assert_eq!(
        s.state.focused_target(),
        Some(Target {
            output: fresh,
            ..replacement
        })
    );
    child.close(s);
    present(s);
    let restored = Target {
        output: fresh,
        ..terminal
    };
    typing(&mut f, restored);
    assert_eq!(slot(&f.session, restored), original);
}

#[test]
fn closing_the_terminal_first_leaves_the_child_an_ordinary_owner() {
    let mut f = setup();
    let mut child = configure(&mut f.session, "foot");
    child.map(&mut f.session);
    present(&mut f.session);
    assert!(child.focused(&mut f.session));
    let replacement = f.session.state.focused_target().unwrap();
    press(&mut f.session, REPLACE);
    assert_eq!(f.session.take_desktop_request(), None);
    f.surface.attach(None, 0, 0);
    f.surface.commit();
    f.dispatch();
    let s = &mut f.session;
    present(s);
    assert_eq!(s.state.focused_target(), Some(replacement));
    assert!(child.focused(s));
    assert_eq!(request(s), replacement.placement.window);
}

#[test]
fn terminal_unmapping_before_the_first_child_flip_preserves_the_handoff() {
    let mut f = setup();
    let mut child = configure(&mut f.session, "viewer");
    child.map(&mut f.session);
    f.submit(1, 1);
    f.surface.attach(None, 0, 0);
    f.surface.commit();
    f.conn.flush().unwrap();
    let s = &mut f.session;
    s.server.dispatch(&mut s.state).unwrap();
    s.state.prepare_workspaces().unwrap();
    assert!(!child.focused(s));
    assert!(s.state.discard_scanout(1, 1));
    assert!(!child.focused(s));
    f.submit(1, 2);
    let s = &mut f.session;
    assert!(!child.focused(s));
    assert!(s.state.flipped(1, 2, ms(20)));
    assert!(child.focused(s));
    press(s, A);
    assert!(child.focused(s));
    assert_eq!(child.client.keys, [(A, Pressed), (A, Released)]);
}

#[test]
fn the_last_head_resumes_the_pending_handoff_not_the_topmost_map() {
    let mut f = setup();
    let s = &mut f.session;
    let mut viewer = configure(s, "viewer");
    let (server, peer) = UnixStream::pair().unwrap();
    s.server.connect(None, server).unwrap();
    let mut unrelated = Direct::configure(s, peer, "unrelated");
    viewer.map(s);
    unrelated.map(s);
    f.submit(1, 1);
    let s = &mut f.session;
    s.outputs.clear();
    s.state.retire_scanout(HEAD);
    s.state.update_workspaces().unwrap();
    assert!(!viewer.focused(s));
    assert!(!unrelated.focused(s));
    let output = s.state.virtual_output(HEAD, 0, 1., 96, 64).unwrap();
    s.state
        .connect_workspace(HEAD, &output.head, "Virtual-1")
        .unwrap();
    s.outputs.push(output);
    s.state.update_workspaces().unwrap();
    f.submit(2, 1);
    let s = &mut f.session;
    assert!(!s.state.flipped(1, 1, ms(12)));
    assert!(s.state.flipped(2, 1, ms(16)));
    assert!(!viewer.focused(s));
    s.state.enter_scanout();
    press(s, A);
    assert!(viewer.focused(s));
    assert_eq!(viewer.client.keys, [(A, Pressed), (A, Released)]);
    assert!(!unrelated.focused(s));
    assert_eq!(unrelated.client.focus_edges, 0);
    assert!(unrelated.client.keys.is_empty());
}
