use std::time::{Duration, Instant};
use std::{env, thread};

use yambaru_color::{Alpha as Representation, Color, Target, Temperature};
use yambaru_render::{Draw, Format, Frame, Layout, Plan, Renderer, Texture};

use crate::oracle::{Alpha, Destination, Light, Source, WHITE, pq_code, pq_nits};

mod calibration;
mod privacy;
mod scene;

const SEED: u32 = 0x2d;
const TARGETS: [Destination; 3] = [Destination::Hdr, Destination::Display, Destination::Capture];

fn renderer() -> Renderer {
    let driver = env::var("VK_DRIVER_FILES").expect("pin the Lavapipe ICD");
    assert!(driver.contains("lvp_icd") && !driver.contains(':'));
    assert_eq!(
        env::var("VK_INSTANCE_LAYERS").unwrap(),
        "VK_LAYER_KHRONOS_validation"
    );
    let renderer = Renderer::new(None).unwrap();
    assert!(renderer.device_name().contains("llvmpipe"));
    renderer
}

fn target(destination: Destination) -> Target {
    match destination {
        Destination::Hdr => Target::hdr10(203, 2000).unwrap(),
        Destination::Capture => Target::CAPTURE,
        Destination::Display => Target::SDR,
    }
}

fn plan<'a>(size: [u32; 2], draws: &'a [Draw<'a>]) -> Plan<'a> {
    Plan {
        target: yambaru_render::Target {
            epoch: 1,
            output: 1,
            generation: 1,
            frame: 1,
            revision: 1,
        },
        size,
        deadline: Instant::now() + Duration::from_secs(1),
        draws,
        cursor: None,
        readback: true,
    }
}

fn ready(frame: Frame) -> Frame {
    let timeout = Instant::now() + Duration::from_secs(3);
    while !frame.is_ready().unwrap() {
        assert!(Instant::now() < timeout, "Lavapipe fence timeout");
        thread::sleep(Duration::from_micros(100));
    }
    frame
}

fn upload(renderer: &Renderer, format: Format, size: [u32; 2], pixels: &[[u8; 4]]) -> Texture {
    renderer
        .upload(
            Layout {
                size,
                format,
                offset: 0,
                stride: size[0] * 4,
            },
            pixels.as_flattened(),
        )
        .unwrap()
}

fn ar30([r, g, b]: [u32; 3], a: u32) -> [u8; 4] {
    ((a << 30) | (r << 20) | (g << 10) | b).to_le_bytes()
}

fn bytes(frame: &Frame, destination: Destination) -> &[[u8; 4]] {
    let (pixels, rest) = match destination {
        Destination::Hdr => frame.xrgb2101010(),
        _ => frame.xrgb8888(),
    }
    .unwrap()
    .unwrap()
    .as_chunks();
    assert!(rest.is_empty());
    pixels
}

fn unpack(pixel: &[u8; 4], destination: Destination) -> [u16; 3] {
    let word = u32::from_le_bytes(*pixel);
    let bits = if destination == Destination::Hdr {
        10
    } else {
        8
    };
    let mask = (1 << bits) - 1;
    assert_eq!(word >> (3 * bits), u32::MAX >> (3 * bits));
    [2, 1, 0].map(|channel| ((word >> (channel * bits)) & mask) as u16)
}

// Budget one binary16 ULP per intermediate store (including subnormals)
// plus relative headroom for transfer evaluation in binary32.
fn tolerance(value: f64, stores: u32) -> f64 {
    f64::from(stores) * (value.abs() * 0.0012 + 2f64.powi(-24))
}

fn compare_codes(
    destination: Destination,
    pos: [u32; 2],
    nits: [f64; 3],
    stores: u32,
    got: [u16; 3],
) {
    let ideal = destination.quantize(nits, pos, SEED);
    let mut low = ideal;
    let mut high = ideal;
    // Close to the gamut boundary, one ULP of a bright primary can
    // desaturate a near-black channel by several codes. Evaluate the
    // independent half-storage error box only when rounding matters.
    if got.into_iter().zip(ideal).any(|(a, b)| a.abs_diff(b) > 1) {
        for corner in 0..8 {
            let rgb = std::array::from_fn(|i| {
                let error = tolerance(nits[i] / 100.0, stores) * 100.0;
                if corner & (1 << i) == 0 {
                    if nits[i] < 0.0 {
                        nits[i] - error
                    } else {
                        (nits[i] - error).max(0.0)
                    }
                } else {
                    nits[i] + error
                }
            });
            let bound = destination.quantize(rgb, pos, SEED);
            for i in 0..3 {
                low[i] = low[i].min(bound[i]);
                high[i] = high[i].max(bound[i]);
            }
        }
    }
    for i in 0..3 {
        assert!(
            got[i] + 1 >= low[i] && got[i] <= high[i] + 1,
            "{destination:?} {pos:?} packed {got:?} vs {ideal:?} ({low:?}..{high:?})"
        );
    }
}

fn check(
    frame: &Frame,
    destination: Destination,
    [w, h]: [u32; 2],
    stores: u32,
    expected: impl Fn(u32, u32) -> Light,
) {
    let linear = frame.pixels().unwrap().unwrap();
    let packed = bytes(frame, destination);
    assert_eq!(linear.len(), (w * h) as usize);
    assert_eq!(packed.len(), linear.len());
    for (i, (rgba, pixel)) in linear.iter().zip(packed).enumerate() {
        let (x, y) = (i as u32 % w, i as u32 / w);
        let light = expected(x, y);
        let [r, g, b] = light.nits.map(|c| c / 100.0);
        let actual = rgba.map(|c| c.to_f64());
        for (got, want) in actual.into_iter().zip([r, g, b, 1.0 - light.transmittance]) {
            assert!(
                (got - want).abs() <= tolerance(want, stores),
                "{destination:?} ({x},{y}) linear {actual:?} vs {light:?}"
            );
        }
        // Isolate resolve from the already checked RGBA16F rounding. This
        // matters near the dark axis of saturated colors after gamut mapping.
        let [r, g, b, _] = actual;
        let want = destination.quantize([r, g, b].map(|v| v * 100.0), [x, y], SEED);
        let got = unpack(pixel, destination);
        compare_codes(destination, [x, y], light.nits, stores, got);
        assert!(
            got.into_iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 1),
            "{destination:?} ({x},{y}) packed {got:?} vs {want:?}, {actual:?}"
        );
    }
}

