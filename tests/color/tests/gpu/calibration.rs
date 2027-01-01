use yambaru_color::Calibration;
use yambaru_color_tests::{SRGB_D50, matrix_profile, monitor};
use yambaru_render::{Damage, DisplayCalibration, History, WindowScene};

use super::*;
use crate::oracle::{monitor_codes, threshold};

const DISPLAY: Destination = Destination::Display;
const GAMMA: [f64; 3] = [2.0, 1.75, 1.5];

// Mix neighboring primaries asymmetrically, preserving the D50 white sum.
// A diagonal temperature gain cannot commute with this change of basis.
fn mixed() -> [[f64; 3]; 3] {
    SRGB_D50.map(|[r, g, b]| {
        [
            0.75 * r + 0.125 * b,
            0.25 * r + 0.75 * g,
            0.25 * g + 0.875 * b,
        ]
    })
}

fn prepare(gpu: &Renderer, bytes: &[u8]) -> DisplayCalibration {
    let profile = Calibration::from_icc(bytes).unwrap();
    gpu.prepare_calibration(&profile).unwrap()
}

// Each patch covers one complete Bayer tile. The tagged row includes light
// below the first nonzero 8-bit sRGB sample and well above the SDR knee.
const SIZE: [u32; 2] = [32, 8];
const RGB: [[u8; 3]; 8] = [
    [1; 3],
    [10, 11, 12],
    [128; 3],
    [126, 160, 214],
    [255, 0, 0],
    [0, 255, 0],
    [0, 0, 255],
    [255; 3],
];
const PQ: [[u32; 3]; 8] = [
    [0; 3],
    [24; 3],
    [86; 3],
    [520; 3],
    [594; 3],
    [668; 3],
    [769; 3],
    [769, 594, 520],
];

fn patches(gpu: &Renderer) -> [Texture; 2] {
    let rgb = RGB.map(|[r, g, b]| [b, g, r, 0]);
    let pq = PQ.map(|codes| ar30(codes, 0));
    [
        upload(gpu, Format::Xrgb8888, [8, 1], &rgb),
        upload(gpu, Format::Xrgb2101010, [8, 1], &pq),
    ]
}

fn strips([editor, video]: &[Texture; 2]) -> [Draw<'_>; 2] {
    let mut top = Draw::new(editor, [0, 0]);
    top.size = [SIZE[0], 4];
    let mut bottom = Draw::new(video, [0, 4]);
    bottom.color = Color::PQ;
    bottom.size = top.size;
    [top, bottom]
}

fn light(x: u32, y: u32) -> Light {
    let i = (x / 4) as usize;
    let (source, signal) = if y < 4 {
        (Source::Untagged, RGB[i].map(|v| f64::from(v) / 255.0))
    } else {
        (Source::Pq, PQ[i].map(|v| f64::from(v) / 1023.0))
    };
    Light::decode(source, Alpha::Straight, signal, 1.0)
}

fn check_display(
    frame: &Frame,
    reference: &Frame,
    target: Target,
    matrix: [[f64; 3]; 3],
    gamma: [f64; 3],
) {
    // The reference already passed the independent one-store optical check.
    // Resolve from those exact binary16 values so errors on a bright primary
    // cannot masquerade as curve errors in a nearly black channel.
    let linear = reference.pixels().unwrap().unwrap();
    let packed = bytes(frame, DISPLAY);
    assert_eq!(packed.len(), linear.len());
    let gains = target.gains().map(f64::from);
    for (index, pixel) in packed.iter().enumerate() {
        let pos = [index as u32 % SIZE[0], index as u32 / SIZE[0]];
        let [r, g, b, _] = linear[index];
        let nits = [r, g, b].map(|v| v.to_f64() * 100.0);
        let codes = monitor_codes(nits, gains, matrix, gamma);
        let bias = threshold(pos, SEED);
        let got = unpack(pixel, DISPLAY);
        let dim = nits.into_iter().all(|v| v < 1.0);
        for i in 0..3 {
            // Allow half a Bayer step for floating-point rounding. Inverse
            // powers can amplify cancellation at gamut boundaries by up to one
            // code; keep the strict bound on the dim ramp and the linear
            // monitor.
            let margin = if gamma[i] == 1.0 || dim {
                1.0 / 32.0
            } else {
                1.0
            };
            let quantized = |error: f64| (codes[i] + bias + error).floor() as u16;
            assert!(
                (quantized(-margin)..=quantized(margin)).contains(&got[i]),
                "{pos:?} gamma {gamma:?}: packed {got:?} vs {codes:?} + {bias}"
            );
        }
    }
}

