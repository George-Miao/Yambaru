use super::*;

const ASSIST: &str = "code=49, modifiers=['super'], action='assist-window'";
const APP: &str = "app_id='org.example.Private-App_1'";
const COMMAND: &str = "command=['/private/helper', '', 'a; $HOME']";

#[test]
fn assistance_is_a_desktop_binding_independent_of_portals() {
    let binding = format!("{{{ASSIST}, {APP}, {COMMAND}}}");
    for list in ["bindings", "extra_bindings"] {
        let text = format!("version=1\nkeyboard.{list}=[{binding}]");
        let file: File = toml::from_str(&text).unwrap();
        let bindings = file.keyboard.resolve(true).unwrap().bindings.unwrap();
        let Action::AssistWindow { app_id, command } = &bindings.last().unwrap().action else {
            panic!("expected a window assistance binding");
        };
        assert_eq!(&**app_id, "org.example.Private-App_1");
        assert_eq!(&**command, ["/private/helper", "", "a; $HOME"]);
        for policy in [Policy::DesktopLogin, Policy::DesktopReload] {
            let profile = parse(text.as_bytes(), policy).unwrap();
            assert!(!profile.global_shortcuts && !profile.screencast);
            assert!(!profile.keyboard.unwrap().has_global_shortcuts());
        }
        assert!(parse(text.as_bytes(), Policy::Native).is_err());
    }
}

#[test]
fn invalid_assistance_bindings_do_not_disclose_arguments_or_selectors() {
    let valid = format!("{ASSIST}, {APP}, {COMMAND}");
    for binding in [
        format!("{ASSIST}, {COMMAND}"),
        format!("{ASSIST}, {APP}"),
        format!("{valid}, name='private'"),
        format!("{valid}, workspace=1"),
        format!("{ASSIST}, {APP}, command=[]"),
        format!("{ASSIST}, {APP}, command='private'"),
        format!("{ASSIST}, app_id=['private'], {COMMAND}"),
        valid.replace("Private-App", "Private/App"),
        valid.replace("/private/helper", "private/helper"),
        valid.replace("super", "ctrl"),
        format!("{valid}, trigger='release'"),
        format!("{valid}, trigger='repeat'"),
        format!("{valid}, cooldown_ms=1"),
    ] {
        let text = format!("version=1\nkeyboard.bindings=[{{{binding}}}]");
        let error = parse(text.as_bytes(), Policy::DesktopReload).err().unwrap();
        let message = error.to_string().to_ascii_lowercase();
        assert!(!message.contains("private") && !message.contains("$home"));
    }
}

#[test]
fn assistance_cannot_be_invoked_from_modes_or_corners() {
    let binding = format!("{{{ASSIST}, {APP}, {COMMAND}}}");
    let enter = "{code=32, action='enter-mode', name='Arrange'}";
    for settings in [
        format!("keyboard.bindings=[{enter}]\nkeyboard.modes.Arrange=[{binding}]"),
        "desktop.overview_corners.Panel=['assist-window']".into(),
    ] {
        let text = format!("version=1\n{settings}");
        assert!(parse(text.as_bytes(), Policy::DesktopLogin).is_err());
    }
}
