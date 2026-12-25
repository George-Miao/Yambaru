mod oracle;

use oracle::{Alpha, Light, Source, WHITE, pq_code, pq_nits};

fn close(actual: f64, expected: f64, tolerance: f64) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "got {actual}, expected {expected} within {tolerance}"
    );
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
