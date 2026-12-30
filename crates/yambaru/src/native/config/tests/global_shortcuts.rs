use std::fs;

use super::*;

const ENABLED: &str = "version=1\ndesktop.global_shortcuts=true";
const STOP: &str = "code=31, action='stop-global-shortcuts'";
const TALK: &str =
    "code=32, modifiers=['super'], action='global-shortcut', app_id='org.example.App', name='talk'";

#[test]
fn opt_in_requires_a_separate_stop_even_without_grants() {
    let defaults = parse(b"version=1", Policy::DesktopLogin).unwrap();
    assert!(!defaults.global_shortcuts);
    assert!(!defaults.keyboard.unwrap().has_global_shortcuts());
    for binding in [STOP, TALK] {
        for setting in [
            "",
            "desktop.global_shortcuts=false",
            "desktop.screencast=true",
        ] {
            let text = format!("version=1\n{setting}\nkeyboard.bindings=[{{{binding}}}]");
            assert!(parse(text.as_bytes(), Policy::DesktopLogin).is_err());
        }
        let text = format!("version=1\nkeyboard.bindings=[{{{binding}}}]");
        assert!(parse(text.as_bytes(), Policy::Native).is_err());
    }
    for bindings in [
        "",
        "keyboard.bindings=[{code=31,action='stop-sharing'}]",
        "keyboard.bindings=[{symbol='s',action='stop-global-shortcuts'}]",
    ] {
        let text = format!("{ENABLED}\nkeyboard.layouts=['us','ru']\n{bindings}");
        let error = parse(text.as_bytes(), Policy::DesktopLogin).err().unwrap();
        assert!(error.to_string().contains("stop-global-shortcuts"));
    }
    let text = format!("{ENABLED}\nkeyboard.layouts=['us','ru']\nkeyboard.bindings=[{{{STOP}}}]");
    let profile = parse(text.as_bytes(), Policy::DesktopLogin).unwrap();
    assert!(profile.global_shortcuts && !profile.screencast);
    assert!(profile.keyboard.unwrap().can_stop_global_shortcuts());
}

#[test]
fn merged_profile_can_revoke_every_grant_without_removing_the_stop() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::write(
        dir.path().join("keys.toml"),
        format!("{ENABLED}\nkeyboard.bindings=[{{{STOP}}}]\nkeyboard.extra_bindings=[{{{TALK}}}]"),
    )
    .unwrap();
    let base = "version=1\ninclude=['keys.toml']";
    fs::write(&path, format!("{base}\nkeyboard.extra_bindings=[]")).unwrap();
    assert!(
        check(&path)
            .unwrap()
            .keyboard
            .unwrap()
            .can_stop_global_shortcuts()
    );
    for change in ["desktop.global_shortcuts=false", "keyboard.bindings=[]"] {
        fs::write(&path, format!("{base}\n{change}")).unwrap();
        assert!(check(&path).is_err());
    }
}

#[test]
fn grants_require_distinct_targets_and_chords_across_both_lists() {
    let base = format!("{ENABLED}\nkeyboard.bindings=[{{{STOP}}},{{{TALK}}}]");
    let second = TALK.replace("32", "33");
    for grant in [
        second.replace("App", "Other"),
        second.replace("talk", "mute"),
    ] {
        let text = format!("{base}\nkeyboard.extra_bindings=[{{{grant}}}]");
        assert!(parse(text.as_bytes(), Policy::DesktopLogin).is_ok());
    }
    for grant in [second, TALK.replace("talk", "mute")] {
        let text = format!("{base}\nkeyboard.extra_bindings=[{{{grant}}}]");
        assert!(parse(text.as_bytes(), Policy::DesktopLogin).is_err());
    }
}

#[test]
fn invalid_targets_and_edges_are_rejected_without_quoting_values() {
    let base = format!("{ENABLED}\nkeyboard.bindings=[{{{STOP}}}]");
    let error = parse(
        b"version=1\ndesktop.global_shortcuts='private/value'",
        Policy::DesktopLogin,
    )
    .err()
    .unwrap();
    assert!(!error.to_string().contains("private/value"));
    for binding in [
        TALK.replace(", app_id='org.example.App'", ""),
        TALK.replace(", name='talk'", ""),
        TALK.replace("org.example.App", "private/value"),
        TALK.replace("talk", "private/value"),
        TALK.replace("'talk'", "['private/value']"),
        TALK.replace("super", "ctrl"),
        format!("{TALK}, command=['private/value']"),
        "code=32, action='lock', app_id='org.example.App'".into(),
    ] {
        let text = format!("{base}\nkeyboard.extra_bindings=[{{{binding}}}]");
        let error = parse(text.as_bytes(), Policy::DesktopLogin).err().unwrap();
        assert!(!error.to_string().contains("private/value"));
        assert!(!error.to_string().contains("org.example.App"));
    }
    let enter = "code=34,action='enter-mode',name='Arrange'";
    for binding in [STOP, TALK] {
        let text = format!(
            "{base}\nkeyboard.extra_bindings=[{{{enter}}}]\nkeyboard.modes.Arrange=[{{{binding}}}]"
        );
        assert!(parse(text.as_bytes(), Policy::DesktopLogin).is_err());
        for option in ["trigger='release'", "trigger='repeat'", "cooldown_ms=1"] {
            let other = if binding == STOP { TALK } else { STOP };
            let text = format!("{ENABLED}\nkeyboard.bindings=[{{{other}}},{{{binding},{option}}}]");
            assert!(parse(text.as_bytes(), Policy::DesktopLogin).is_err());
        }
    }
}
