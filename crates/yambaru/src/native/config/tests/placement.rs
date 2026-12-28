use std::fmt::Write;
use std::fs;

use super::*;

#[test]
fn rules_are_desktop_only_and_require_exact_selectors_and_an_effect() {
    let text = b"version=1\n[[desktop.rules]]\napp_id='foot'\nworkspace='new'";
    let error = parse(text, Policy::Native).err().unwrap();
    assert!(error.to_string().contains("requires --desktop"), "{error}");
    for rule in [
        "floating=true",
        "app_id='foot'",
        "app_id='foot', floating=false",
        "app_id='foot', floating='true'",
        "app_id='foot', workspace='current'",
        "app_id='foot', workspace=1",
        "app_id='foot', floating=true, title='terminal'",
        "app_id='foot', output='DP-1', command=['foot']",
        "app_id='', floating=true",
        "app_id=' foot', floating=true",
        r#"app_id="foo\nt", floating=true"#,
        "app_id='foot', output=' '",
        "app_id='foot', output='DP-1 '",
        r#"app_id='foot', output="DP\u0000-1""#,
    ] {
        let text = format!("version=1\ndesktop.rules=[{{{rule}}}]");
        assert!(
            parse(text.as_bytes(), Policy::DesktopLogin).is_err(),
            "accepted {rule}"
        );
    }
}

#[test]
fn bounds_apply_to_the_complete_list_and_utf8_bytes() {
    let name = format!("{}x", "é".repeat(127));
    let mut text = format!("version=1\n[[desktop.rules]]\napp_id='{name}'\noutput='{name}'\n");
    for i in 1..64 {
        writeln!(text, "[[desktop.rules]]\napp_id='app{i}'\nfloating=true").unwrap();
    }
    parse(text.as_bytes(), Policy::DesktopLogin).unwrap();
    for field in ["app_id", "output"] {
        let oversized = text.replace(&format!("{field}='{name}'"), &format!("{field}='{name}x'"));
        assert!(parse(oversized.as_bytes(), Policy::DesktopLogin).is_err());
    }
    text.push_str("[[desktop.rules]]\napp_id='extra'\nworkspace='new'");
    assert!(parse(text.as_bytes(), Policy::DesktopLogin).is_err());
}

#[test]
fn inherited_rules_replace_or_clear_together_without_replaying_login_commands() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::write(
        dir.path().join("base.toml"),
        r"version=1
[desktop]
autostart=[['foot']]
shell=[['waybar']]
[[desktop.rules]]
app_id='foot'
output='DP-1'
workspace='new'
floating=true",
    )
    .unwrap();
    let base = "version=1\ninclude=['base.toml']\ntouchpad.tap=false";
    fs::write(&path, base).unwrap();
    let mask = SigSet::thread_get_mask().unwrap();
    let source = Source::new(path.clone(), true).unwrap();
    Driver::Polling.runtime().unwrap().block_on(async {
        let mut active = source.load().await.unwrap();
        let mut inherited = PlacementRules::default();
        inherited
            .try_insert(
                "foot".into(),
                InitialPlacement {
                    output: Some("DP-1".into()),
                    new_workspace: true,
                    floating: true,
                },
            )
            .unwrap();
        assert_eq!(active.rules, inherited);
        assert!(active.window.is_none());
        assert_eq!(&*active.autostart[0], ["foot"]);
        assert_eq!(&*active.shell[0], ["waybar"]);
        let signal = PollFd::new(source.signal).unwrap();
        let update = r"version=1
include=['base.toml']
touchpad.tap=true
[[desktop.rules]]
app_id='private-app'
output='DP-2'
floating=false";
        fs::write(
            &path,
            format!("{update}\n[[desktop.rules]]\napp_id='private-app'\nfloating=true"),
        )
        .unwrap();
        let error = check(&path).err().unwrap().to_string();
        assert!(error.contains("check window placement rules"), "{error}");
        assert!(!error.contains("private-app"));
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert_eq!(active.rules, inherited);
        assert!(!active.pads.default.tap);

        fs::write(&path, update).unwrap();
        let mut replacement = PlacementRules::default();
        replacement
            .try_insert(
                "private-app".into(),
                InitialPlacement {
                    output: Some("DP-2".into()),
                    new_workspace: false,
                    floating: false,
                },
            )
            .unwrap();
        assert_eq!(check(&path).unwrap().rules, replacement);
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert_eq!(active.rules, replacement);
        assert!(active.pads.default.tap);
        assert!(active.autostart.is_empty());
        assert!(active.shell.is_empty());

        fs::write(&path, format!("{base}\ndesktop.rules=[]")).unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert_eq!(active.rules, PlacementRules::default());
        assert!(!active.pads.default.tap);
    });
    mask.thread_set_mask().unwrap();
}