#[test]
#[ignore = "requires isolated validated Lavapipe"]
fn pq10_full_ramp_and_wide_gamut() {
    let mut gpu = renderer();
    let size = [1024, 2];
    let signal = |x, y| match y {
        0 => [x; 3],
        _ if x == 1020 => [1020, 1, 2],
        _ => [x, 1023 - x, x % 3 * 196],
    };
    let pixels: Vec<_> = (0..2048)
        .map(|i| ar30(signal(i % 1024, i / 1024), 0))
        .collect();
    let texture = upload(&gpu, Format::Xrgb2101010, size, &pixels);
    let mut draw = Draw::new(&texture, [0, 0]);
    draw.color = Color::PQ;
    let draws = [draw];
    let scene = plan(size, &draws);
    for destination in TARGETS {
        let frame = ready(gpu.resolve(scene, target(destination), SEED).unwrap());
        check(&frame, destination, size, 1, |x, y| {
            let rgb = signal(x, y).map(|v| f64::from(v) / 1023.0);
            Light::decode(Source::Pq, Alpha::Straight, rgb, 1.0)
        });
        if destination == Destination::Hdr {
            let hdr = bytes(&frame, destination);
            for (code, word) in hdr[..=769].iter().enumerate() {
                let pixel = unpack(word, destination);
                assert!(pixel.iter().all(|&v| v.abs_diff(code as u16) <= 1));
            }
            let dimmer = ready(
                gpu.resolve(scene, Target::hdr10(100, 2000).unwrap(), SEED)
                    .unwrap(),
            );
            assert_eq!(bytes(&dimmer, destination), hdr);
        }
    }
}

