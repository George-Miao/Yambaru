use super::{Event, HEAD, Portal, Profile, Session, TestInput, desktop, desktop_at, press};
use crate::WorkspaceMode;

const SUPER: u32 = 125;
const SHIFT: u32 = 42;
const F1: u32 = 59;
const A: u32 = 30;

fn open(s: &mut Session) {
    s.install_keyboard(Profile::desktop().prepare().unwrap());
    s.input(TestInput::Key(SUPER, true, 1));
    press(s, F1);
    s.input(TestInput::Key(SUPER, false, 4));
    s.present_workspaces().unwrap();
}

fn typing(s: &mut Session, forwarded: bool) {
    s.input(TestInput::Key(A, true, 5));
    assert_eq!(!s.state.keyboard.pressed_keys().is_empty(), forwarded);
    s.input(TestInput::Key(A, false, 6));
}

#[test]
fn stop_sharing_and_lock_remain_reachable_with_hidden_modifiers() {
    let mut f = desktop_at(640, 480);
    let s = &mut f.session;
    let mut portal = Portal::new(s);
    portal.start(s, HEAD, false);
    open(s);
    assert_eq!(s.workspace_status(HEAD).unwrap().mode, WorkspaceMode::Help);
    assert!(s.state.cast_frame(HEAD).is_some());
    typing(s, false);
    s.input(TestInput::Key(SUPER, true, 7));
    s.input(TestInput::Key(SHIFT, true, 8));
    press(s, 31);
    assert!(s.state.cast_frame(HEAD).is_none());
    s.input(TestInput::Key(SHIFT, false, 9));
    s.present_workspaces().unwrap();
    assert_eq!(s.workspace_status(HEAD).unwrap().mode, WorkspaceMode::Help);
    press(s, 38);
    assert!(s.state.locked());
    assert!(s.state.workspace_target_at((40., 20.).into()).is_none());
}

#[test]
fn loss_of_the_keyboard_keeps_search_private_until_the_dialog_is_replaced() {
    let mut f = desktop_at(320, 180);
    let s = &mut f.session;
    open(s);
    assert_eq!(s.workspace_status(HEAD).unwrap().mode, WorkspaceMode::Help);
    let owner = s.state.keyboard.current_focus().unwrap();
    s.state.native_event(Event::DeviceLost { device: 1 });
    typing(s, false);
    s.present_workspaces().unwrap();
    assert_eq!(s.workspace_status(HEAD).unwrap().mode, WorkspaceMode::Idle);
    assert_eq!(s.state.keyboard.current_focus(), Some(owner));
    typing(s, true);
}

#[test]
fn withheld_help_keeps_search_private_until_a_new_frame_can_return_focus() {
    let mut f = desktop_at(320, 180);
    let s = &mut f.session;
    open(s);
    assert_eq!(s.workspace_status(HEAD).unwrap().mode, WorkspaceMode::Help);
    let owner = s.state.keyboard.current_focus().unwrap();
    s.state.withdraw_scanout(HEAD);
    assert!(s.workspace_status(HEAD).is_none());
    assert!(s.state.navigation_blocked());
    typing(s, false);
    s.state.update_workspaces().unwrap();
    s.present_workspaces().unwrap();
    assert!(!s.state.navigation_blocked());
    assert_eq!(s.state.keyboard.current_focus(), Some(owner));
    typing(s, true);
}

#[test]
fn an_unreadable_help_panel_cannot_trap_the_keyboard() {
    let mut f = desktop();
    open(&mut f.session);
    let s = &mut f.session;
    assert_eq!(s.workspace_status(HEAD).unwrap().mode, WorkspaceMode::Idle);
    s.present_workspaces().unwrap();
    typing(s, true);
}
