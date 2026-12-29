use std::fs;

use super::*;

#[test]
fn only_explicit_desktop_shell_commands_use_the_private_launch_list() {
    let text = b"version=1\ndesktop.autostart=[['waybar'],['mako']]";
    let profile = parse(text, Policy::DesktopLogin).unwrap();
    assert!(profile.shell.is_empty());
    assert_eq!(&*profile.autostart[0], ["waybar"]);

    let text = br#"
        version = 1
        [desktop]
        shell = [["waybar", "-c", "a file", "", "$HOME; *"], ["mako"]]
        autostart = [["foot"]]
    "#;
    let error = parse(text, Policy::Native).err().unwrap();
    assert!(
        error.to_string().contains("[desktop] requires --desktop"),
        "{error}"
    );
    let profile = parse(text, Policy::DesktopLogin).unwrap();
    let [bar, notifications] = profile.shell.as_slice() else {
        panic!("expected only the two configured shell clients");
    };
    assert_eq!(&**bar, ["waybar", "-c", "a file", "", "$HOME; *"]);
    assert_eq!(&**notifications, ["mako"]);
    assert_eq!(profile.autostart.len(), 1);
    assert_eq!(&*profile.autostart[0], ["foot"]);
}

#[test]
fn clipboard_manager_requires_a_dedicated_absolute_command() {
    let prefix = "version=1\n[desktop]\nshell=[['waybar']]\nclipboard_manager=";
    let valid = format!("{prefix}['/opt/bin/manager', 'a label', '$HOME', '']");
    for policy in [Policy::DesktopLogin, Policy::DesktopReload] {
        let profile = parse(valid.as_bytes(), policy).unwrap();
        assert_eq!(
            profile.clipboard_manager.as_deref().unwrap(),
            ["/opt/bin/manager", "a label", "$HOME", ""]
        );
        assert!(profile.autostart.is_empty());
        assert_eq!(
            profile.shell.len(),
            usize::from(policy == Policy::DesktopLogin)
        );
        let disabled = parse(format!("{prefix}[]").as_bytes(), policy).unwrap();
        assert!(disabled.clipboard_manager.is_none());
        for bad in [
            "'agent'",
            "['agent']",
            "['./agent']",
            "[['/agent']]",
            r#"["/agent","a\u0000b"]"#,
        ] {
            assert!(
                parse(format!("{prefix}{bad}").as_bytes(), policy).is_err(),
                "{bad}"
            );
        }
    }
    assert!(parse(valid.as_bytes(), Policy::Native).is_err());
}

#[test]
fn malformed_or_excess_shell_commands_reject_even_with_valid_autostart() {
    let ordinary = "['foot'],".repeat(32);
    let text = format!("version=1\n[desktop]\nautostart=[{ordinary}]\nshell=");
    for shell in [
        "'waybar'",
        "['waybar']",
        "[[]]",
        "[['  ', 'waybar']]",
        "[['waybar', 1]]",
        r#"[["mako", "a\u0000b"]]"#,
    ] {
        let input = format!("{text}{shell}");
        assert!(
            parse(input.as_bytes(), Policy::DesktopLogin).is_err(),
            "accepted {shell}"
        );
    }
    let commands = "['waybar'],".repeat(8);
    let input = format!("{text}[{commands}]");
    let profile = parse(input.as_bytes(), Policy::DesktopLogin).unwrap();
    assert_eq!(profile.shell.len(), 8);
    assert_eq!(profile.autostart.len(), 32);
    let excess = format!("{text}[{commands}['mako']]");
    let error = parse(excess.as_bytes(), Policy::DesktopLogin)
        .err()
        .unwrap();
    assert!(
        error.to_string().contains("desktop.shell allows at most 8"),
        "{error}"
    );
}

#[test]
fn shell_changes_validate_on_hangup_but_only_launch_at_next_login() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let layer = dir.path().join("panel.toml");
    let root = "version=1\ninclude=['panel.toml']\ndesktop.autostart=[['foot']]";
    fs::write(&path, root).unwrap();
    fs::write(
        &layer,
        "version=1\ndesktop.shell=[['waybar']]\ndesktop.idle_lock_seconds=60",
    )
    .unwrap();
    let mask = SigSet::thread_get_mask().unwrap();
    let source = Source::new(path.clone(), true).unwrap();
    Driver::Polling.runtime().unwrap().block_on(async {
        let mut active = source.load().await.unwrap();
        assert_eq!(&*active.shell[0], ["waybar"]);
        let signal = PollFd::new(source.signal).unwrap();
        fs::write(
            &layer,
            "version=1\ndesktop.shell=[['mako'],[]]\ndesktop.idle_lock_seconds=1",
        )
        .unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert_eq!(active.idle_lock, Some(Duration::from_secs(60)));
        fs::write(
            &layer,
            "version=1\ndesktop.shell=[['mako']]\ndesktop.idle_lock_seconds=2",
        )
        .unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert_eq!(active.idle_lock, Some(Duration::from_secs(2)));
        assert!(active.shell.is_empty());
        assert!(active.autostart.is_empty());
        let next = load(&path, Policy::DesktopLogin).await.unwrap();
        assert_eq!(&*next.shell[0], ["mako"]);
        fs::write(&path, format!("{root}\ndesktop.shell=[]")).unwrap();
        let cleared = load(&path, Policy::DesktopLogin).await.unwrap();
        assert!(cleared.shell.is_empty());
        assert_eq!(&*cleared.autostart[0], ["foot"]);
    });
    mask.thread_set_mask().unwrap();
}