#[test]
#[ignore = "requires isolated validated Lavapipe"]
fn a_constant_toe_preserves_black_at_every_bayer_rank() {
    let mut gpu = renderer();
    let black = upload(&gpu, Format::Xrgb8888, [1, 1], &[[0; 4]]);
    let mut draw = Draw::new(&black, [0, 0]);
    draw.size = [4, 4];
    // The second curve's first positive threshold at rank 7 is smaller
    // than the least representable f32. Neither toe may lift black.
    for profile in [
        yambaru_color_tests::sampled(&[0, 0, 16384, 65535]),
        yambaru_color_tests::black_toe(8., 74783. / 65536., -9247. / 65536.),
    ] {
        let profile = prepare(&gpu, &profile);
        let scene = WindowScene {
            calibration: Some(&profile),
            ..Default::default()
        };
        let request = plan([4, 4], std::slice::from_ref(&draw));
        let frame = ready(gpu.windows(request, Target::SDR, SEED, scene).unwrap());
        assert_eq!(bytes(&frame, DISPLAY), &[[0, 0, 0, 255]; 16]);
    }
}

#[test]
#[ignore = "requires isolated validated Lavapipe"]
fn plateau_in_the_monitor_response_keeps_its_code_jump() {
    let mut gpu = renderer();
    let white = upload(&gpu, Format::Xrgb8888, [1, 1], &[[255; 4]]);
    let bytes_profile = yambaru_color_tests::sampled(&[0, 16388, 16388, 16388, 16388, 65535]);
    let profile = prepare(&gpu, &bytes_profile);
    let scene = WindowScene {
        calibration: Some(&profile),
        ..Default::default()
    };
    // 0.25 lies just below the plateau. The inverse is 0.2*0.25*65535/16388,
    // or 50.99 codes. Just above it the first representable code is 204.
    for (opacity, range) in [(0.25, 51..=51), (0.251, 204..=205)] {
        let mut patch = Draw::new(&white, [0, 0]);
        patch.opacity = opacity;
        patch.size = [4, 4];
        let request = plan([4, 4], std::slice::from_ref(&patch));
        let frame = ready(
            gpu.windows(request, Target::sdr(100).unwrap(), SEED, scene)
                .unwrap(),
        );
        for &pixel in bytes(&frame, DISPLAY) {
            assert!(
                pixel[..3].iter().all(|v| range.contains(v)),
                "{opacity}: {pixel:?}"
            );
        }
    }
}

#[test]
#[ignore = "requires isolated validated Lavapipe"]
fn two_monitors_encode_mapped_and_tinted_light_once() {
    let mut gpu = renderer();
    let textures = patches(&gpu);
    let draws = strips(&textures);
    let reference = ready(gpu.resolve(plan(SIZE, &draws), Target::SDR, SEED).unwrap());
    check(&reference, DISPLAY, SIZE, 1, light);

    let linear = prepare(&gpu, &monitor([1.0; 3]));
    let custom = prepare(&gpu, &matrix_profile(mixed(), GAMMA));
    let warm = Target::SDR.with_temperature(Temperature::new(3500).unwrap());
    let mut submit = |output, profile: &DisplayCalibration| {
        let mut request = plan(SIZE, &draws);
        request.target.output = output;
        let scene = WindowScene {
            calibration: Some(profile),
            ..Default::default()
        };
        gpu.windows(request, warm, SEED, scene).unwrap()
    };
    let left = submit(1, &linear);
    let right = submit(2, &custom);
    drop((linear, custom));
    // Wait for the newer submission first; neither monitor may pick up the
    // other one's curves, even after the caller releases both profiles.
    for (frame, matrix, gamma) in [(right, mixed(), GAMMA), (left, SRGB_D50, [1.0; 3])] {
        let frame = ready(frame);
        assert_eq!(frame.pixels().unwrap(), reference.pixels().unwrap());
        check_display(&frame, &reference, warm, matrix, gamma);
    }
}

#[test]
#[ignore = "requires isolated validated Lavapipe"]
fn capture_and_hdr_ignore_the_sdr_profile_byte_for_byte() {
    let mut gpu = renderer();
    let textures = patches(&gpu);
    let draws = strips(&textures);
    let request = plan(SIZE, &draws);
    let profile = prepare(&gpu, &matrix_profile(mixed(), GAMMA));
    let scene = WindowScene {
        calibration: Some(&profile),
        ..Default::default()
    };
    let display = gpu.windows(request, Target::SDR, SEED, scene).unwrap();
    let [capture, hdr] = [Destination::Capture, Destination::Hdr].map(|dest| {
        let clean = gpu.resolve(request, target(dest), SEED).unwrap();
        let profiled = ready(gpu.windows(request, target(dest), SEED, scene).unwrap());
        let clean = ready(clean);
        check(&clean, dest, SIZE, 1, light);
        assert_eq!(bytes(&profiled, dest), bytes(&clean, dest));
        assert_eq!(profiled.pixels().unwrap(), clean.pixels().unwrap());
        clean
    });
    assert_eq!(capture.pixels().unwrap(), hdr.pixels().unwrap());
    check_display(&ready(display), &capture, Target::SDR, mixed(), GAMMA);
}