#[test]
#[ignore = "requires isolated validated Lavapipe"]
fn temperature_attenuates_mapped_display_light_once() {
    let mut gpu = renderer();
    // A midtone and a highlight above both knees distinguish attenuation
    // after mapping from changing exposure before the shoulder.
    let signals = [520, 1023];
    let pixels = signals.map(|v| ar30([v; 3], 3));
    let size = [2, 1];
    let texture = upload(&gpu, Format::Xrgb2101010, size, &pixels);
    let mut draw = Draw::new(&texture, [0, 0]);
    draw.color = Color::PQ;
    draw.opacity = 0.5;
    let draws = [draw];
    let scene = plan(size, &draws);
    for destination in TARGETS {
        let base = target(destination);
        let neutral = ready(gpu.resolve(scene, base, SEED).unwrap());
        check(&neutral, destination, size, 1, |x, _| {
            let code = f64::from(signals[x as usize]) / 1023.0;
            Light::decode(Source::Pq, Alpha::Straight, [code; 3], 0.5)
        });
        for kelvin in [3500, 6500, 10_000] {
            let temperature = Temperature::new(kelvin).unwrap();
            let output = base.with_temperature(temperature);
            let frame = ready(gpu.resolve(scene, output, SEED).unwrap());
            assert_eq!(frame.pixels().unwrap(), neutral.pixels().unwrap());
            let packed = bytes(&frame, destination);
            if destination == Destination::Capture || kelvin == 6500 {
                assert_eq!(packed, bytes(&neutral, destination));
                continue;
            }
            assert_ne!(packed, bytes(&neutral, destination));
            let gains = temperature.gains(base.kind()).map(f64::from);
            for (pixel, signal) in packed.iter().zip(signals) {
                let nits = pq_nits(f64::from(signal) / 1023.0) * 0.5;
                let [gray, ..] = destination.codes([nits; 3]);
                // Undo the oracle's transfer before applying each gain.
                // Both SDR patches stay on the nonlinear sRGB branch.
                let expected = gains.map(|gain| match destination {
                    Destination::Hdr => pq_code(pq_nits(gray / 1023.0) * gain),
                    Destination::Display => {
                        (gray + 255.0 * 0.055) * gain.powf(1.0 / 2.4) - 255.0 * 0.055
                    }
                    Destination::Capture => unreachable!(),
                });
                let got = unpack(pixel, destination);
                for (actual, ideal) in got.into_iter().zip(expected) {
                    assert!(
                        actual.abs_diff(ideal.round() as u16) <= 1,
                        "{destination:?} {kelvin} K {signal}: {got:?} vs {expected:?}"
                    );
                }
            }
        }
    }
}

#[test]
#[ignore = "requires isolated validated Lavapipe"]
fn in_gamut_dark_channels_survive_high_luminance() {
    let mut gpu = renderer();
    let signals = [[1020, 1, 2], [2, 1020, 1], [1, 2, 1020]];
    let pixels = signals.map(|rgb| ar30(rgb, 3));
    let texture = upload(&gpu, Format::Xrgb2101010, [3, 1], &pixels);
    let mut draw = Draw::new(&texture, [0, 0]);
    draw.color = Color::PQ;
    let hdr = Target::hdr10(203, 10_000).unwrap();
    let frame = ready(gpu.resolve(plan([3, 1], &[draw]), hdr, SEED).unwrap());
    let output = bytes(&frame, Destination::Hdr);
    assert_eq!(output.len(), 3);
    for (pixel, expected) in output.iter().zip(signals) {
        let got = unpack(pixel, Destination::Hdr);
        for (actual, code) in got.into_iter().zip(expected) {
            assert!(
                u32::from(actual).abs_diff(code) <= 1,
                "{got:?} vs {expected:?}"
            );
        }
    }
}

