use super::{
    Action, Binding, HEAD, Key, Profile, Session, TestInput, Trigger, desktop_at, press, shortcut,
    two_tiles,
};
use crate::{Announcement, Feedback};

fn message(session: &Session) -> Announcement {
    match session.feedback() {
        Feedback::Say(value) => value,
        other => panic!("no presented announcement: {other:?}"),
    }
}

#[test]
fn the_picker_speaks_once_without_exposing_the_selection_or_cursor() {
    let mut f = two_tiles();
    let s = &mut f.session;
    let owner = message(s);
    s.input(TestInput::Motion(23., 40., 1));
    shortcut(s, Action::Screenshot);
    assert_eq!(s.feedback(), Feedback::Pending);
    s.present_workspaces().unwrap();
    let picker = message(s);
    assert_eq!(
        picker.to_string(),
        "Screenshot picker. Select a window or drag a region. Escape cancels."
    );
    s.input(TestInput::Motion(72., 40., 2));
    s.present_workspaces().unwrap();
    assert_eq!(message(s), picker);
    press(s, 46);
    s.present_workspaces().unwrap();
    assert_eq!(message(s), picker);
    press(s, 1);
    assert_eq!(s.feedback(), Feedback::Pending);
    s.present_workspaces().unwrap();
    assert_eq!(message(s), owner);
}

#[test]
fn each_confirmed_mode_page_has_an_identity_but_no_profile_text() {
    let mut f = desktop_at(640, 480);
    let s = &mut f.session;
    let mut profile = Profile::desktop();
    let command = |code, action| Binding {
        key: Key::Code(code),
        action,
        modifiers: Default::default(),
        trigger: Trigger::Press,
        cooldown_ms: 0,
        label: Some("private selection".into()),
    };
    let name = "PrivateSubmap";
    profile.bindings = Some(vec![command(32, Action::EnterMode(name.into()))]);
    let mut commands = (2..10)
        .map(|code| command(code, Action::ToggleGrid))
        .collect::<Vec<_>>();
    commands.push(command(50, Action::EnterMode(name.into())));
    profile.modes.insert(name.into(), commands);
    s.install_keyboard(profile.prepare().unwrap());
    press(s, 32);
    assert_eq!(s.feedback(), Feedback::Pending);
    s.present_workspaces().unwrap();
    let first = message(s);
    assert_eq!(
        first.to_string(),
        "Keyboard mode. Page 1 of 2. Press a shortcut or Escape."
    );
    press(s, 109);
    assert_eq!(s.feedback(), Feedback::Pending);
    s.present_workspaces().unwrap();
    assert_eq!(
        message(s).to_string(),
        "Keyboard mode. Page 2 of 2. Press a shortcut or Escape."
    );
    press(s, 50);
    s.present_workspaces().unwrap();
    let repeated = message(s);
    assert_ne!(repeated, first);
    assert_eq!(repeated.to_string(), first.to_string());
    assert!(s.request_lock());
    assert_eq!(s.feedback(), Feedback::Hidden);
}

#[test]
fn unplug_and_parking_revoke_the_last_announced_desktop() {
    for park in [false, true] {
        let mut f = desktop_at(640, 480);
        let s = &mut f.session;
        let focus = message(s);
        s.present_workspaces().unwrap();
        assert_eq!(message(s), focus);
        if park {
            s.state.park_workspace(HEAD);
        } else {
            s.input(TestInput::RemoveOutput(HEAD));
        }
        assert_eq!(s.feedback(), Feedback::Hidden);
    }
}
