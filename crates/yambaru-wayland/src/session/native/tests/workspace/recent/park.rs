//! A parked head remains connected but will never complete another flip.

use wayland_client::protocol::wl_keyboard::KeyState::{Pressed, Released};
use wayland_client::{Connection, EventQueue};
use yambaru_core::WindowId;

use super::super::Focus;
use super::super::Report::{Enter, Key};
use super::{Fixture, HEAD, Profile, Session, Target, attach, key, queue};

const ALT: u32 = 56;
const TAB: u32 = 15;
const A: u32 = 30;
const B: u32 = 48;
const ACCENT: [u8; 3] = [0x80, 0xb5, 0xff];

pub(super) fn two_heads() -> (Fixture, Connection, WindowId, WindowId) {
    let mut f = Fixture::with_session(|listener| {
        let mut session = Session::new(
            listener,
            Target::Virtual {
                width: 640,
                height: 480,
            },
            || {},
        )
        .unwrap();
        session.state.pointer_inside = false;
        session.state.keyboard_active = false;
        session.state.enable_desktop().unwrap();
        session
            .state
            .connect_workspace(HEAD, &session.outputs[0].head, "Virtual-1")
            .unwrap();
        session.install_keyboard(Profile::desktop().prepare().unwrap());
        session
    });
    let session = &mut f.session;
    session.present_workspaces().unwrap();
    session.state.enter_scanout();
    let first = session.state.focused_target().unwrap();
    let extra = session.state.virtual_output(1, 640, 1.5, 960, 720).unwrap();
    session
        .state
        .connect_workspace(1, &extra.head, "Virtual-2")
        .unwrap();
    session.outputs.push(extra);
    let right = session.workspace_output(1).unwrap();
    let file = tempfile::tempfile().unwrap();
    file.set_len(16384).unwrap();
    let (conn, ..) = attach(session, &file);
    let desktop = session.workspace_scene().unwrap().desktop();
    let second = desktop
        .windows()
        .find(|&id| id != first.placement.window)
        .unwrap();
    let home = desktop.active(right).unwrap();
    if desktop.home(second) != Some(home) {
        session.workspace_move_home(second, home).unwrap();
    }
    session.state.update_workspaces().unwrap();
    session.present_workspaces().unwrap();
    session.workspace_focus(first).unwrap();
    session.state.update_workspaces().unwrap();
    session.present_workspaces().unwrap();
    assert_eq!(session.state.focused_target(), Some(first));
    (f, conn, first.placement.window, second)
}

fn keyboard(f: &mut Fixture) -> EventQueue<Focus> {
    let mut keys = f.conn.new_event_queue();
    f.client
        .seat
        .as_ref()
        .unwrap()
        .get_keyboard(&keys.handle(), ());
    let mut focus = Focus::default();
    assert_eq!(f.done(), []);
    keys.dispatch_pending(&mut focus).unwrap();
    assert_eq!(focus.0, [Enter]);
    keys
}

fn present_left(session: &mut Session) {
    session.state.update_workspaces().unwrap();
    queue(session, HEAD);
    assert!(session.state.confirm_scene(HEAD, None));
}

fn alt_tab(session: &mut Session) {
    key(session, ALT, true);
    key(session, TAB, true);
    key(session, TAB, false);
    present_left(session);
}

fn assert_typing(f: &mut Fixture, mut keys: EventQueue<Focus>) {
    key(&mut f.session, A, true);
    key(&mut f.session, A, false);
    assert_eq!(f.done(), []);
    let mut focus = Focus::default();
    keys.dispatch_pending(&mut focus).unwrap();
    assert_eq!(
        focus.0,
        [
            Key(ALT, Pressed),
            Key(ALT, Released),
            Key(A, Pressed),
            Key(A, Released)
        ]
    );
}

#[test]
fn rejected_software_readback_keeps_the_scanned_hud_as_a_barrier() {
    let (mut f, _right, ..) = two_heads();
    let keys = keyboard(&mut f);
    let session = &mut f.session;
    key(session, ALT, true);
    key(session, TAB, true);
    key(session, TAB, false);
    session.state.update_workspaces().unwrap();
    let output = &mut session.outputs[HEAD];
    session
        .state
        .draw_head(HEAD, &mut session.renderer, &output.head, &mut output.image)
        .unwrap();
    assert!(session.state.submitted(HEAD, 1, 42, Ok(true)).unwrap());
    key(session, 1, true);
    key(session, 1, false);
    key(session, ALT, false);
    assert!(session.state.discard_scanout(1, 42));
    key(session, B, true);
    key(session, B, false);
    present_left(session);
    assert_typing(&mut f, keys);
}

#[test]
fn parked_destination_is_not_offered() {
    let (mut f, _right, ..) = two_heads();
    let keys = keyboard(&mut f);
    let session = &mut f.session;
    session.state.park_workspace(1);
    alt_tab(session);
    assert_ne!(session.workspace_pixel(HEAD, 90, 265), Some(ACCENT));
    key(session, ALT, false);
    assert_typing(&mut f, keys);
}

#[test]
fn parking_the_presented_origin_moves_typing_to_a_surviving_display() {
    let (mut f, _right, _, second) = two_heads();
    let session = &mut f.session;
    alt_tab(session);
    assert_eq!(session.workspace_pixel(HEAD, 90, 265), Some(ACCENT));
    session.state.park_workspace(HEAD);
    key(session, ALT, false);
    session.state.update_workspaces().unwrap();
    queue(session, 1);
    assert!(session.state.confirm_scene(1, None));
    assert_eq!(
        session.state.focused_target().unwrap().placement.window,
        second
    );
    key(session, A, true);
    assert!(!session.state.keyboard.pressed_keys().is_empty());
    key(session, A, false);
}

#[test]
fn parking_an_accepted_destination_restores_typing_without_its_flip() {
    let (mut f, _right, ..) = two_heads();
    let keys = keyboard(&mut f);
    let session = &mut f.session;
    alt_tab(session);
    assert_eq!(session.workspace_pixel(HEAD, 90, 265), Some(ACCENT));
    key(session, ALT, false);
    session.state.update_workspaces().unwrap();
    queue(session, 1);
    // Submission isn't presentation. The selection still covers the origin.
    key(session, B, true);
    key(session, B, false);
    session.state.park_workspace(1);
    present_left(session);
    assert_ne!(session.workspace_pixel(HEAD, 90, 265), Some(ACCENT));
    assert_typing(&mut f, keys);
}
