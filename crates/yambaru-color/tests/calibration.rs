use yambaru_color::{Calibration, InvalidProfile};
use yambaru_color_tests::{SRGB_D50, matrix_profile, monitor, sampled};

fn word(bytes: &[u8], at: usize) -> usize {
    u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize
}

fn put(bytes: &mut [u8], at: usize, value: usize) {
    bytes[at..at + 4].copy_from_slice(&(value as u32).to_be_bytes());
}

fn entry(bytes: &[u8], name: &[u8; 4]) -> usize {
    (132..132 + 12 * word(bytes, 128))
        .step_by(12)
        .find(|&i| &bytes[i..i + 4] == name)
        .unwrap()
}

fn replace(bytes: &mut Vec<u8>, name: &[u8; 4], value: &[u8]) {
    let record = entry(bytes, name);
    let start = bytes.len();
    put(bytes, record + 4, start);
    put(bytes, record + 8, value.len());
    bytes.extend_from_slice(value);
    let len = bytes.len().next_multiple_of(4);
    bytes.resize(len, 0);
    put(bytes, 0, len);
}

fn curve(values: &[u16]) -> Vec<u8> {
    let mut tag = b"curv\0\0\0\0".to_vec();
    tag.extend((values.len() as u32).to_be_bytes());
    for v in values {
        tag.extend(v.to_be_bytes());
    }
    tag
}

fn para(function: u16, values: &[f64]) -> Vec<u8> {
    let mut tag = b"para\0\0\0\0".to_vec();
    tag.extend(function.to_be_bytes());
    tag.extend([0, 0]);
    for v in values {
        tag.extend(((v * 65536.).round() as i32).to_be_bytes());
    }
    tag
}

fn codes(actual: [u8; 3], expected: [f32; 3]) {
    for (a, b) in actual.into_iter().zip(expected) {
        // The ICC XYZ tags use signed 16.16, so exact half-code ties can
        // land just across the rounding boundary on either side.
        assert!(
            (f32::from(a) - b * 255.).abs() < 0.52,
            "{actual:?} vs {expected:?}"
        );
    }
}

fn close(actual: [f32; 3], expected: [f32; 3]) {
    for (a, b) in actual.into_iter().zip(expected) {
        assert!((a - b).abs() < 0.0001, "{actual:?} vs {expected:?}");
    }
}

#[test]
fn v2_media_white_does_not_readapt_pcs_colorants() {
    let mut bytes = monitor([1., 2., 1.5]);
    let v4 = Calibration::from_icc(&bytes).unwrap();
    bytes[8..12].copy_from_slice(&[2, 0x40, 0, 0]);
    let white = word(&bytes, entry(&bytes, b"wtpt") + 4);
    put(&mut bytes, white + 8, 62290);
    put(&mut bytes, white + 16, 71358);
    replace(&mut bytes, b"rTRC", &curve(&[]));
    let v2 = Calibration::from_icc(&bytes).unwrap();
    assert_eq!(v2, v4);
    codes(v2.encode([0.5, 0.25, 0.125]), [0.5, 0.5, 0.25]);
    assert_eq!(v2.encode([-1.; 3]), [0; 3]);
    assert_eq!(v2.encode([2.; 3]), [255; 3]);
}

#[test]
fn high_gamma_preserves_dark_steps_without_inverse_interpolation() {
    let profile = Calibration::from_icc(&monitor([8.; 3])).unwrap();
    assert_eq!(profile.encode([0.; 3]), [0; 3]);
    assert_eq!(profile.encode([2f32.powi(-24); 3]), [32; 3]);
}

#[test]
fn flat_monitor_response_never_fills_in_the_missing_codes() {
    let bytes = sampled(&[0, 16388, 16388, 16388, 16388, 65535]);
    let profile = Calibration::from_icc(&bytes).unwrap();
    assert_eq!(profile.encode([0.25; 3]), [51; 3]);
    assert_eq!(profile.encode([0.251; 3]), [204; 3]);
}

