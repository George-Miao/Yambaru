use std::fs;

use super::*;

#[test]
fn explicit_modes_and_entry_actions_require_desktop() {
    for settings in [
        "modes={}",
        "[keyboard.modes]",
        "bindings=[{code=32, action='enter-mode', name='Arrange'}]",
    ] {
        let text = format!("version=1\n[keyboard]\n{settings}");
        let error = parse(text.as_bytes(), Policy::Native).err().unwrap();
        assert!(error.to_string().contains("requires --desktop"), "{error}");
    }
    let empty: File = toml::from_str("version=1\nkeyboard.modes={}").unwrap();
    assert_eq!(
        empty.keyboard.resolve(true).unwrap(),
        keyboard::Profile::desktop()
    );
}

#[test]
fn entry_aliases_and_nested_modes_keep_binding_order_and_literal_arguments() {
    let text = r#"
        version = 1
        [keyboard]
        layouts = ["us"]
        bindings = [{code=32, modifiers=["super"], action="enter-mode", name="Arrange_1-X"}]
        extra_bindings = [{symbol="d", modifiers=["ctrl"], action="enter-mode", name="Arrange_1-X"}]

        [[keyboard.modes.Arrange_1-X]]
        code = 34
        action = "toggle-grid"
        label = "Grid layout"

        [[keyboard.modes.Arrange_1-X]]
        symbol = "d"
        action = "toggle-deck"

        [[keyboard.modes.Arrange_1-X]]
        symbol = "m"
        action = "enter-mode"
        name = "More"

        [[keyboard.modes.Arrange_1-X]]
        symbol = "s"
        action = "toggle-scratch-workspace"

        [[keyboard.modes.More]]
        symbol = "g"
        action = "spawn"
        command = ["/path with spaces/tool", "", "$HOME", "a; b"]
    "#;
    let file: File = toml::from_str(text).unwrap();
    let profile = file.keyboard.resolve(true).unwrap();
    let aliases = profile.bindings.as_ref().unwrap();
    assert_eq!(aliases[0].action, Action::EnterMode("Arrange_1-X".into()));
    assert_eq!(aliases[0].action, aliases[1].action);
    let rows = &profile.modes["Arrange_1-X"];
    assert_eq!(rows[0].key, Key::Code(34));
    assert_eq!(rows[0].action, Action::ToggleGrid);
    assert_eq!(rows[0].label.as_deref(), Some("Grid layout"));
    assert_eq!(rows[1].action, Action::ToggleDeck);
    assert_eq!(rows[2].action, Action::EnterMode("More".into()));
    assert_eq!(rows[3].action, Action::ToggleScratchWorkspace);
    let Action::Spawn(argv) = &profile.modes["More"][0].action else {
        panic!("expected a literal spawn binding");
    };
    assert_eq!(&**argv, ["/path with spaces/tool", "", "$HOME", "a; b"]);
    profile.prepare().unwrap();
}

const ROOT: &str = r#"
    version = 1
    [keyboard]
    layouts = ["us"]
    bindings = [{code=32, action="enter-mode", name="SecretMode"}]
"#;

fn reject(text: &str) -> String {
    let Err(error) = parse(text.as_bytes(), Policy::DesktopLogin) else {
        panic!("accepted invalid profile: {text}");
    };
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    let message = error.to_string();
    assert!(!message.contains("Secret"), "{message}");
    message
}

