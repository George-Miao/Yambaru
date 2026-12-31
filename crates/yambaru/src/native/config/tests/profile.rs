use std::fs;
use std::os::unix::fs::symlink;

use super::*;

#[test]
fn desktop_preserves_connector_steps_across_numeric_spellings() {
    let profile = parse(
        br#"
        version = 1
        [outputs]
        default = {}
        min.scale = 1.0
        adjacent.scale = 1.0083333333333333
        serialized.scale = 1.0083333333333335
        fractional.scale = 1.25
        integer.scale = 2
        max.scale = 3.0
        "#,
        Policy::DesktopLogin,
    )
    .unwrap();
    let heads = profile.graphics.outputs;
    for (name, units) in [
        ("default", 120),
        ("min", 120),
        ("adjacent", 121),
        ("serialized", 121),
        ("fractional", 150),
        ("integer", 240),
        ("max", 360),
    ] {
        assert_eq!(heads[name].scale.units(), units, "{name}");
    }
}

#[test]
fn output_timing_is_desktop_only_and_requires_an_exact_progressive_request() {
    let text =
        b"version=1\n[outputs]\nPanel.timing={width=2256,height=1504,refresh_mhz=59940}\nDP-1={}";
    let heads = parse(text, Policy::DesktopLogin).unwrap().graphics.outputs;
    assert_eq!(heads["Panel"].timing, VideoMode::new(2256, 1504, 59_940));
    assert_eq!(heads["DP-1"].timing, None);
    let error = parse(text, Policy::Native).err().unwrap();
    assert!(error.to_string().contains("requires --desktop"), "{error}");
    for request in [
        "width=0,height=720,refresh_mhz=60000",
        "width=1280,height=65536,refresh_mhz=60000",
        "width=1280,height=720",
        "width=1280,height=720,refresh_mhz=0",
        "width=1280,height=720,refresh_mhz=59940.1",
        "width=1280,height=720,refresh_mhz=2147483648",
        "width=1280,height=720,refresh_mhz=60000,interlaced=true",
    ] {
        let text = format!("version=1\noutputs.Panel.timing={{{request}}}");
        assert!(
            parse(text.as_bytes(), Policy::DesktopLogin).is_err(),
            "{request}"
        );
    }
}

#[test]
fn desktop_rotations_are_exact_quarter_turns_and_combine_with_scaling() {
    for angle in [0, 90, 180, 270] {
        let text = format!("version=1\n[outputs.Panel]\nrotation={angle}\nscale=1.5");
        let error = parse(text.as_bytes(), Policy::Native).err().unwrap();
        assert!(
            error.to_string().contains("rotation requires --desktop"),
            "{error}"
        );
        let profile = parse(text.as_bytes(), Policy::DesktopLogin).unwrap();
        let panel = &profile.graphics.outputs["Panel"];
        assert_eq!(panel.rotation.degrees(), angle);
        assert_eq!(panel.scale.units(), 180);
    }
    for value in ["360", "-90", "45", "90.0", "'90'", "false"] {
        let text = format!("version=1\noutputs.Panel.rotation={value}");
        assert!(
            parse(text.as_bytes(), Policy::DesktopLogin).is_err(),
            "{value}"
        );
    }
}

#[test]
fn explicit_scale_requires_desktop_even_at_one_and_never_snaps_to_a_nearby_step() {
    let error = parse(b"version=1\noutputs.DP-1.scale=1", Policy::Native)
        .err()
        .unwrap();
    assert!(error.to_string().contains("requires --desktop"), "{error}");
    for scale in [
        "'2'",
        "true",
        "nan",
        "inf",
        "0.9999999999999999",
        "1.501",
        "1.008333333333334",
        "3.0000000000000004",
        "4",
    ] {
        let text = format!("version=1\noutputs.DP-1.scale={scale}");
        assert!(
            parse(text.as_bytes(), Policy::DesktopLogin).is_err(),
            "accepted {scale}"
        );
    }
}

#[test]
fn layered_hangup_validates_the_merged_profile_before_replacing_live_settings() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let layer = dir.path().join("current");
    let base = dir.path().join("base");
    let next = dir.path().join("next");
    fs::write(
        &path,
        "version=1\ninclude=['current']\nkeyboard.variants=['','']\noutputs.DP-1.white_nits=180",
    )
    .unwrap();
    let shared = "version=1\nkeyboard.layouts=['us','de']\noutputs.DP-1.mode='hdr'\noutputs.DP-1.\
                  scale=1.5\nscene.private_apps=['bank']";
    fs::write(
        &base,
        format!("{shared}\ntouchpad.tap=false\nscene.window.ring=5"),
    )
    .unwrap();
    symlink("base", &layer).unwrap();
    let mask = SigSet::thread_get_mask().unwrap();
    let source = Source::new(path.clone(), true).unwrap();
    Driver::Polling.runtime().unwrap().block_on(async {
        let mut active = source.load().await.unwrap();
        let head = active.graphics.outputs["DP-1"].clone();
        assert_eq!(head.mode, SignalPolicy::Hdr);
        assert_eq!(head.scale.units(), 180);
        assert_eq!(head.white_nits, 180);
        assert!(!active.pads.default.tap);
        let signal = PollFd::new(source.signal).unwrap();
        let redirect = |name: &str| {
            symlink(name, &next).unwrap();
            fs::rename(&next, &layer).unwrap();
        };
        for target in ["missing", "config.toml"] {
            redirect(target);
            hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
            assert_eq!(active.graphics.private_apps, ["bank"]);
            assert!(!active.pads.default.tap);
        }
        redirect("base");
        for invalid in [
            "keyboard.layouts=['us']\noutputs.DP-1.scale=1.5",
            "keyboard.layouts=['us','de']\noutputs.DP-1.scale=1.501",
            "keyboard.layouts=['us','de']\noutputs.DP-1.mode='pq'",
            "keyboard.layouts=['us','de']\noutputs.DP-1.mode='auto'\noutputs.DP-2.white_nits=9091",
        ] {
            fs::write(
                &base,
                format!("version=1\ntouchpad.tap=true\nscene.private_apps=[]\n{invalid}"),
            )
            .unwrap();
            hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
            assert_eq!(active.graphics.private_apps, ["bank"]);
            assert_eq!(active.graphics.outputs["DP-1"], head);
            assert!(!active.pads.default.tap);
            assert_eq!(active.window.as_ref().unwrap().profile.style.ring, 5);
        }
        fs::write(
            &base,
            format!("{shared}\ntouchpad.tap=true\nscene.window.ring=3"),
        )
        .unwrap();
        hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
        assert!(active.pads.default.tap);
        assert_eq!(active.window.unwrap().profile.style.ring, 3);
        assert_eq!(active.graphics.outputs["DP-1"], head);
    });
    mask.thread_set_mask().unwrap();
}
