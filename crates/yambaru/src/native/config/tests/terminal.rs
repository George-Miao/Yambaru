use super::*;

const REPLACE: &str = "code=21, action='replace-terminal'";
const APP: &str = "app_id='org.example.Private-Term_1'";
const COMMAND: &str = "command=['private-editor', '', 'a; $HOME']";
const ENTER: &str = "{code=32, action='enter-mode', name='Tools'}";

#[test]
fn replacement_accepts_literal_argv_and_exact_source_without_super() {
    let binding = format!("{{{REPLACE}, {APP}, {COMMAND}}}");
    for list in ["bindings", "extra_bindings"] {
        let text = format!("version=1\nkeyboard.{list}=[{binding}]");
        let file: File = toml::from_str(&text).unwrap();
        let bindings = file.keyboard.resolve(true).unwrap().bindings.unwrap();
        let Action::ReplaceTerminal { app_id, command } = &bindings.last().unwrap().action else {
            panic!("expected terminal replacement");
        };
        assert_eq!(&**app_id, "org.example.Private-Term_1");
        assert_eq!(&**command, ["private-editor", "", "a; $HOME"]);
        for policy in [Policy::DesktopLogin, Policy::DesktopReload] {
            parse(text.as_bytes(), policy).unwrap();
        }
        assert!(parse(text.as_bytes(), Policy::Native).is_err());
    }
}

#[test]
fn modes_allow_replacement_but_not_cooldowns_or_unreachable_entries() {
    let binding = format!("{REPLACE}, {APP}, {COMMAND}");
    let mode = |enter: &str, entry: &str| {
        let text =
            format!("version=1\nkeyboard.bindings=[{enter}]\nkeyboard.modes.Tools=[{{{entry}}}]");
        parse(text.as_bytes(), Policy::DesktopReload)
    };
    mode(ENTER, &binding).unwrap();
    assert!(mode("", &binding).is_err());
    assert!(mode(ENTER, &format!("{binding}, cooldown_ms=1")).is_err());
    assert!(mode(ENTER, &binding.replace("code=21", "code=1")).is_err());
}

#[test]
fn invalid_replacement_payloads_are_rejected_without_echoing_private_values() {
    let valid = format!("{REPLACE}, {APP}, {COMMAND}");
    for binding in [
        format!("{REPLACE}, {COMMAND}"),
        format!("{REPLACE}, {APP}"),
        format!("{valid}, name='private'"),
        format!("{valid}, workspace=1"),
        format!("{valid}, trigger='release'"),
        format!("{valid}, trigger='repeat'"),
        format!("{REPLACE}, app_id='', {COMMAND}"),
        format!("{REPLACE}, app_id='{}', {COMMAND}", "a".repeat(256)),
        valid.replace("Private-Term", "Private.*"),
        format!("{REPLACE}, {APP}, command=[]"),
        format!("{REPLACE}, {APP}, command=[' ']"),
        format!("{REPLACE}, {APP}, command='private'"),
        format!(r#"{REPLACE}, {APP}, command=['private', "a\u0000b"]"#),
    ] {
        let text = format!("version=1\nkeyboard.bindings=[{{{binding}}}]");
        let error = parse(text.as_bytes(), Policy::DesktopReload).err().unwrap();
        let message = error.to_string().to_ascii_lowercase();
        assert!(!message.contains("private") && !message.contains("$home"));
    }
}