#[test]
fn first_representable_light_above_a_plateau_uses_the_upper_codes() {
    let bytes = sampled(&[0, 16480, 16480, 16480, 16480, 65535]);
    let display = Calibration::from_icc(&bytes).unwrap();
    let light = 16480_f32 / 65535.;
    let red = |level: f32| display.encode([level / display.matrix()[0][0], 0., 0.])[0];
    assert_eq!(red(light.next_down()), 51);
    assert_eq!(red(light), 204);
}

#[test]
fn repaired_join_uses_the_first_code_at_equal_light() {
    let mut bytes = monitor([1.; 3]);
    replace(
        &mut bytes,
        b"rTRC",
        &para(4, &[8., 1., 0., 8. / 65536., 0.25, 0., 0.]),
    );
    let display = Calibration::from_icc(&bytes).unwrap();
    let light = 2_f32 / 65536.;
    let red = |level: f32| display.encode([level / display.matrix()[0][0], 0., 0.])[0];
    assert_eq!(red(light), 64);
    assert_eq!(red(light.next_up()), 70);
}

#[test]
fn repaired_plateau_at_device_white_reaches_the_last_code() {
    let mut bytes = monitor([1.; 3]);
    let step = 1. / 65536.;
    for (tag, white) in [(b"rTRC", 1.), (b"gTRC", 0.75)] {
        replace(
            &mut bytes,
            tag,
            &para(4, &[1., step, 0., 2. * white, 0.5, white - step, 0.]),
        );
    }
    // Blue continues above 1. Its plateau at 1 is interior, so clipped
    // light still chooses the first device code on that plateau.
    replace(
        &mut bytes,
        b"bTRC",
        &para(4, &[1., 4. * step, 0., 2., 0.5, 1. - 3. * step, 0.]),
    );
    let display = Calibration::from_icc(&bytes).unwrap();
    assert_eq!(display.encode([2.; 3]), [255, 255, 128]);
    assert_eq!(display.encode([0.875; 3])[1], 255);
    // A solid clipped highlight must not pick up a false white checkerboard.
    for (rank, row) in display.bayer_thresholds()[32..].iter().enumerate() {
        let codes = row.partition_point(|&t| f32::from_le_bytes(t) <= 1.);
        assert_eq!(codes, 127 + usize::from(rank >= 8), "Bayer rank {rank}");
    }
}

#[test]
fn quantization_boundary_at_an_ascending_join_includes_the_gap() {
    let mut bytes = monitor([1.; 3]);
    replace(
        &mut bytes,
        b"rTRC",
        &para(4, &[1., 1., 0., 1., 0.5, 1. / 65536., 0.]),
    );
    let display = Calibration::from_icc(&bytes).unwrap();
    let red = (0.5 + 0.5 / 65536.) / display.matrix()[0][0];
    assert_eq!(display.encode([red, 0., 0.])[0], 128);
}

#[test]
fn icc_white_avoids_blue_contamination_of_the_green_primary() {
    // The monitor colorants are rounded to 16.16. With the specified ICC
    // PCS illuminant the small residual blue is 1.23 codes, not 3.
    let profile = Calibration::from_icc(&monitor([2.2; 3])).unwrap();
    assert_eq!(profile.encode([0., 1., 0.]), [0, 255, 1]);
}

#[test]
fn non_diagonal_primaries_are_inverted_before_clipping_and_encoding() {
    // Display R and G contribute 75% and 25% of linear sRGB red respectively.
    let display = SRGB_D50.map(|[r, g, b]| [0.75 * r, g + 0.25 * r, b]);
    let calibration = Calibration::from_icc(&matrix_profile(display, [2., 1., 1.])).unwrap();
    close(calibration.matrix()[0], [4. / 3., -1. / 3., 0.]);
    codes(calibration.encode([0.25, 0.25, 0.5]), [0.5, 0.25, 0.5]);
    codes(calibration.encode([0., 1., 0.5]), [0., 1., 0.5]);
    codes(calibration.encode([1., 0., 0.5]), [1., 0., 0.5]);
}

#[test]
fn sampled_curves_interpolate_and_cross_plateaus() {
    let mut bytes = monitor([1.; 3]);
    replace(&mut bytes, b"rTRC", &curve(&[0, 8192, 8192, 32768, 65535]));
    let calibration = Calibration::from_icc(&bytes).unwrap();
    for (linear, red) in [(0.0625, 0.125), (0.25, 7. / 12.), (0.75, 0.875)] {
        codes(calibration.encode([linear; 3]), [red, linear, linear]);
    }
}

