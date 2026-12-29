use std::fmt::Write;
use std::fs;

use super::*;

#[test]
fn native_rules_resolve_independently_against_the_global_style() {
    let window = parse(
        br"
        version = 1
        [scene.window]
        radius = 10
        ring = 11
        shadow = 12
        opacity = 13
        inactive_dim = 14
        preview_dim = 15
        backdrop_dim = 16
        shadow_alpha = 17
        [[scene.window.rules]]
        app_id = 'Terminal'
        radius = 0
        ring = 255
        shadow = 2
        opacity = 1
        [[scene.window.rules]]
        app_id = 'terminal'
        inactive_dim = 4
        preview_dim = 5
        backdrop_dim = 6
        shadow_alpha = 7
        [[scene.window.rules]]
        app_id = 'editor'
        opacity = 13
        ",
        Policy::Native,
    )
    .unwrap()
    .window
    .unwrap();
    let base = Style {
        radius: 10,
        ring: 11,
        shadow: 12,
        opacity: 13,
        inactive_dim: 14,
        preview_dim: 15,
        backdrop_dim: 16,
        shadow_alpha: 17,
    };
    let mut expected = AppearanceRules::default();
    expected
        .try_insert(
            "Terminal".into(),
            Style {
                radius: 0,
                ring: 255,
                shadow: 2,
                opacity: 1,
                ..base
            },
        )
        .unwrap();
    expected
        .try_insert(
            "terminal".into(),
            Style {
                inactive_dim: 4,
                preview_dim: 5,
                backdrop_dim: 6,
                shadow_alpha: 7,
                ..base
            },
        )
        .unwrap();
    expected.try_insert("editor".into(), base).unwrap();
    assert_eq!(window.profile.style, base);
    assert_eq!(window.appearance, expected);
}

#[test]
fn entries_require_an_exact_selector_and_only_style_fields() {
    for rule in [
        "{radius=1}",
        "{app_id='private-app'}",
        "{app_id='', ring=0}",
        "{app_id=' private-app', ring=0}",
        r#"{app_id="private-app\u00a0", ring=0}"#,
        r#"{app_id="private-app\nname", ring=0}"#,
        "{app_id='private-app', opacity=0}",
        "{app_id='private-app', radius=-1}",
        "{app_id='private-app', shadow=256}",
        "{app_id='private-app', preview_dim=1.5}",
        "{app_id='private-app', ring=1, motion={reduced=true}}",
        "{app_id='private-app', ring=1, hook='/missing'}",
        "{app_id='private-app', ring=1, background_fps={Game=5}}",
        "{app_id='private-app', ring=1, floating=true}",
        "{app_id='private-app', ring=1, rules=[]}",
        "'private-app'",
    ] {
        let text = format!("version=1\nscene.window.rules=[{rule}]");
        let Some(error) = parse(text.as_bytes(), Policy::Native).err() else {
            panic!("accepted {rule}");
        };
        assert!(!error.to_string().contains("private-app"), "{error}");
    }
}

#[test]
fn limits_count_utf8_bytes_and_unique_rules() {
    let id = format!("{}x", "é".repeat(127));
    let mut text = format!("version=1\n[[scene.window.rules]]\napp_id='{id}'\nring=0\n");
    for i in 1..64 {
        writeln!(text, "[[scene.window.rules]]\napp_id='app{i}'\nring=0").unwrap();
    }
    parse(text.as_bytes(), Policy::DesktopLogin).unwrap();
    let oversized = text.replace(&id, &format!("{id}x"));
    assert!(parse(oversized.as_bytes(), Policy::DesktopLogin).is_err());
    text.push_str("[[scene.window.rules]]\napp_id='extra'\nring=0");
    assert!(parse(text.as_bytes(), Policy::DesktopLogin).is_err());
}

#[test]
fn reload_replaces_or_clears_inherited_rules_and_rolls_back_collisions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::write(
        dir.path().join("base.toml"),
        "version=1\nscene.window.radius=4\n[[scene.window.rules]]\napp_id='editor'\nring=0",
    )
    .unwrap();
    let base = "version=1\ninclude=['base.toml']";
    fs::write(
        &path,
        format!("{base}\ntouchpad.tap=false\nscene.window.radius=8"),
    )
    .unwrap();
    let mask = SigSet::thread_get_mask().unwrap();
    let source = Source::new(path.clone(), true).unwrap();
    Driver::Polling.runtime().unwrap().block_on(async {
        let mut active = source.load().await.unwrap();
        let signal = PollFd::new(source.signal).unwrap();
        let mut inherited = AppearanceRules::default();
        inherited
            .try_insert(
                "editor".into(),
                Style {
                    radius: 8,
                    ring: 0,
                    ..Style::default()
                },
            )
            .unwrap();
        assert_eq!(active.window.as_ref().unwrap().appearance, inherited);

        let update = format!(
            "{base}\ntouchpad.tap=true\n[[scene.window.rules]]\napp_id='private-app'\nopacity=200"
        );
        fs::write(
            &path,
            format!("{update}\n[[scene.window.rules]]\napp_id='private-app'\nshadow=0"),
        )
        .unwrap();
        let error = check(&path).err().unwrap().to_string();
        assert!(error.contains("check window appearance"), "{error}");
        assert!(!error.contains("private-app"));
        let error = prepare(&path, Policy::DesktopReload)
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("scene.window.rules[1]"), "{error}");
        assert!(!error.contains("private-app"));
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert!(!active.pads.default.tap);
        let window = active.window.as_ref().unwrap();
        assert_eq!(window.profile.style.radius, 8);
        assert_eq!(window.appearance, inherited);

        fs::write(&path, update).unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        let mut replacement = AppearanceRules::default();
        replacement
            .try_insert(
                "private-app".into(),
                Style {
                    radius: 4,
                    opacity: 200,
                    ..Style::default()
                },
            )
            .unwrap();
        assert!(active.pads.default.tap);
        assert_eq!(active.window.as_ref().unwrap().appearance, replacement);

        fs::write(&path, format!("{base}\nscene.window.rules=[]")).unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        let window = active.window.unwrap();
        assert_eq!(window.profile.style.radius, 4);
        assert_eq!(window.appearance, AppearanceRules::default());
    });
    mask.thread_set_mask().unwrap();
}
