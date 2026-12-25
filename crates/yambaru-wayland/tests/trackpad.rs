use yambaru_wayland::Trackpad;

// Reference displacements in pixels, evaluated with 80-digit decimal
// arithmetic. A relative tolerance keeps even sub-count deltas distinguishable
// from zero.
fn close(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() <= expected.abs() * 1e-12,
        "expected {expected}, got {actual}"
    );
}

#[test]
fn tiny_motion_survives_rest_and_slow_tracking() {
    let mut pad = Trackpad::new(40.0).unwrap();
    close(pad.motion(0, 1e-9, 0.0).0, 1.1265147020997345e-10);
    close(pad.motion(1_000, 0.0, -1e-9).1, -1.1265147025317374e-10);
    assert_eq!(pad.motion(2_000, 0.0, 0.0), (0.0, 0.0));
}

#[test]
fn both_tangent_joins_and_square_root_tail() {
    // 6.7 ms at 1016 counts/inch. Sample each join at x - 0.01, x and x + 0.01,
    // then x = 100. The golden tail uses sqrt(a*x + b) fitted at the second
    // join.
    let mut pad = Trackpad::new(40.0).unwrap();
    pad.motion(0, 0.0, 0.0);
    let mut time = 0;
    for (counts, pixels) in [
        (88.89052612246094, 61.867082383514806),
        (89.01590052246094, 62.02886243464448),
        (89.14127492246094, 62.19074924888601),
        (225.5485456, 238.32350433579845),
        (225.67392, 238.48539115004),
        (225.7992944, 238.64722305616803),
        (1253.744, 830.6868130296473),
    ] {
        time += 6_700;
        close(pad.motion(time, counts, 0.0).0, pixels);
    }
}

#[test]
fn physical_motion_has_one_gain_for_both_axes_and_resolutions() {
    let mut low = Trackpad::new(40.0).unwrap();
    let mut high = Trackpad::new(80.0).unwrap();
    for (time, x, y) in [
        (0, 3.433616811999991, -4.578155749333321),
        (10_000, 10.168223717722194, -13.557631623629593),
    ] {
        for (dx, dy) in [
            low.motion(time, 30.48, -40.64),
            high.motion(time, 60.96, -81.28),
        ] {
            close(dx, x);
            close(dy, y);
        }
    }
}

#[test]
fn speed_scales_the_output_not_the_input_velocity() {
    let mut pad = Trackpad::new(40.0).unwrap();
    pad.motion(0, 0.0, 0.0);
    for (time, setting, pixels) in [
        (10_000, -1.0, 0.6823053523970389),
        (20_000, 0.0, 13.646107047940779),
        (30_000, 1.0, 68.16365636063775),
    ] {
        pad.set_speed(setting).unwrap();
        close(pad.motion(time, 50.8, 0.0).0, pixels);
    }
}

#[test]
fn repeated_and_reversed_timestamps_restart_the_interval() {
    let mut pad = Trackpad::new(40.0).unwrap();
    for time in [u64::MAX, u64::MAX, 0] {
        close(pad.motion(time, 50.8, 0.0).0, 5.722694686666651);
    }
    close(pad.motion(10_000, 50.8, 0.0).0, 16.94703952953699);
}

#[test]
fn only_intervals_longer_than_one_second_are_idle() {
    let mut pad = Trackpad::new(40.0).unwrap();
    pad.motion(0, 0.0, 0.0);
    close(pad.motion(999_999, 1016.0, 0.0).0, 159.10841849859187);
    close(pad.motion(1_999_999, 1016.0, 0.0).0, 159.10837378334222);
    close(pad.motion(3_000_000, 1016.0, 0.0).0, 114.45389373333303);
    close(pad.motion(3_010_000, 50.8, 0.0).0, 16.94703952953699);
}

#[test]
fn resume_and_recalibration_keep_speed_but_removal_drops_all_state() {
    {
        let mut pad = Trackpad::new(40.0).unwrap();
        pad.set_speed(0.0).unwrap();
        pad.motion(0, 50.8, 0.0);
        pad.reset();
        close(pad.motion(10_000, 50.8, 0.0).0, 4.6080322265625);
        pad.recalibrate(80.0).unwrap();
        close(pad.motion(20_000, 101.6, 0.0).0, 4.6080322265625);
        close(pad.motion(30_000, 101.6, 0.0).0, 13.646107047940779);
    }
    let mut replacement = Trackpad::new(80.0).unwrap();
    close(replacement.motion(40_000, 101.6, 0.0).0, 5.722694686666651);
}

#[test]
fn invalid_settings_cannot_disturb_tracking() {
    let mut pad = Trackpad::new(40.0).unwrap();
    pad.motion(0, 0.0, 0.0);
    for resolution in [0.0, -1.0, f64::INFINITY, f64::NAN] {
        assert!(Trackpad::new(resolution).is_err());
        assert!(pad.recalibrate(resolution).is_err());
    }
    for speed in [-1.01, 1.01, f64::NAN] {
        assert!(pad.set_speed(speed).is_err());
    }
    close(pad.motion(10_000, 50.8, 0.0).0, 16.94703952953699);
}
