use super::{
    Action, Binding, Event, HEAD, Key, Portal, Profile, Session, TestInput, Trigger, desktop_at,
    press,
};
use crate::WorkspaceMode;
use crate::keyboard::Modifiers;

const SUPER: u32 = 125;
const SHIFT: u32 = 42;
const D: u32 = 32;
const G: u32 = 34;

fn install(s: &mut Session) {
    let mut profile = Profile::desktop();
    let binding = |code, modifiers, action| Binding {
        key: Key::Code(code),
        modifiers,
        action,
        trigger: Trigger::Press,
        cooldown_ms: 0,
        label: None,
    };
    profile.bindings.as_mut().unwrap().push(binding(
        D,
        Modifiers {
            logo: true,
            ..Default::default()
        },
        Action::EnterMode("Desk".into()),
    ));
    profile.modes.insert(
        "Desk".into(),
        vec![
            binding(G, Modifiers::default(), Action::TogglePresentation),
            binding(31, Modifiers::default(), Action::SwitchSharing),
            binding(
                G,
                Modifiers {
                    shift: true,
                    ..Default::default()
                },
                Action::ShortcutHelp,
            ),
        ],
    );
    s.install_keyboard(profile.prepare().unwrap());
}

fn open(s: &mut Session) {
    s.input(TestInput::Key(SUPER, true, 1));
    press(s, D);
    s.input(TestInput::Key(SUPER, false, 4));
    s.present_workspaces().unwrap();
    assert_eq!(
        s.workspace_status(HEAD).unwrap().mode,
        WorkspaceMode::KeyMode
    );
}

#[test]
fn the_clear_flip_cannot_outrun_revocation_in_the_last_seat_batch() {
    let revocations: [fn(&mut Session); 5] = [
        |s: &mut Session| s.state.native_event(Event::DeviceLost { device: 1 }),
        |s| {
            s.state
                .native_event(Event::KeyRevoked { device: 1, code: G })
        },
        |s| s.input(TestInput::RemoveOutput(HEAD)),
        |s| s.install_keyboard(Profile::desktop().prepare().unwrap()),
        |s| press(s, 1),
    ];
    for revoke in revocations {
        let mut f = desktop_at(640, 480);
        let s = &mut f.session;
        install(s);
        open(s);
        press(s, G);
        s.present_workspaces().unwrap();
        assert_eq!(s.workspace_status(HEAD).unwrap().mode, WorkspaceMode::Idle);
        assert!(s.state.command_ready());
        revoke(s);
        s.dispatch_desktop();
        assert!(!s.presenting());
    }
}

#[test]
fn a_consumed_shift_can_choose_help_without_synthesizing_client_modifiers() {
    let mut f = desktop_at(640, 480);
    let s = &mut f.session;
    install(s);
    open(s);
    s.input(TestInput::Key(SHIFT, true, 6));
    press(s, G);
    s.present_workspaces().unwrap();
    s.dispatch_desktop();
    s.present_workspaces().unwrap();
    assert_eq!(s.workspace_status(HEAD).unwrap().mode, WorkspaceMode::Help);
    assert!(!s.presenting());
    assert!(!s.state.keyboard.modifier_state().shift);
    press(s, 1);
    s.present_workspaces().unwrap();
    s.input(TestInput::Key(SHIFT, false, 9));
    assert!(s.state.keyboard.pressed_keys().is_empty());
    open(s);
    press(s, G);
    s.present_workspaces().unwrap();
    s.dispatch_desktop();
    assert!(s.presenting());
}

#[test]
fn a_delayed_switch_only_affects_the_share_that_was_live_at_keydown() {
    for initially_sharing in [false, true] {
        let mut f = desktop_at(640, 480);
        let s = &mut f.session;
        install(s);
        let mut portal = Portal::new(s);
        if initially_sharing {
            portal.start(s, HEAD, false);
        }
        open(s);
        press(s, 31);
        if initially_sharing {
            portal.close(s);
        }
        portal.start(s, HEAD, false);
        s.present_workspaces().unwrap();
        assert!(s.state.command_ready());
        s.dispatch_desktop();
        assert_eq!(s.take_sharing_switch(), None);

        open(s);
        press(s, 31);
        assert_eq!(s.take_sharing_switch(), None);
        s.present_workspaces().unwrap();
        s.dispatch_desktop();
        assert!(s.take_sharing_switch().is_some());
    }
}

#[test]
fn emergency_chords_survive_a_mode_and_its_pending_choice() {
    let mut f = desktop_at(640, 480);
    let s = &mut f.session;
    install(s);
    let mut portal = Portal::new(s);
    portal.start(s, HEAD, false);
    open(s);
    assert!(s.state.cast_frame(HEAD).is_some());
    s.input(TestInput::Key(SUPER, true, 5));
    s.input(TestInput::Key(SHIFT, true, 6));
    press(s, 31);
    assert!(s.state.cast_frame(HEAD).is_none());
    s.input(TestInput::Key(SHIFT, false, 7));
    s.input(TestInput::Key(SUPER, false, 8));
    press(s, G);
    s.present_workspaces().unwrap();
    assert!(s.state.command_ready());
    s.input(TestInput::Key(SUPER, true, 9));
    press(s, 38);
    assert!(s.state.locked());
    assert!(!s.state.command_ready());
    assert!(!s.presenting());
}
