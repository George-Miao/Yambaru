mod gpu;
mod oracle;

use oracle::{Alpha, Destination, Light, Source, WHITE, pq_code, pq_nits};

fn close(actual: f64, expected: f64, tolerance: f64) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "got {actual}, expected {expected} within {tolerance}"
    );
}

#[test]
fn neutral_targets_keep_headroom_and_separate_highlights() {
    for (destination, white, middle, high) in [
        (Destination::Hdr, 594.044725, 668.0, 769.0),
        (Destination::Display, 254.438712, 254.988766, 254.997156),
        (Destination::Capture, 244.525682, 254.052238, 254.746395),
    ] {
        for (nits, expected) in [
            (WHITE, white),
            (pq_nits(668.0 / 1023.0), middle),
            (pq_nits(769.0 / 1023.0), high),
        ] {
            for code in destination.codes([nits; 3]) {
                close(code, expected, 1e-6);
            }
        }
        assert_eq!(destination.codes([0.0; 3]), [0.0; 3]);
        assert_eq!(destination.codes([-10.0, 0.0, 5.0]), [0.0; 3]);
    }
    // A 2000 nit target has a knee at 1800. One knee-to-peak
    // interval past the knee consumes half the available headroom.
    for code in Destination::Hdr.codes([2000.0; 3]) {
        close(pq_nits(code / 1023.0), 1900.0, 1e-8);
    }
}

#[test]
fn wide_primaries_desaturate_instead_of_clipping() {
    // Both primaries have a negative component in linear sRGB. Projecting
    // toward neutral until the first channel reaches zero lifts the blue.
    for (wide, expected) in [
        ([100.0, 0.0, 0.0], [202.895769, 0.0, 52.964416]),
        ([0.0, 100.0, 0.0], [0.0, 179.578269, 100.406550]),
    ] {
        for (code, anchor) in Destination::Display.codes(wide).into_iter().zip(expected) {
            close(code, anchor, 1e-5);
        }
    }
}

#[test]
fn ordered_dither_rounds_once_at_the_destination() {
    let capture = Destination::Capture;
    // 203 nits maps to 244.526 codes. Eight out of sixteen thresholds
    // round up, alternating orientation between rows.
    for y in 0..4 {
        for x in 0..4 {
            let low = (x + y) % 2 == 0;
            let code = |seed| capture.quantize([WHITE; 3], [x, y], seed);
            assert_eq!(code(0), [if low { 244 } else { 245 }; 3]);
            assert_eq!(code(4), [if low { 245 } else { 244 }; 3]);
        }
    }
}

#[test]
fn full_range_before_mapping() {
    for (nits, code) in [(0, 0), (100, 520), (203, 594), (400, 668), (1000, 769)] {
        close(pq_code(nits.into()).round(), code.into(), 1.0);
    }
    close(pq_nits(1.0 / 1023.0), 0.000040422717646, 1e-15);
    close(pq_nits(0.5), 92.245708994, 1e-9);
    close(pq_nits(1.0), 10_000.0, 1e-10);

    let mut previous = -1.0;
    for code in 0..=1023 {
        let signal = f64::from(code) / 1023.0;
        let patch = Light::decode(Source::Pq, Alpha::Straight, [signal; 3], 1.0);
        for nits in patch.nits {
            assert!(nits > previous, "highlight collapsed at {code}");
        }
        previous = patch.nits[0];
        close(pq_code(previous), f64::from(code), 1e-8);
    }
}

#[test]
fn untagged_srgb_straddles_the_linear_cutoff() {
    for (signal, nits) in [
        (10.0 / 255.0, 0.616159776604),
        (0.04045, 0.635553405573),
        (0.040451, 0.635569858981),
        (11.0 / 255.0, 0.679346760072),
        (0.5, 43.450351517893),
        (1.0, WHITE),
    ] {
        let light = Light::decode(Source::Untagged, Alpha::Encoded, [signal; 3], 1.0);
        for component in light.nits {
            close(component, nits, 1e-10);
        }
    }
}

#[test]
fn d65_primaries_preserve_hue_and_white() {
    let columns = [
        [0.627403896, 0.069097289, 0.016391439],
        [0.329283038, 0.919540395, 0.088013308],
        [0.043313066, 0.011362316, 0.895595253],
    ];
    for (i, expected) in columns.into_iter().enumerate() {
        let mut source = [0.0; 3];
        source[i] = 1.0;
        let patch = Light::decode(Source::Untagged, Alpha::Straight, source, 1.0);
        for (component, fraction) in patch.nits.into_iter().zip(expected) {
            close(component / WHITE, fraction, 1e-9);
        }
    }
}

#[test]
fn coverage_is_linear_and_distinct_from_stored_alpha() {
    let black = Light::decode(Source::Untagged, Alpha::Encoded, [0.0; 3], 1.0);
    for (alpha, expected) in [(0.5, 101.5), (128.0 / 255.0, 101.89803921568628)] {
        let premul = Light::decode(Source::Untagged, Alpha::Encoded, [alpha; 3], alpha);
        let straight = Light::decode(Source::Untagged, Alpha::Straight, [1.0; 3], alpha);
        assert_eq!(premul, straight);
        let opaque = premul.over(black);
        assert_eq!(opaque.transmittance, 0.0);
        for component in opaque.nits {
            close(component, expected, 1e-10);
        }
    }
}

#[test]
fn pq_alpha_and_transmission_through_two_layers() {
    let front = Light::decode(Source::Pq, Alpha::Encoded, [0.25, 0.0, 0.0], 0.5);
    let back = Light::decode(Source::Pq, Alpha::Straight, [0.0, 1.0, 0.0], 0.25);
    let combined = front.over(back);
    close(combined.nits[0], 46.122854497, 1e-9);
    close(combined.nits[1], 1250.0, 1e-9);
    close(combined.transmittance, 0.375, 1e-12);
    let optical = Light::decode(Source::Pq, Alpha::Linear, [0.5; 3], 0.5);
    close(optical.nits[0], 92.245708994, 1e-9);
    for mode in [Alpha::Straight, Alpha::Linear, Alpha::Encoded] {
        for source in [Source::Pq, Source::Untagged] {
            let clear = Light::decode(source, mode, [1.0, 0.125, 0.25], 0.0);
            assert_eq!(clear.over(combined), combined);
        }
    }
}