#[test]
fn entry_fields_and_mode_rows_reject_malformed_values_without_echoing_them() {
    let base = "version=1\n[keyboard]\nmodes.SecretMode=[{code=34, action='toggle-grid'}]";
    for fields in [
        "",
        ", name=123",
        ", name='SecretMode', command=[]",
        ", name='SecretMode', command='SecretProgram'",
        ", name='SecretMode', trigger='release'",
        ", name='SecretMode', cooldown_ms=1",
    ] {
        reject(&format!(
            "{base}\nbindings=[{{code=32, action='enter-mode'{fields}}}]"
        ));
    }
    for fields in [
        "action='SecretAction'",
        "action='spawn', command='SecretProgram'",
        "action='spawn', command=['SecretProgram'], label=' SecretLabel'",
        "action='toggle-grid', SecretField=true",
        "action='toggle-grid', name='SecretMode'",
        "action='toggle-grid', symbol='g'",
        "action='toggle-grid', modifiers=['ctrl','ctrl']",
        "action='overview', trigger='repeat'",
        "action='overview', cooldown_ms=1",
        "action='enter-mode', name='SecretMode', command=['SecretProgram']",
    ] {
        reject(&format!("{ROOT}\nmodes.SecretMode=[{{code=34, {fields}}}]"));
    }
}

#[test]
fn mode_names_targets_and_aliases_are_checked_after_resolution() {
    for modes in [
        "modes=[]",
        "modes.SecretMode={code=34, action='toggle-grid'}",
        "modes.SecretMode=[]",
        "modes.secretMode=[{code=34, action='toggle-grid'}]",
        "modes.SecretMode=[{code=34, action='enter-mode', name='SecretMissing'}]",
        "modes.SecretMode=[{code=34, action='toggle-grid'}]\nmodes.SecretOrphan=[{code=34, \
         action='enter-mode', name='SecretOrphan'}]",
        "modes.SecretMode=[{code=34, action='toggle-grid'}, {symbol='g', action='overview'}]",
    ] {
        reject(&format!("{ROOT}\n{modes}"));
    }
}

#[test]
fn duplicate_and_conflicting_layer_keys_do_not_disclose_mode_names() {
    let duplicate = "version=1\n[keyboard.modes]\nSecretMode=[]\nSecretMode=[]";
    assert!(reject(duplicate).contains("invalid TOML"));

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::write(
        dir.path().join("base.toml"),
        "version=1\nkeyboard.modes.SecretMode=[]",
    )
    .unwrap();
    fs::write(
        &path,
        "version=1\ninclude=['base.toml']\n[keyboard.modes.SecretMode]",
    )
    .unwrap();
    let message = prepare(&path, Policy::DesktopReload)
        .err()
        .unwrap()
        .to_string();
    assert!(message.contains("conflicting table and value"), "{message}");
    assert!(!message.contains("SecretMode"));
}

#[test]
fn mode_arrays_replace_per_name_and_reload_with_the_whole_profile() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    // The old target must disappear, but the sibling mode must survive.
    fs::write(
        dir.path().join("base.toml"),
        format!(
            "{ROOT}\nmodes.SecretMode=[{{code=34, action='enter-mode', \
             name='Missing'}}]\nmodes.More=[{{code=33, action='toggle-floating'}}]"
        ),
    )
    .unwrap();
    fs::write(
        &path,
        "version=1\ninclude=['base.toml']\ntouchpad.tap=false\nkeyboard.modes.\
         SecretMode=[{code=34, action='enter-mode', name='More'}]",
    )
    .unwrap();
    let mask = SigSet::thread_get_mask().unwrap();
    let source = Source::new(path.clone(), true).unwrap();
    Driver::Polling.runtime().unwrap().block_on(async {
        let mut active = source.load().await.unwrap();
        let signal = PollFd::new(source.signal).unwrap();
        let update = "version=1\ntouchpad.tap=true";
        fs::write(
            &path,
            format!(
                "{update}\ninclude=['base.toml']\nkeyboard.extra_bindings=[{{code=31, \
                 action='stop-sharing'}}]"
            ),
        )
        .unwrap();
        let message = check(&path).err().unwrap().to_string();
        assert!(message.contains("check keyboard settings"), "{message}");
        assert!(!message.contains("SecretMode") && !message.contains("Missing"));
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert!(!active.pads.default.tap);
        assert!(!active.keyboard.as_ref().unwrap().can_stop_sharing());

        fs::write(&path, update).unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert!(active.pads.default.tap);
        assert!(active.keyboard.unwrap().can_stop_sharing());
    });
    mask.thread_set_mask().unwrap();
}
