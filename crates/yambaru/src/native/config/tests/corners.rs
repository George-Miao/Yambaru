use std::fmt::Write;
use std::fs;

use super::*;

#[test]
fn overview_corners_require_desktop_and_exact_nonempty_corner_lists() {
    let text = b"version=1\ndesktop.overview_corners={ 'DP-1'=['top-left'] }";
    let error = parse(text, Policy::Native).err().unwrap();
    assert!(error.to_string().contains("requires --desktop"), "{error}");
    for entry in [
        "' DP-1'=['top-left']",
        "'DP-1'=[]",
        "'DP-1'='top-left'",
        "'DP-1'=['top-left', 2]",
        "'DP-1'=['top-left', 'top-left']",
        "'DP-1'=['bottom-right', 'left']",
    ] {
        let text = format!("version=1\n[desktop.overview_corners]\n{entry}");
        assert!(
            parse(text.as_bytes(), Policy::DesktopLogin).is_err(),
            "accepted {entry}"
        );
    }
}

#[test]
fn overview_corner_limit_applies_after_merging_connectors() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut base = String::from("version=1\n[desktop.overview_corners]\n");
    for index in 0..64 {
        writeln!(base, "DP-{index}=['top-right']").unwrap();
    }
    fs::write(dir.path().join("base.toml"), base).unwrap();
    let root = "version=1\ninclude=['base.toml']\n[desktop.overview_corners]\nDP-0=['bottom-left']";
    fs::write(&path, root).unwrap();
    check(&path).unwrap();
    fs::write(&path, format!("{root}\nprivate-display=['top-left']")).unwrap();
    let error = check(&path).err().unwrap().to_string();
    assert!(error.contains("check desktop overview corners"), "{error}");
    assert!(!error.contains("private-display"));
}

#[test]
fn overview_corners_merge_per_display_and_reload_as_one_profile() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    fs::write(
        dir.path().join("base.toml"),
        "version=1\n[desktop.overview_corners]\nDP-1=['top-left']\nDP-2=['bottom-left']",
    )
    .unwrap();
    fs::write(
        &path,
        "version=1\ninclude=['base.toml']\ntouchpad.tap=false\n[desktop.overview_corners]\nDP-1=['\
         top-right','bottom-right']",
    )
    .unwrap();
    let mask = SigSet::thread_get_mask().unwrap();
    let source = Source::new(path.clone(), true).unwrap();
    Driver::Polling.runtime().unwrap().block_on(async {
        let off = OverviewCorners::default();
        assert_eq!(ProfileSet::desktop().await.unwrap().overview_corners, off);
        let mut active = source.load().await.unwrap();
        let mut expected = OverviewCorners::default();
        expected
            .try_insert("DP-1".into(), &["top-right".into(), "bottom-right".into()])
            .unwrap();
        expected
            .try_insert("DP-2".into(), &["bottom-left".into()])
            .unwrap();
        assert_eq!(active.overview_corners, expected);

        let signal = PollFd::new(source.signal).unwrap();
        let update = "version=1\ntouchpad.tap=true\n[desktop.overview_corners]";
        fs::write(&path, format!("{update}\nDP-1=['top-left']\nDP-2=[]")).unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert_eq!(active.overview_corners, expected);
        assert!(!active.pads.default.tap);

        fs::write(&path, update).unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert_eq!(active.overview_corners, off);
        assert!(active.pads.default.tap);

        fs::write(&path, format!("{update}\nDP-1=['top-left']")).unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        let mut replacement = OverviewCorners::default();
        replacement
            .try_insert("DP-1".into(), &["top-left".into()])
            .unwrap();
        assert_eq!(active.overview_corners, replacement);
        fs::write(&path, "version=1").unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert_eq!(active.overview_corners, off);
    });
    mask.thread_set_mask().unwrap();
}
