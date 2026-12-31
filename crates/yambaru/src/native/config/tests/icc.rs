use std::fs;
use std::os::unix::fs::symlink;

use rustix::event::{self, PollFlags, Timespec};
use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
use rustix::fs::{CWD, Mode, mkfifoat};
use yambaru_color_tests::monitor;

use super::*;

#[test]
fn merged_profiles_follow_store_links_and_reload_changed_bytes_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.toml");
    let target = dir.path().join("monitor.icc");
    let link = dir.path().join("$literal profile.icc");
    fs::write(&target, monitor([1.0; 3])).unwrap();
    symlink("monitor.icc", &link).unwrap();
    fs::write(
        dir.path().join("base"),
        "version=1\n[outputs.Panel]\nmode='hdr'\nicc_profile='overridden'\ntemperature_kelvin=4000",
    )
    .unwrap();
    let root = format!(
        "version=1\ninclude=['base']\noutputs.Panel.icc_profile='{}'\noutputs.Peer.mode='sdr'",
        link.display()
    );
    fs::write(&path, &root).unwrap();
    let mask = SigSet::thread_get_mask().unwrap();
    let source = Source::new(path.clone(), true).unwrap();
    Driver::Polling.runtime().unwrap().block_on(async {
        let mut active = source.load().await.unwrap();
        let panel = &active.graphics.outputs["Panel"];
        assert_eq!(panel.mode, SignalPolicy::Hdr);
        assert_eq!(panel.temperature.kelvin(), 4000);
        assert!(active.graphics.outputs["Peer"].calibration.is_none());
        let red = |profile: &ProfileSet| {
            profile.graphics.outputs["Panel"]
                .calibration
                .as_ref()
                .unwrap()
                .encode([0.25; 3])[0]
        };
        assert_eq!(red(&active), 64);

        let signal = PollFd::new(source.signal).unwrap();
        fs::write(&target, monitor([2.0; 3])).unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        let calibrated = red(&active);
        assert!((127..=128).contains(&calibrated));

        fs::write(&path, format!("{root}\noutputs.Peer.white_nits=300")).unwrap();
        fs::write(&target, b"not a profile").unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert_eq!(red(&active), calibrated);
        assert_eq!(active.graphics.outputs["Peer"].white_nits, 203);

        fs::write(
            &path,
            "version=1\noutputs.Panel={}\noutputs.Peer.white_nits=300",
        )
        .unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert!(active.graphics.outputs["Panel"].calibration.is_none());
        assert_eq!(active.graphics.outputs["Peer"].white_nits, 300);
    });
    mask.thread_set_mask().unwrap();
}

#[test]
fn only_desktop_accepts_a_named_absolute_literal_profile_path() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("display.icc");
    fs::write(&path, monitor([1.0; 3])).unwrap();
    let path = path.display();
    let source = format!("version=1\noutputs.Panel.icc_profile='{path}'");
    let error = parse(source.as_bytes(), Policy::Native).err().unwrap();
    assert!(error.to_string().contains("requires --desktop"), "{error}");
    for value in [
        "''",
        "'relative'",
        "'~/panel.icc'",
        r#""/panel\u0000.icc""#,
        &format!("'/{}'", "é".repeat(2048)),
    ] {
        let text = format!("version=1\noutputs.Panel.icc_profile={value}");
        let error = parse(text.as_bytes(), Policy::DesktopLogin).err().unwrap();
        assert!(error.to_string().contains("absolute path"), "{error}");
    }
    for setting in [
        format!("Panel.icc-profile='{path}'"),
        format!("Panel.icc_profile=['{path}']"),
        format!(
            "Panel=['sdr','off',false,203,6500,'{path}',1,0,{{width=1,height=1,\
             refresh_mhz=60000}}]"
        ),
    ] {
        let text = format!("version=1\n[outputs]\n{setting}");
        assert!(
            parse(text.as_bytes(), Policy::DesktopLogin).is_err(),
            "{setting}"
        );
    }
}

