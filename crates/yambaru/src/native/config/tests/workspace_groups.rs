use std::fmt::Write;
use std::fs;

use super::*;

#[test]
fn only_desktop_accepts_a_table_of_exact_connectors_and_labels() {
    let text = b"version=1\ndesktop.workspace_groups={DP-1='desk'}";
    let error = parse(text, Policy::Native).err().unwrap();
    assert!(error.to_string().contains("requires --desktop"), "{error}");
    for value in [
        "'desk'",
        "[]",
        "{DP-1=false}",
        "{DP-1=['desk']}",
        "{DP-1={group='desk'}}",
        "{''='desk'}",
        "{' DP-1'='desk'}",
        r#"{"DP\t1"='desk'}"#,
        "{DP-1=''}",
        "{DP-1='desk '}",
        "{DP-1='\u{2003}desk'}",
        r#"{DP-1="de\u007Fsk"}"#,
    ] {
        let text = format!("version=1\ndesktop.workspace_groups={value}");
        assert!(
            parse(text.as_bytes(), Policy::DesktopLogin).is_err(),
            "accepted {value}"
        );
    }
}

#[test]
fn connector_and_label_limits_count_utf8_bytes() {
    let exact = "机".repeat(85);
    let profile = |connector: &str, label: &str| {
        let text = format!("version=1\n[desktop.workspace_groups]\n'{connector}'='{label}'");
        parse(text.as_bytes(), Policy::DesktopLogin)
    };
    let mut expected = WorkspaceGroups::default();
    expected.try_insert(exact.clone(), exact.clone()).unwrap();
    assert_eq!(profile(&exact, &exact).unwrap().workspace_groups, expected);
    let long = format!("{exact}x");
    assert!(profile(&long, "desk").is_err());
    assert!(profile("DP-1", &long).is_err());
}

#[test]
fn limit_counts_distinct_connectors_across_includes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut base = String::from("version=1\n[desktop.workspace_groups]\n");
    for index in 0..64 {
        writeln!(base, "DP-{index}='desk'").unwrap();
    }
    fs::write(dir.path().join("base.toml"), base).unwrap();
    let root = "version=1\ninclude=['base.toml']\n[desktop.workspace_groups]\nDP-0='studio'";
    fs::write(&path, root).unwrap();
    check(&path).unwrap();
    fs::write(&path, format!("{root}\nprivate-display='private-group'")).unwrap();
    let error = check(&path).err().unwrap().to_string();
    assert!(error.contains("check desktop workspace groups"), "{error}");
    assert!(!error.contains("private"));
}

#[test]
fn nested_groups_merge_by_connector_and_reload_as_one_profile() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::write(
        dir.path().join("base.toml"),
        "version=1\n[desktop.workspace_groups]\nDP-1='desk'\nDP-2='desk'\nDP-3='desk'",
    )
    .unwrap();
    fs::write(
        dir.path().join("studio.toml"),
        "version=1\ninclude=['base.toml']\n[desktop.workspace_groups]\nDP-2='Studio \
         A'\nDP-3='Studio B'",
    )
    .unwrap();
    fs::write(
        &path,
        "version=1\ninclude=['studio.toml']\ntouchpad.tap=false\ndesktop.workspace_groups.DP-3='\
         Studio A'",
    )
    .unwrap();
    let mask = SigSet::thread_get_mask().unwrap();
    let source = Source::new(path.clone(), true).unwrap();
    Driver::Polling.runtime().unwrap().block_on(async {
        let mut active = source.load().await.unwrap();
        let mut expected = WorkspaceGroups::default();
        for (connector, group) in [("DP-3", "Studio A"), ("DP-1", "desk"), ("DP-2", "Studio A")] {
            expected.try_insert(connector.into(), group.into()).unwrap();
        }
        assert_eq!(active.workspace_groups, expected);

        let signal = PollFd::new(source.signal).unwrap();
        let update = "version=1\ntouchpad.tap=true\n[desktop.workspace_groups]";
        fs::write(&path, format!("{update}\nDP-1='new'\nDP-2=''")).unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert_eq!(active.workspace_groups, expected);
        assert!(!active.pads.default.tap);

        fs::write(&path, update).unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert_eq!(active.workspace_groups, WorkspaceGroups::default());
        assert!(active.pads.default.tap);

        fs::write(&path, format!("{update}\nDP-1='new'")).unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        let mut replacement = WorkspaceGroups::default();
        replacement.try_insert("DP-1".into(), "new".into()).unwrap();
        assert_eq!(active.workspace_groups, replacement);

        fs::write(&path, "version=1").unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert_eq!(active.workspace_groups, WorkspaceGroups::default());
    });
    mask.thread_set_mask().unwrap();
}