#[test]
fn parametric_powers_invert_offsets_and_constant_toes() {
    let mut bytes = monitor([1.; 3]);
    replace(&mut bytes, b"rTRC", &para(0, &[2.]));
    replace(&mut bytes, b"gTRC", &para(1, &[2., 1.25, -0.25]));
    replace(&mut bytes, b"bTRC", &para(2, &[2., 1., -0.125, 0.125]));
    let calibration = Calibration::from_icc(&bytes).unwrap();
    codes(
        calibration.encode([0.25; 3]),
        [0.5, 0.6, 0.125_f32.sqrt() + 0.125],
    );
    assert_eq!(calibration.encode([0.1; 3])[2], 0);

    replace(
        &mut bytes,
        b"rTRC",
        &para(4, &[2., 1., 0., 0.125, 0.25, -0.015625, 0.015625]),
    );
    let offset = Calibration::from_icc(&bytes).unwrap();
    for (linear, red) in [(0.03125, 0.125_f32), (0.234375, 0.5)] {
        assert!((f32::from(offset.encode([linear; 3])[0]) - red * 255.).abs() < 0.52);
    }
}

#[test]
fn shared_parametric_srgb_matches_the_analytic_transfer_across_the_join() {
    let mut bytes = monitor([1.; 3]);
    let srgb = [2.4, 1. / 1.055, 0.055 / 1.055, 1. / 12.92, 0.04045, 0., 0.];
    replace(&mut bytes, b"rTRC", &para(3, &srgb[..5]));
    replace(&mut bytes, b"gTRC", &para(4, &srgb));
    let red = entry(&bytes, b"rTRC");
    let blue = entry(&bytes, b"bTRC");
    bytes.copy_within(red + 4..red + 12, blue + 4);
    let calibration = Calibration::from_icc(&bytes).unwrap();
    for linear in [0., 0.001, 0.003, 0.0031308, 0.004, 0.18, 0.5, 1_f32] {
        let expected = if linear <= 0.0031308 {
            12.92 * linear
        } else {
            1.055 * linear.powf(1. / 2.4) - 0.055
        };
        codes(calibration.encode([linear; 3]), [expected; 3]);
    }
}

#[test]
fn rejects_wrong_header_and_lengths_even_at_aligned_boundaries() {
    let valid = monitor([1.; 3]);
    for (at, bad) in [
        (0, [0xff; 4]),
        (8, [3, 0, 0, 0]),
        (8, [4, 0x50, 0, 0]),
        (8, [2, 0x2f, 0, 0]),
        (8, [4, 0x30, 0, 1]),
        (12, *b"scnr"),
        (16, *b"CMYK"),
        (20, *b"Lab "),
        (36, *b"bad!"),
        (64, 4_u32.to_be_bytes()),
        (68, [0; 4]),
    ] {
        let mut bytes = valid.clone();
        bytes[at..at + 4].copy_from_slice(&bad);
        assert_eq!(Calibration::from_icc(&bytes), Err(InvalidProfile::Header));
    }
    for len in [
        0,
        3,
        128,
        132,
        148,
        valid.len() - 4,
        valid.len() + 1,
        Calibration::MAX_BYTES + 4,
    ] {
        let mut bytes = valid.clone();
        bytes.resize(len, 0);
        if len >= 4 {
            put(&mut bytes, 0, len);
        }
        assert!(Calibration::from_icc(&bytes).is_err(), "{len}");
    }
}

