use naga::back::spv;
use naga::valid::{Capabilities, ValidationFlags, Validator};
use yambaru_color::{InvalidTarget, Target, WGSL};

#[test]
fn rejects_zero_and_unrepresentable_luminance_without_overflow() {
    for white in [0, 10_001, u16::MAX] {
        assert_eq!(Target::sdr(white), Err(InvalidTarget::White(white)));
        assert_eq!(Target::capture(white), Err(InvalidTarget::White(white)));
        assert_eq!(Target::hdr10(white, 1000), Err(InvalidTarget::White(white)));
    }
    for peak in [0, 10_001, u16::MAX] {
        assert_eq!(Target::hdr10(203, peak), Err(InvalidTarget::Peak(peak)));
    }
    assert_eq!(Target::sdr(1).unwrap().peak(), 1.0);
    assert_eq!(Target::sdr(10_000).unwrap().peak(), 10_000.0);
}

#[test]
fn hdr_white_must_stay_below_or_at_the_fixed_knee() {
    let dim = Target::hdr10(1, 10_000).unwrap();
    let bright = Target::hdr10(9000, 10_000).unwrap();
    assert_ne!(dim, bright);
    assert_eq!(dim.peak(), bright.peak());
    assert_eq!(bright.peak(), 10_000.0);
    for (white, peak) in [(1, 1), (203, 225), (9001, 10_000)] {
        assert_eq!(
            Target::hdr10(white, peak),
            Err(InvalidTarget::Headroom { white, peak })
        );
    }
    assert_eq!(Target::hdr10(203, 226).unwrap().white(), 203);
}

#[test]
fn capture_reserves_fractional_headroom_without_exceeding_the_ceiling() {
    for (white, peak) in [(1, 1.1), (203, 223.3), (9090, 9999.0)] {
        let capture = Target::capture(white).unwrap();
        assert_eq!(capture.peak(), peak);
        assert_ne!(capture, Target::sdr(white).unwrap());
    }
    assert_eq!(Target::capture(9091), Err(InvalidTarget::White(9091)));
}

#[test]
fn optical_functions_lower_to_vulkan_without_optional_features() {
    let fragment = r#"
        @fragment
        fn output(@location(0) pixel: vec4f, @builtin(position) pos: vec4f) -> @location(0) vec4f {
            let decoded = color_decode(pixel, 0u, 203.0);
            return color_resolve(decoded.rgb, 1u, 1000.0, vec2u(pos.xy), 0u, vec3f(1.0));
        }
    "#;
    let source = [WGSL, fragment].concat();
    let module = naga::front::wgsl::parse_str(&source)
        .unwrap_or_else(|err| panic!("{}", err.emit_to_string(&source)));
    let info = Validator::new(ValidationFlags::all(), Capabilities::empty())
        .validate(&module)
        .unwrap_or_else(|err| panic!("{}", err.emit_to_string(&source)));
    let words = spv::write_vec(&module, &info, &spv::Options::default(), None).unwrap();
    assert_eq!(words[0], 0x0723_0203);
}