#[test]
#[ignore = "requires isolated validated Lavapipe"]
fn mirror_redacts_before_its_own_sdr_profile_or_hdr_resolve() {
    let mut gpu = renderer();
    let textures = patches(&gpu);
    let [editor, video] = strips(&textures);
    let white = upload(&gpu, Format::Xrgb8888, [1, 1], &[[255; 4]]);
    let mut private = Draw::new(&white, [4, 0]);
    private.size = [4, SIZE[1]];
    private.privacy.private = true;
    let draws = [editor, video, private];
    let request = plan(SIZE, &draws);
    let expected = |public| {
        move |x, y| {
            if (4..8).contains(&x) {
                Light {
                    nits: [if public { 0. } else { WHITE }; 3],
                    transmittance: 0.,
                }
            } else {
                light(x, y)
            }
        }
    };
    let source = gpu
        .windows(request, Target::SDR, SEED, WindowScene::default())
        .unwrap();
    let profile = prepare(&gpu, &matrix_profile(mixed(), GAMMA));
    let scene = WindowScene {
        calibration: Some(&profile),
        ..Default::default()
    };
    let warm = Target::SDR.with_temperature(Temperature::new(3500).unwrap());
    let hdr = Destination::Hdr;
    let calibrated = gpu.mirror(request, warm, SEED, scene).unwrap();
    let pq = gpu.mirror(request, target(hdr), SEED, scene).unwrap();
    let cool = Target::hdr10(100, 2000)
        .unwrap()
        .with_temperature(Temperature::new(10_000).unwrap());
    let dimmer = gpu.mirror(request, cool, SEED, scene).unwrap();
    let capture = ready(gpu.windows(request, Target::CAPTURE, SEED, scene).unwrap());
    check(&ready(source), DISPLAY, SIZE, 1, expected(false));
    check(&capture, Destination::Capture, SIZE, 1, expected(true));
    check(&ready(pq), hdr, SIZE, 1, expected(true));
    let calibrated = ready(calibrated);
    assert_eq!(calibrated.pixels().unwrap(), capture.pixels().unwrap());
    check_display(&calibrated, &capture, warm, mixed(), GAMMA);

    // Changing SDR reference white on the PQ mirror affects the editor
    // but not the tagged video. The destination gain applies to both.
    let dimmer = ready(dimmer);
    let packed = bytes(&dimmer, hdr);
    for (index, nits) in [(31, 100.), (4 * 32 + 24, pq_nits(769. / 1023.)), (4, 0.)] {
        let actual = unpack(&packed[index], hdr);
        let ideal = cool.gains().map(|gain| pq_code(nits * f64::from(gain)));
        for (got, want) in actual.into_iter().zip(ideal) {
            assert!(
                got.abs_diff(want.round() as u16) <= 1,
                "{index}: {actual:?} vs {ideal:?}"
            );
        }
    }
}

#[test]
#[ignore = "requires isolated validated Lavapipe"]
fn replacing_and_removing_profiles_preserves_undamaged_history() {
    let mut gpu = renderer();
    let textures = patches(&gpu);
    let draws = strips(&textures);
    let mut full = plan(SIZE, &draws);
    let reference = ready(gpu.resolve(full, Target::SDR, SEED).unwrap());
    check(&reference, DISPLAY, SIZE, 1, light);
    let linear = prepare(&gpu, &monitor([1.0; 3]));
    let custom = prepare(&gpu, &matrix_profile(mixed(), GAMMA));
    full.readback = false;
    let scene = WindowScene {
        calibration: Some(&linear),
        ..Default::default()
    };
    let prior = ready(gpu.windows(full, Target::SDR, SEED, scene).unwrap());
    let history = prior.history().unwrap();
    check_display(&prior, &reference, Target::SDR, SRGB_D50, [1.0; 3]);

    // No surfaces are resubmitted. Invalidating the working image instead
    // of just the packed output would silently turn both strips black.
    let mut request = plan(SIZE, &[]);
    let mut retain = |previous: &History, calibration: Option<&DisplayCalibration>, readback| {
        request.target.frame += 1;
        request.readback = readback;
        let scene = WindowScene {
            damage: Some(Damage {
                previous,
                rect: [0; 4],
            }),
            calibration,
            ..Default::default()
        };
        gpu.windows(request, Target::SDR, SEED, scene).unwrap()
    };
    let old = retain(&history, Some(&linear), false);
    drop(linear);
    let replaced = ready(retain(&history, Some(&custom), false));
    let history = replaced.history().unwrap();
    let current = retain(&history, Some(&custom), false);
    drop(custom);
    let reset = ready(retain(&history, None, true));

    let whole = [0, 0, SIZE[0] as i32, SIZE[1] as i32];
    assert_eq!(replaced.repaint(), whole);
    check_display(&replaced, &reference, Target::SDR, mixed(), GAMMA);
    assert_eq!(reset.repaint(), whole);
    assert_eq!(bytes(&reset, DISPLAY), bytes(&reference, DISPLAY));
    assert_eq!(reset.pixels().unwrap(), reference.pixels().unwrap());
    for (queued, expected) in [(old, prior), (current, replaced)] {
        let queued = ready(queued);
        assert_eq!(queued.repaint(), [0; 4]);
        assert_eq!(bytes(&queued, DISPLAY), bytes(&expected, DISPLAY));
    }
}
