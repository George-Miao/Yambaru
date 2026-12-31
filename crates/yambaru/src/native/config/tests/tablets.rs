use std::fs;

use super::*;

#[test]
fn exact_selectors_are_independent_of_touchscreen_mappings() {
    let text = br#"
        version = 1
        [touchscreens."USB Pen 1.0"]
        output = "DP-1"
        [tablets."USB Pen 1.0"]
        output = "Virtual-1"
        [tablets."pci-0000:00:14.0-usb-0:2:1.0"]
        target = "active-output"
        [tablets.Stylus]
        target = "focused-window"
    "#;
    for policy in [Policy::Native, Policy::DesktopLogin, Policy::DesktopReload] {
        let config = parse(text, policy).unwrap().pads;
        assert_eq!(config.touchscreens["USB Pen 1.0"], "DP-1");
        assert_eq!(
            config.tablets["USB Pen 1.0"],
            TabletTarget::Output("Virtual-1".into())
        );
        assert_eq!(
            config.tablets["pci-0000:00:14.0-usb-0:2:1.0"],
            TabletTarget::ActiveOutput
        );
        assert_eq!(config.tablets["Stylus"], TabletTarget::FocusedWindow);
    }
}

#[test]
fn malformed_mapping_rejects_the_whole_profile() {
    for entry in [
        "''.output = 'DP-1'",
        "'  '.target = 'active-output'",
        "'\u{a0}'.target = 'active-output'",
        "Pen.output = 'DP-1\u{a0}'",
        "Pen = {}",
        "Pen = ['DP-1']",
        "Pen.output = 1",
        "Pen.output = ''",
        "Pen.output = ' DP-1'",
        "Pen.output = 'DP-1 '",
        "Pen.target = 'DP-1'",
        "Pen.target = 'active-output '",
        "Pen.connector = 'DP-1'",
        "Pen = { output = 'DP-1', rotation = '90' }",
        "Pen = { output = 'DP-1', target = 'focused-window' }",
        "Pen.output = 'DP-1'\n'Pen'.output = 'DP-2'",
    ] {
        let text = format!("version = 1\n[tablets]\nOther.output = 'Virtual-1'\n{entry}");
        for policy in [Policy::Native, Policy::DesktopLogin, Policy::DesktopReload] {
            assert!(parse(text.as_bytes(), policy).is_err(), "accepted {entry}");
        }
    }
}

#[test]
fn conflicting_include_preserves_live_profile_until_valid_reload() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::write(
        dir.path().join("base.toml"),
        "version=1\ntablets.Pen.output='DP-1'",
    )
    .unwrap();
    fs::write(
        &path,
        "version=1\ninclude=['base.toml']\ntouchpad.tap=false",
    )
    .unwrap();
    let mask = SigSet::thread_get_mask().unwrap();
    let source = Source::new(path.clone(), true).unwrap();
    Driver::Polling.runtime().unwrap().block_on(async {
        let mut active = source.load().await.unwrap();
        let signal = PollFd::new(source.signal).unwrap();
        let update = "touchpad.tap=true\ntablets.Pen.target='focused-window'";
        fs::write(&path, format!("version=1\ninclude=['base.toml']\n{update}")).unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert_eq!(
            active.pads.tablets["Pen"],
            TabletTarget::Output("DP-1".into())
        );
        assert!(!active.pads.default.tap);

        fs::write(&path, format!("version=1\n{update}")).unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert_eq!(active.pads.tablets["Pen"], TabletTarget::FocusedWindow);
        assert!(active.pads.default.tap);

        fs::write(&path, "version=1").unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert!(active.pads.tablets.is_empty());
    });
    mask.thread_set_mask().unwrap();
}