#[test]
fn rejects_duplicate_missing_misaligned_overlapping_and_unbounded_entries() {
    let valid = monitor([1., 1.5, 2.]);
    let red = entry(&valid, b"rXYZ");
    let green = entry(&valid, b"gXYZ");
    let start = word(&valid, red + 4);
    let max = u32::MAX as usize;
    for (at, value) in [
        (128, max),
        (red, word(&valid, green)),
        (red, word(b"miss", 0)),
        (red + 4, 128),
        (red + 4, start + 1),
        (red + 4, max - 3),
        (red + 8, max),
        (red + 8, 0),
    ] {
        let mut bytes = valid.clone();
        put(&mut bytes, at, value);
        assert_eq!(
            Calibration::from_icc(&bytes),
            Err(InvalidProfile::Directory)
        );
    }
    let mut bytes = valid.clone();
    replace(&mut bytes, b"cprt", b"mluc\0\0\0\0mluc\0\0\0\0");
    let middle = word(&bytes, entry(&bytes, b"cprt") + 4) + 8;
    let desc = entry(&bytes, b"desc");
    put(&mut bytes, desc + 4, middle);
    put(&mut bytes, desc + 8, 8);
    assert_eq!(
        Calibration::from_icc(&bytes),
        Err(InvalidProfile::Directory)
    );

    let mut bytes = valid;
    put(&mut bytes, green + 4, start);
    put(&mut bytes, green + 8, 16);
    assert_eq!(
        Calibration::from_icc(&bytes),
        Err(InvalidProfile::Directory)
    );
}

#[test]
fn never_ignores_an_alternate_lut_or_required_video_card_table() {
    for name in [b"A2B0", b"B2A1", b"D2B2", b"B2D3", b"vcgt"] {
        let mut bytes = monitor([1.; 3]);
        let record = entry(&bytes, b"cprt");
        bytes[record..record + 4].copy_from_slice(name);
        assert_eq!(
            Calibration::from_icc(&bytes),
            Err(InvalidProfile::UnsupportedTransform)
        );
    }
    let mut bytes = monitor([1.; 3]);
    replace(&mut bytes, b"desc", b"mAB \0\0\0\0");
    assert_eq!(
        Calibration::from_icc(&bytes),
        Err(InvalidProfile::UnsupportedTransform)
    );
}

#[test]
fn rejects_bad_white_colorant_type_and_unstable_inverses() {
    for matrix in [
        SRGB_D50.map(|[r, g, b]| [(r + g) / 2., (r + g) / 2., b]),
        SRGB_D50.map(|[r, g, b]| [(r + g) / 2., 0.5001 * r + 0.4999 * g, b]),
        SRGB_D50.map(|[r, g, b]| [100. * r, g, b]),
    ] {
        assert_eq!(
            Calibration::from_icc(&matrix_profile(matrix, [1.; 3])),
            Err(InvalidProfile::Matrix)
        );
    }
    let mut bytes = monitor([1.; 3]);
    let white = word(&bytes, entry(&bytes, b"wtpt") + 4);
    put(&mut bytes, white + 16, 71358);
    assert_eq!(Calibration::from_icc(&bytes), Err(InvalidProfile::Matrix));
    let mut bytes = monitor([1.; 3]);
    let green = word(&bytes, entry(&bytes, b"gXYZ") + 4);
    bytes[green..green + 4].copy_from_slice(b"Lab ");
    assert_eq!(Calibration::from_icc(&bytes), Err(InvalidProfile::Matrix));
}

#[test]
fn rejects_malformed_nonmonotone_discontinuous_and_collapsed_curves() {
    let mut overrun = curve(&[0, 65535]);
    put(&mut overrun, 8, u32::MAX as usize);
    for tag in [
        overrun,
        curve(&[0]),
        curve(&[65535]),
        curve(&[0, 12345, 12344, 65535]),
        curve(&[22222, 22222]),
        para(0, &[-1.]),
        para(1, &[2., 0., 0.]),
        para(2, &[2., 1., 0., 0.25]),
        para(3, &[2., 1., -0.125, 0., 0.0625]),
        para(3, &[2., 1., 0., 10., 1. / 65536.]),
        para(4, &[1., 1., 0., -1., 0.25, 0., 0.5]),
        para(4, &[1., 1., 0., 1., 0.5, 0., -0.1]),
        para(4, &[1., 1., 0., 1., 0.5]),
        para(5, &[2.]),
    ] {
        let mut bytes = monitor([1.; 3]);
        replace(&mut bytes, b"rTRC", &tag);
        assert_eq!(
            Calibration::from_icc(&bytes),
            Err(InvalidProfile::Curve),
            "{tag:?}"
        );
    }
}