#[test]
fn offline_check_rejects_missing_nonregular_oversized_and_invalid_profiles_privately() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("settings");
    let path = dir.path().join("private-monitor.icc");
    fs::write(
        &root,
        format!("version=1\noutputs.Absent.icc_profile='{}'", path.display()),
    )
    .unwrap();
    let rejected = |expected: &str| {
        let error = check(&root).err().unwrap().to_string();
        assert!(
            error.contains("icc_profile") && error.contains(expected),
            "{error}"
        );
        assert!(!error.contains("private-"), "{error}");
    };
    rejected("regular");
    fs::create_dir(&path).unwrap();
    rejected("regular");
    fs::remove_dir(&path).unwrap();
    mkfifoat(CWD, &path, Mode::RUSR | Mode::WUSR).unwrap();
    // A regression in the open flags must not hang the test process.
    let _peer = fs::File::options()
        .read(true)
        .write(true)
        .open(&path)
        .unwrap();
    let events = inotify::init(CreateFlags::CLOEXEC).unwrap();
    inotify::add_watch(&events, &path, WatchFlags::OPEN).unwrap();
    rejected("regular");
    let mut watch = [event::PollFd::new(&events, PollFlags::IN)];
    assert_eq!(
        event::poll(&mut watch, Some(&Timespec::default())).unwrap(),
        0,
        "checking a profile opened the FIFO for I/O"
    );
    fs::remove_file(&path).unwrap();
    fs::File::create(&path)
        .unwrap()
        .set_len(4 * 1024 * 1024 + 1)
        .unwrap();
    rejected("4 MiB");
    fs::write(&path, b"private-bytes").unwrap();
    rejected("ICC");
    let mut unsupported = monitor([1.0; 3]);
    unsupported[12..16].copy_from_slice(b"prtr");
    fs::write(&path, unsupported).unwrap();
    rejected("ICC");
}

#[test]
fn profiles_cannot_change_before_the_verified_config_is_released() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("settings");
    let path = dir.path().join("private-monitor.icc");
    let next = dir.path().join("next");
    fs::write(&root, "version=1\ninclude=['base']").unwrap();
    fs::write(
        dir.path().join("base"),
        format!("version=1\noutputs.Panel.icc_profile='{}'", path.display()),
    )
    .unwrap();
    let bytes = monitor([1.0; 3]);
    for policy in [Policy::DesktopLogin, Policy::DesktopReload] {
        fs::write(&path, &bytes).unwrap();
        // Even an identical replacement after preparation must invalidate
        // the candidate without exposing private paths.
        let candidate = Candidate::load(&root, policy).unwrap();
        if policy == Policy::DesktopReload {
            fs::write(&next, &bytes).unwrap();
            fs::rename(&next, &path).unwrap();
        } else {
            fs::write(&path, monitor([2.0; 3])).unwrap();
        }
        let (stage, error) = candidate.verify().err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(stage.contains("icc_profile"), "{stage}");
        assert_eq!(error.to_string(), stage);
    }
}

#[test]
fn monitor_preparation_cannot_publish_replaced_toml_layers() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("settings");
    let base = dir.path().join("base");
    let path = dir.path().join("display.icc");
    let next = dir.path().join("next");
    fs::write(&path, monitor([1.; 3])).unwrap();
    fs::write(&root, "version=1\ninclude=['base']").unwrap();
    fs::write(
        &base,
        format!("version=1\noutputs.Panel.icc_profile='{}'", path.display()),
    )
    .unwrap();
    for layer in [&base, &root] {
        let candidate = Candidate::load(&root, Policy::DesktopReload).unwrap();
        fs::copy(layer, &next).unwrap();
        fs::rename(&next, layer).unwrap();
        let (stage, error) = candidate.verify().err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(stage.contains("configuration files"));
    }
}

#[test]
fn profile_count_includes_disconnected_connectors_and_repeated_paths() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("display.icc");
    fs::write(&path, monitor([1.0; 3])).unwrap();
    let mut text = String::from("version=1\n[outputs]\nPeer={}\n");
    for index in 1..=16 {
        text.push_str(&format!("DP-{index}.icc_profile='{}'\n", path.display()));
    }
    let accepted = parse(text.as_bytes(), Policy::DesktopLogin).unwrap();
    assert!(accepted.graphics.outputs["DP-16"].calibration.is_some());
    text.push_str(&format!("DP-17.icc_profile='{}'\n", path.display()));
    let error = parse(text.as_bytes(), Policy::DesktopReload).err().unwrap();
    assert!(error.to_string().contains("at most 16"), "{error}");
}