#[test]
#[ignore = "requires isolated validated Lavapipe"]
fn untagged_srgb_and_alpha_conventions() {
    let mut gpu = renderer();
    let pixels = [
        [0, 0, 255, 255],
        [0, 255, 0, 255],
        [255, 0, 0, 255],
        [10, 11, 12, 255],
        [64, 32, 96, 128],
        [128, 128, 128, 128],
        [255, 12, 34, 0],
    ];
    let size = [pixels.len() as u32, 1];
    let texture = upload(&gpu, Format::Argb8888, size, &pixels);
    for (alpha, representation) in [
        (Alpha::Encoded, None),
        (Alpha::Linear, Some(Representation::Linear)),
        (Alpha::Straight, Some(Representation::Straight)),
    ] {
        let mut draw = Draw::new(&texture, [0, 0]);
        if let Some(mode) = representation {
            draw.color = Color::SRGB.with_alpha(mode);
        }
        let draws = [draw];
        for destination in TARGETS {
            let frame = ready(
                gpu.resolve(plan(size, &draws), target(destination), SEED)
                    .unwrap(),
            );
            check(&frame, destination, size, 1, |x, _| {
                let [b, g, r, a] = pixels[x as usize].map(|v| f64::from(v) / 255.0);
                Light::decode(Source::Untagged, alpha, [r, g, b], a)
            });
        }
    }
}

#[test]
#[ignore = "requires isolated validated Lavapipe"]
fn encoded_pq_and_straight_pq_blend_in_light() {
    let mut gpu = renderer();
    let front = upload(
        &gpu,
        Format::Argb2101010,
        [1, 1],
        &[ar30([173, 222, 256], 1)],
    );
    let back = upload(
        &gpu,
        Format::Argb2101010,
        [1, 1],
        &[ar30([769, 594, 520], 2)],
    );
    let mut low = Draw::new(&back, [0, 0]);
    low.color = Color::PQ.with_alpha(Representation::Straight);
    let mut high = Draw::new(&front, [0, 0]);
    high.color = Color::PQ;
    let draws = [low, high];
    let light = |rgb: [u32; 3], a, mode| {
        Light::decode(Source::Pq, mode, rgb.map(|c| f64::from(c) / 1023.0), a)
    };
    let bottom = light([769, 594, 520], 2.0 / 3.0, Alpha::Straight);
    let top = light([173, 222, 256], 1.0 / 3.0, Alpha::Encoded);
    for destination in TARGETS {
        let frame = ready(
            gpu.resolve(plan([1, 1], &draws), target(destination), SEED)
                .unwrap(),
        );
        check(&frame, destination, [1, 1], 2, |_, _| top.over(bottom));
    }
}

#[test]
#[ignore = "requires isolated validated Lavapipe"]
fn exactly_half_white_over_black_and_one_dither() {
    let mut gpu = renderer();
    let size = [4, 4];
    let black = upload(&gpu, Format::Xrgb8888, size, &[[0; 4]; 16]);
    let white = upload(&gpu, Format::Xrgb8888, size, &[[255; 4]; 16]);
    let mut patch = Draw::new(&white, [0, 0]);
    patch.opacity = 0.5;
    let draws = [Draw::new(&black, [0, 0]), patch];
    let scene = plan(size, &draws);
    for destination in TARGETS {
        for seed in [SEED, SEED + 1] {
            let frame = ready(gpu.resolve(scene, target(destination), seed).unwrap());
            let linear = frame.pixels().unwrap().unwrap();
            let packed = bytes(&frame, destination);
            assert_eq!(linear.len(), 16);
            assert_eq!(packed.len(), 16);
            for (i, pixel) in packed.iter().enumerate() {
                let [r, g, b, alpha] = linear[i].map(|c| c.to_f64());
                assert_eq!(alpha, 1.0);
                let nits = [r, g, b].map(|v| v * 100.0);
                for channel in nits {
                    crate::close(channel, WHITE / 2.0, 0.1);
                }
                let pos = [i as u32 % 4, i as u32 / 4];
                assert_eq!(
                    unpack(pixel, destination),
                    destination.quantize(nits, pos, seed)
                );
            }
        }
    }
}
