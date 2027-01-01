use std::fs;

use yambaru_color_tests::monitor;

use super::*;

#[test]
fn mirrors_can_share_an_independently_configured_source() {
    let dir = tempfile::tempdir().unwrap();
    let icc = dir.path().join("projector.icc");
    fs::write(&icc, monitor([2.; 3])).unwrap();
    let path = dir.path().join("settings.toml");
    fs::write(
        &path,
        format!(
            "version=1
             scene.private_apps=['Vault']
             [outputs.Panel]
             scale=1.5
             direct_scanout=true
             vrr='fullscreen'
             [outputs.Projector]
             mirror_of='Panel'
             mirror_private_apps=['mail','Mail','mail']
             scale=1.0
             rotation=270
             mode='hdr'
             timing={{width=1280,height=720,refresh_mhz=60000}}
             vrr='always'
             temperature_kelvin=4000
             icc_profile='{}'
             [outputs.Peer]
             mirror_of='Panel'
             mirror_private_apps=[]",
            icc.display()
        ),
    )
    .unwrap();
    let graphics = check(&path).unwrap().graphics;
    assert_eq!(graphics.private_apps, ["Vault"]);
    let source = &graphics.outputs["Panel"];
    assert!(source.mirror_of.is_none() && source.direct_scanout);
    assert_eq!(source.scale.units(), 180);
    assert_eq!(source.vrr, VrrMode::Fullscreen);
    let sink = &graphics.outputs["Projector"];
    assert_eq!(sink.mirror_of.as_deref(), Some("Panel"));
    assert_eq!(sink.mirror_private_apps, ["Mail", "mail"]);
    assert_eq!(sink.rotation.degrees(), 270);
    assert_eq!(sink.mode, SignalPolicy::Hdr);
    assert_eq!(sink.timing, VideoMode::new(1280, 720, 60_000));
    assert_eq!(sink.vrr, VrrMode::Always);
    assert_eq!(sink.temperature.kelvin(), 4000);
    assert!(sink.calibration.is_some());
    assert!(graphics.outputs["Peer"].mirror_private_apps.is_empty());
}

#[test]
fn mirror_selectors_are_bounded_but_private_ids_are_not_placement_selectors() {
    let connector = "机".repeat(85);
    let long = format!("{connector}x");
    let profile = |sink: &str, source: &str| {
        let text = format!(
            "version=1\n[outputs.'{sink}']\nmirror_of='{source}'\nmirror_private_apps=['{long}']"
        );
        parse(text.as_bytes(), Policy::DesktopLogin)
    };
    let graphics = profile("DP-1", &connector).unwrap().graphics;
    assert!(!graphics.outputs.contains_key(&connector));
    assert_eq!(
        graphics.outputs["DP-1"].mirror_private_apps,
        [long.as_str()]
    );
    let sink = profile(&connector, "Panel").unwrap().graphics;
    assert_eq!(sink.outputs[&connector].mirror_of.as_deref(), Some("Panel"));
    for invalid in ["", " Panel", "Panel\u{2003}", "DP\t1", &long] {
        assert!(profile(invalid, "Panel").is_err(), "sink: {invalid:?}");
        assert!(profile("DP-1", invalid).is_err(), "source: {invalid:?}");
    }
}

#[test]
fn only_desktop_accepts_mirrors_and_only_sinks_accept_redactions() {
    let error = parse(b"version=1\noutputs.DP-1.mirror_of='Panel'", Policy::Native)
        .err()
        .unwrap();
    assert!(error.to_string().contains("requires --desktop"), "{error}");
    for invalid in [
        "A.mirror-of='B'",
        "A.mirror_of=['B']",
        "A.mirror_of='A'",
        "A.mirror_of='B'\nB.mirror_of='C'",
        "A.mirror_of='B'\nB.mirror_of='A'",
        "A.mirror_private_apps=[]",
        "A.mirror_private_apps=['Chat']",
        "A.mirror_of='B'\nA.mirror_private_apps='Chat'",
        "A.mirror_of='B'\nA.mirror_private_apps=[true]",
        "A.mirror_of='B'\nA.mirror_private_apps=['']",
        "A.mirror_of='B'\nA.mirror_private_apps=['Chat\u{a0}']",
        "A.mirror_of='B'\nA.scale=1.25",
        "A.mirror_of='B'\nA.direct_scanout=true",
        "A.mirror_of='B'\nA.vrr='fullscreen'",
    ] {
        let text = format!("version=1\n[outputs]\n{invalid}");
        assert!(
            parse(text.as_bytes(), Policy::DesktopLogin).is_err(),
            "accepted {invalid}"
        );
    }
}

#[test]
fn layered_mirror_errors_roll_back_color_privacy_and_input_together() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.toml");
    fs::write(
        dir.path().join("base.toml"),
        "version=1
        touchpad.tap=false
        scene.private_apps=['Vault']
        [outputs.Projector]
        mirror_of='Panel'
        mirror_private_apps=['Chat','Mail']
        temperature_kelvin=4000",
    )
    .unwrap();
    let root = "version=1\ninclude=['base.toml']";
    fs::write(&path, root).unwrap();
    let mask = SigSet::thread_get_mask().unwrap();
    let source = Source::new(path.clone(), true).unwrap();
    Driver::Polling.runtime().unwrap().block_on(async {
        let mut active = source.load().await.unwrap();
        let original = active.graphics.outputs["Projector"].clone();
        let signal = PollFd::new(source.signal).unwrap();
        let update = format!(
            "{root}\ntouchpad.tap=true\nscene.private_apps=[]\noutputs.Projector.\
             temperature_kelvin=6000"
        );
        for invalid in [
            "outputs.Panel.mirror_of='PrivateSource'",
            "outputs.Projector.mirror_private_apps=[' PrivateChat']",
        ] {
            fs::write(&path, format!("{update}\n{invalid}")).unwrap();
            let error = check(&path).err().unwrap().to_string();
            assert!(
                error.contains("mirror_of") && !error.contains("Private"),
                "{error}"
            );
            hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
            assert_eq!(active.graphics.outputs["Projector"], original);
            assert_eq!(active.graphics.private_apps, ["Vault"]);
            assert!(!active.pads.default.tap);
        }
        fs::write(
            &path,
            format!("{update}\noutputs.Projector.mirror_private_apps=['Mail','Chat','Mail']"),
        )
        .unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        let sink = &active.graphics.outputs["Projector"];
        assert_eq!(sink.mirror_of.as_deref(), Some("Panel"));
        assert_eq!(sink.mirror_private_apps, ["Chat", "Mail"]);
        assert_eq!(sink.temperature.kelvin(), 6000);
        assert!(active.graphics.private_apps.is_empty());
        assert!(active.pads.default.tap);
    });
    mask.thread_set_mask().unwrap();
}
