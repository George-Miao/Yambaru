mod windows;

use std::thread;
use std::time::{Duration, Instant};

use yambaru_color::{Alpha, Color, Target as Output};
use yambaru_core::geometry::Zoom;
use yambaru_render::effects::{Panel, Privacy, Program};
use yambaru_render::{
    Draw, DrmNode, Error, Format, Frame, Layout, Plan, Renderer, Target, Texture, Transform,
};

fn renderer() -> Renderer {
    let driver = std::env::var("VK_DRIVER_FILES").expect("pin the Lavapipe ICD");
    assert!(driver.contains("lvp_icd") && !driver.contains(':'));
    let renderer = Renderer::new(None).unwrap();
    assert!(renderer.device_name().contains("llvmpipe"));
    renderer
}

fn plan<'a>(size: [u32; 2], draws: &'a [Draw<'a>]) -> Plan<'a> {
    Plan {
        target: Target {
            epoch: 1,
            output: 7,
            generation: 3,
            frame: 1,
            revision: 8,
        },
        size,
        deadline: Instant::now() + Duration::from_millis(16),
        draws,
        cursor: None,
        readback: true,
    }
}

fn wait(frame: &Frame) {
    let timeout = Instant::now() + Duration::from_secs(3);
    while !frame.is_ready().unwrap() {
        assert!(Instant::now() < timeout, "GPU timeout");
        thread::sleep(Duration::from_micros(100));
    }
}

fn solid(renderer: &Renderer, pixel: [u8; 4]) -> Texture {
    renderer
        .upload(
            Layout {
                size: [1, 1],
                offset: 0,
                stride: 4,
                format: Format::Argb8888,
            },
            &pixel,
        )
        .unwrap()
}

fn close(actual: [half::f16; 4], expected: [f32; 4]) {
    for (got, want) in actual.into_iter().zip(expected) {
        assert!(
            (got.to_f32() - want).abs() < 0.002,
            "{actual:?} != {expected:?}"
        );
    }
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn upload_blend_clip_and_cursor() {
    let mut renderer = renderer();
    let mut pool = vec![
        17, 17, 255, 0, 0, 0, 0, 0, 255, 0, 128, 128, 128, 0, 19, 19, 19, 19, 255, 0, 0, 0, 255,
        255, 255, 0, 0, 0, 0, 0,
    ];
    let background = renderer
        .upload(
            Layout {
                size: [3, 2],
                offset: 2,
                stride: 16,
                format: Format::Xrgb8888,
            },
            &pool,
        )
        .unwrap();
    pool.fill(0);
    let cursor = solid(&renderer, [64, 64, 64, 128]);
    let transparent = solid(&renderer, [255, 12, 34, 0]);
    let draws = [
        Draw::new(&background, [-1, 0]),
        Draw::new(&transparent, [0, 0]),
        Draw::new(&transparent, [i32::MAX, i32::MIN]),
    ];
    let mut plan = plan([3, 2], &draws);
    plan.cursor = Some(Draw::new(&cursor, [0, 1]));
    let frame = renderer.submit(plan).unwrap();
    assert_eq!(frame.timings.thread, thread::current().id());
    drop((cursor, transparent, background));
    wait(&frame);
    assert_eq!(renderer.retire().unwrap(), 1);
    assert_eq!(renderer.retire().unwrap(), 0);
    let pixels = frame.pixels().unwrap().unwrap();
    close(pixels[0], [1.27363, 0.14027, 0.03327, 1.0]);
    close(pixels[1], [0.4382, 0.4382, 0.4382, 1.0]);
    close(pixels[2], [0.0; 4]);
    let alpha = 128.0 / 255.0;
    let gray = 2.03 * ((1.0 - alpha) + alpha * 0.21404114);
    close(pixels[3], [gray, gray, gray, 1.0]);
    close(pixels[4], [0.0, 0.0, 0.0, 1.0]);
    close(pixels[5], [0.0; 4]);
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn rejects_stale_device_and_bad_inputs_without_poisoning_queue() {
    let mut first = renderer();
    let other = renderer();
    let impossible = DrmNode {
        major: u32::MAX,
        minor: 0,
    };
    assert!(matches!(
        Renderer::new(Some(impossible)),
        Err(Error::NoDevice)
    ));
    assert!(!first.matches_node(impossible).unwrap());
    assert!(!first.accepts(Format::Argb8888, u64::MAX));
    assert!(matches!(
        first.submit(plan([0, 1], &[])),
        Err(Error::InvalidLayout)
    ));
    let layout = Layout {
        size: [2, 3],
        offset: 2,
        stride: 8,
        format: Format::Argb8888,
    };
    assert!(matches!(
        first.upload(layout, &[0; 25]),
        Err(Error::InvalidLayout)
    ));
    let texture = solid(&first, [0, 0, 0, 255]);
    let foreign = solid(&other, [0, 0, 0, 255]);
    let draws = [Draw::new(&texture, [0, 0]), Draw::new(&foreign, [1, 0])];
    assert!(matches!(
        first.submit(plan([2, 1], &draws)),
        Err(Error::ForeignTexture)
    ));
    let frame = first.submit(plan([2, 1], &draws[..1])).unwrap();
    drop(first);
    assert!(frame.is_ready().unwrap());
    close(frame.pixels().unwrap().unwrap()[0], [0.0, 0.0, 0.0, 1.0]);
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn retained_frames_apply_backpressure_and_reuse_only_unpinned_storage() {
    let mut renderer = renderer();
    let mut frames = Vec::new();
    for i in 1..=32 {
        let texture = solid(&renderer, [0, 0, 0, i]);
        let draws = [Draw::new(&texture, [0, 0])];
        frames.push(renderer.submit(plan([1, 1], &draws)).unwrap());
    }
    assert!(matches!(
        renderer.submit(plan([1, 1], &[])),
        Err(Error::Busy)
    ));
    wait(frames.last().unwrap());
    frames.pop();
    let clear = renderer.submit(plan([1, 1], &[])).unwrap();
    wait(&clear);
    close(clear.pixels().unwrap().unwrap()[0], [0.0; 4]);
    for (index, frame) in frames.iter().enumerate() {
        close(
            frame.pixels().unwrap().unwrap()[0],
            [0.0, 0.0, 0.0, (index + 1) as f32 / 255.0],
        );
    }
}

fn check_sdr(frame: &Frame, expected: &[[u8; 3]]) {
    wait(frame);
    let bytes = frame.xrgb8888().unwrap().unwrap();
    assert_eq!(bytes.len(), expected.len() * 4);
    for (i, (got, want)) in bytes.as_chunks::<4>().0.iter().zip(expected).enumerate() {
        assert_eq!(got[3], 255);
        for channel in 0..3 {
            // The RGBA16F working image rounds the BT.2020 components before
            // conversion back to sRGB, most visible near saturated primaries.
            assert!(
                got[channel].abs_diff(want[channel]) <= 1,
                "pixel {i}: {got:?} != {want:?}"
            );
        }
    }
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn full_range_sdr_keeps_the_linear_image_and_copies_only_visible_bytes() {
    let mut renderer = renderer();
    let colors = [
        [0, 0, 0],
        [255, 255, 255],
        [10, 11, 12],
        [32, 128, 240],
        [255, 0, 0],
        [0, 255, 0],
        [0, 0, 255],
        [128, 128, 128],
    ];
    let mut pool = [42; 40];
    for (i, color) in colors.iter().enumerate() {
        let start = 4 + i / 4 * 20 + i % 4 * 4;
        pool[start..start + 3].copy_from_slice(color);
    }
    let texture = renderer
        .upload(
            Layout {
                size: [4, 2],
                offset: 4,
                stride: 20,
                format: Format::Xrgb8888,
            },
            &pool,
        )
        .unwrap();
    let draws = [Draw::new(&texture, [0, 0])];
    let frame = renderer.submit_sdr(plan([4, 2], &draws)).unwrap();
    check_sdr(&frame, &colors);
    close(frame.pixels().unwrap().unwrap()[1], [2.03, 2.03, 2.03, 1.0]);
    assert_eq!(renderer.retire().unwrap(), 1);
    let mut dst = [73; 80];
    for (stride, len) in [(15, 80), (64, 79)] {
        assert!(matches!(
            frame.copy_xrgb8888(&mut dst[..len], stride),
            Err(Error::InvalidLayout)
        ));
    }
    assert_eq!(dst, [73; 80]);
    drop(renderer);
    assert!(frame.copy_xrgb8888(&mut dst, 64).unwrap());
    let packed = frame.xrgb8888().unwrap().unwrap();
    assert_eq!(&dst[..16], &packed[..16]);
    assert_eq!(&dst[16..64], &[73; 48]);
    assert_eq!(&dst[64..], &packed[16..]);
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn copy_xrgb_preserves_every_channel_code_and_ignores_x() {
    let mut renderer = renderer();
    let layout = Layout {
        size: [16, 17],
        offset: 3,
        stride: 72,
        format: Format::Xrgb8888,
    };
    let mut pool = [37; 3 + 16 * 72 + 64];
    let mut expected = [[0; 4]; 16 * 17];
    for (i, pixel) in expected.iter_mut().enumerate() {
        // Each channel spans all codes independently. Finish with a neutral
        // ramp through the SDR shoulder, including full white.
        let [b, g, r] = if i < 256 {
            let v = i as u8;
            [v, !v, v.rotate_left(3)]
        } else {
            [(i - 16) as u8; 3]
        };
        let start = 3 + i / 16 * 72 + i % 16 * 4;
        pool[start..start + 4].copy_from_slice(&[b, g, r, (i as u8).wrapping_mul(73)]);
        *pixel = [b, g, r, 255];
    }
    let texture = renderer.upload(layout, &pool).unwrap();
    let request = plan(layout.size, &[]);
    let frame = renderer
        .copy_xrgb(
            request.target,
            request.deadline,
            &texture,
            Default::default(),
        )
        .unwrap();
    drop(texture);
    assert_eq!(frame.target, request.target);
    assert_eq!(frame.deadline, request.deadline);
    assert_eq!(frame.size(), layout.size);
    assert_eq!(frame.repaint(), [0, 0, 16, 17]);
    wait(&frame);
    assert_eq!(renderer.retire().unwrap(), 1);
    assert_eq!(renderer.retire().unwrap(), 0);
    assert!(frame.pixels().unwrap().is_none());
    assert!(frame.xrgb2101010().unwrap().is_none());
    assert_eq!(frame.xrgb8888().unwrap().unwrap(), expected.as_flattened());

    let mut dst = [91; 80 * 17];
    assert!(frame.copy_xrgb8888(&mut dst, 80).unwrap());
    for (row, pixels) in dst
        .as_chunks::<80>()
        .0
        .iter()
        .zip(expected.as_chunks::<16>().0)
    {
        assert_eq!(&row[..64], pixels.as_flattened());
        assert_eq!(&row[64..], &[91; 16]);
    }
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn copy_xrgb_magnifies_exact_codes_through_the_last_texel() {
    let mut renderer = renderer();
    let layout = Layout {
        size: [31, 33],
        offset: 0,
        stride: 31 * 4,
        format: Format::Xrgb8888,
    };
    // At 2× with both pans odd, the first visible row and column appear
    // only once. The visible 16×17 texels include every code and white.
    let mut pixels = [[0; 4]; 31 * 33];
    for code in 0..=u8::MAX {
        let i = usize::from(code);
        pixels[(16 + i / 16) * 31 + 15 + i % 16] = [code, !code, code.rotate_left(3), 0];
    }
    pixels[32 * 31 + 30] = [255, 255, 255, 0];
    let texture = renderer.upload(layout, pixels.as_flattened()).unwrap();
    let request = plan(layout.size, &[]);
    let double = Zoom::default().increased();
    let outside = double.view([32, 33], [32., 33.]).unwrap();
    assert!(matches!(
        renderer.copy_xrgb(request.target, request.deadline, &texture, outside),
        Err(Error::InvalidLayout)
    ));
    let view = double.view(layout.size, [31., 33.]).unwrap();
    let frame = renderer
        .copy_xrgb(request.target, request.deadline, &texture, view)
        .unwrap();
    wait(&frame);
    let packed = frame.xrgb8888().unwrap().unwrap();
    assert_eq!(packed.len(), pixels.len() * 4);
    for (i, pixel) in packed.as_chunks::<4>().0.iter().enumerate() {
        let x = (i % 31 + 31) / 2;
        let y = (i / 31 + 33) / 2;
        let [b, g, r, _] = pixels[y * 31 + x];
        assert_eq!(*pixel, [b, g, r, 255], "pixel {i} from ({x}, {y})");
    }
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn copy_xrgb_does_not_publish_stale_linear_history_between_sdr_frames() {
    let mut renderer = renderer();
    let mut request = plan([1, 1], &[]);
    request.readback = false;
    let before = renderer.submit_sdr(request).unwrap();
    check_sdr(&before, &[[0; 3]]);
    assert!(before.history().is_some());
    drop(before);

    let texture = renderer
        .upload(
            Layout {
                size: request.size,
                offset: 0,
                stride: 4,
                format: Format::Xrgb8888,
            },
            &[17, 31, 251, 0],
        )
        .unwrap();
    request.target.frame += 1;
    let copy = renderer
        .copy_xrgb(
            request.target,
            request.deadline,
            &texture,
            Default::default(),
        )
        .unwrap();
    wait(&copy);
    assert!(copy.history().is_none());
    assert_eq!(copy.xrgb8888().unwrap().unwrap(), &[17, 31, 251, 255]);
    drop(copy);

    let red = solid(&renderer, [0, 0, 255, 255]);
    let draws = [Draw::new(&red, [0, 0])];
    request.target.frame += 1;
    request.draws = &draws;
    let after = renderer.submit_sdr(request).unwrap();
    check_sdr(&after, &[[0, 0, 255]]);
    assert!(after.history().is_some());
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn copy_xrgb_never_recycles_a_pinned_packed_image() {
    let mut renderer = renderer();
    let layout = Layout {
        size: [1, 1],
        offset: 0,
        stride: 4,
        format: Format::Xrgb8888,
    };
    let submit = |renderer: &mut Renderer, code| {
        let texture = renderer.upload(layout, &[code, 8, 5, 0]).unwrap();
        let mut request = plan(layout.size, &[]);
        request.target.frame = u64::from(code);
        renderer.copy_xrgb(
            request.target,
            request.deadline,
            &texture,
            Default::default(),
        )
    };
    let mut frames = (1..=32)
        .map(|code| submit(&mut renderer, code).unwrap())
        .collect::<Vec<_>>();
    wait(frames.last().unwrap());
    assert!(matches!(submit(&mut renderer, 33), Err(Error::Busy)));
    drop(frames.pop());
    let replacement = submit(&mut renderer, 34).unwrap();
    wait(&replacement);
    assert_eq!(replacement.xrgb8888().unwrap().unwrap(), [34, 8, 5, 255]);
    for (code, frame) in (1..).zip(frames) {
        assert_eq!(frame.xrgb8888().unwrap().unwrap(), [code, 8, 5, 255]);
    }
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn copy_xrgb_rejects_foreign_alpha_and_ten_bit_textures() {
    let mut first = renderer();
    let other = renderer();
    let layout = Layout {
        size: [1, 1],
        offset: 0,
        stride: 4,
        format: Format::Xrgb8888,
    };
    let request = plan(layout.size, &[]);
    let foreign = other.upload(layout, &[255; 4]).unwrap();
    assert!(matches!(
        first.copy_xrgb(
            request.target,
            request.deadline,
            &foreign,
            Default::default()
        ),
        Err(Error::ForeignTexture)
    ));
    for format in [Format::Argb8888, Format::Argb2101010, Format::Xrgb2101010] {
        let texture = first
            .upload(Layout { format, ..layout }, &[255; 4])
            .unwrap();
        assert!(matches!(
            first.copy_xrgb(
                request.target,
                request.deadline,
                &texture,
                Default::default()
            ),
            Err(Error::UnsupportedFormat)
        ));
    }
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn encoded_alpha_and_opacity_blend_in_linear_light_over_blue_or_black() {
    let mut renderer = renderer();
    let blue = solid(&renderer, [255, 0, 0, 255]);
    let red = solid(&renderer, [0, 0, 128, 128]);
    let gray = solid(&renderer, [64, 64, 64, 128]);
    let clear = solid(&renderer, [0, 255, 255, 0]);
    let draws = [
        Draw::new(&blue, [0, 0]),
        Draw {
            size: [2, 1],
            opacity: 0.5,
            ..Draw::new(&red, [0, 0])
        },
        Draw {
            opacity: 0.5,
            ..Draw::new(&gray, [2, 0])
        },
        Draw {
            size: [4, 1],
            ..Draw::new(&clear, [0, 0])
        },
    ];
    let frame = renderer.submit_sdr(plan([4, 1], &draws)).unwrap();
    // Red contributes 64/255 linear light. Straight gray is encoded 0.5,
    // hence 0.21404 linear before the same alpha multiplier.
    check_sdr(&frame, &[[224, 0, 137], [0, 0, 137], [66; 3], [0; 3]]);
    let pixels = frame.pixels().unwrap().unwrap();
    let alpha = 64.0 / 255.0;
    let channel = 2.03 * 0.21404114 * alpha;
    close(pixels[2], [channel, channel, channel, alpha]);
    close(pixels[3], [0.0; 4]);
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn fractional_crop_scaled_offscreen_keeps_sample_phase_and_cursor_on_top() {
    let mut renderer = renderer();
    let r = [0, 0, 255];
    let g = [0, 255, 0];
    let b = [255, 0, 0];
    let m = [255, 0, 255];
    let mut pool = Vec::new();
    for color in [[13; 3], r, g, [13; 3], [13; 3], b, m, [13; 3]] {
        pool.extend(color);
        pool.push(255);
    }
    let texture = renderer
        .upload(
            Layout {
                size: [4, 2],
                offset: 0,
                stride: 16,
                format: Format::Argb8888,
            },
            &pool,
        )
        .unwrap();
    let cursor = solid(&renderer, [255; 4]);
    let draws = [Draw {
        source: [0.75, 0.0, 2.5, 2.0],
        size: [4, 4],
        ..Draw::new(&texture, [-1, -1])
    }];
    let mut plan = plan([3, 3], &draws);
    plan.readback = false;
    plan.cursor = Some(Draw::new(&cursor, [2, 0]));
    let frame = renderer.submit_sdr(plan).unwrap();
    check_sdr(&frame, &[r, g, [255; 3], b, m, m, b, m, m]);
    assert!(frame.pixels().unwrap().is_none());
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn inverse_buffer_transforms_preserve_non_square_row_order() {
    use Transform::*;
    let mut renderer = renderer();
    let colors = [20, 50, 80, 110, 140, 170];
    let pool = colors.map(|value| [value, value, value, 255]);
    let texture = renderer
        .upload(
            Layout {
                size: [3, 2],
                offset: 0,
                stride: 12,
                format: Format::Argb8888,
            },
            pool.as_flattened(),
        )
        .unwrap();
    for (transform, size, indices) in [
        (Normal, [3, 2], [0, 1, 2, 3, 4, 5]),
        (Rotate90, [2, 3], [3, 0, 4, 1, 5, 2]),
        (Rotate180, [3, 2], [5, 4, 3, 2, 1, 0]),
        (Rotate270, [2, 3], [2, 5, 1, 4, 0, 3]),
        (Flipped, [3, 2], [2, 1, 0, 5, 4, 3]),
        (Flipped90, [2, 3], [0, 3, 1, 4, 2, 5]),
        (Flipped180, [3, 2], [3, 4, 5, 0, 1, 2]),
        (Flipped270, [2, 3], [5, 2, 4, 1, 3, 0]),
    ] {
        let draws = [Draw {
            size,
            transform,
            ..Draw::new(&texture, [0, 0])
        }];
        let frame = renderer.submit_sdr(plan(size, &draws)).unwrap();
        check_sdr(&frame, &indices.map(|i| [colors[i]; 3]));
    }
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn rejects_invalid_crops_and_opacity_before_recording() {
    let mut renderer = renderer();
    let texture = solid(&renderer, [255; 4]);
    let draw = Draw::new(&texture, [0, 0]);
    for bad in [
        Draw {
            size: [0, 1],
            ..draw
        },
        Draw {
            source: [0.0, 0.0, 1.0, 1.1],
            ..draw
        },
        Draw {
            source: [0.0, f32::NAN, 1.0, 1.0],
            ..draw
        },
        Draw {
            opacity: f32::NAN,
            ..draw
        },
        Draw {
            opacity: 1.1,
            ..draw
        },
    ] {
        assert!(matches!(
            renderer.submit_sdr(plan([1, 1], &[bad])),
            Err(Error::InvalidLayout)
        ));
    }
    let frame = renderer.submit_sdr(plan([1, 1], &[draw])).unwrap();
    check_sdr(&frame, &[[255; 3]]);
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn absolute_pq_and_relative_white_resolve_independently_without_repacking() {
    let mut renderer = renderer();
    assert!(renderer.supports_hdr());
    assert!(renderer.supports_shm(Format::Xrgb2101010));
    // B low, R high. The producer leaves the X bits clear.
    let word = 520_u32 | (594 << 10) | (769 << 20);
    let pq = renderer
        .upload(
            Layout {
                size: [1, 1],
                format: Format::Xrgb2101010,
                stride: 4,
                offset: 0,
            },
            &word.to_le_bytes(),
        )
        .unwrap();
    let white = solid(&renderer, [255; 4]);
    let draws = [
        Draw {
            color: Color::PQ,
            ..Draw::new(&pq, [0, 0])
        },
        Draw::new(&white, [1, 0]),
        Draw {
            opacity: 0.5,
            ..Draw::new(&white, [0, 1])
        },
    ];
    let scene = plan([2, 2], &draws);
    let hdr = Output::hdr10(203, 2000).unwrap();
    let frame = renderer.resolve(scene, hdr, 45).unwrap();
    let capture = renderer.resolve(scene, Output::CAPTURE, 45).unwrap();
    let dimmed = renderer
        .resolve(scene, Output::hdr10(100, 2000).unwrap(), 45)
        .unwrap();
    wait(&dimmed);
    let pixels = frame.pixels().unwrap().unwrap();
    let lower = dimmed.pixels().unwrap().unwrap();
    assert!((pixels[0][0].to_f32() - 10.0).abs() < 0.06);
    assert!((pixels[0][1].to_f32() - 2.03).abs() < 0.02);
    assert!((pixels[0][2].to_f32() - 1.0).abs() < 0.01);
    assert_eq!(pixels[0], lower[0]);
    close(lower[1], [1.0; 4]);
    close(pixels[1], [2.03, 2.03, 2.03, 1.0]);
    close(pixels[2], [1.015, 1.015, 1.015, 0.5]);
    assert_eq!(pixels, capture.pixels().unwrap().unwrap());
    let packed = frame.xrgb2101010().unwrap().unwrap();
    let actual = u32::from_le_bytes(packed[..4].try_into().unwrap());
    assert_eq!(actual >> 30, 3);
    for shift in [0, 10, 20] {
        assert!(((actual >> shift) & 1023).abs_diff((word >> shift) & 1023) <= 1);
    }
    assert!(frame.xrgb8888().unwrap().is_none());
    assert!(capture.xrgb2101010().unwrap().is_none());
    assert!((243..=246).contains(&capture.xrgb8888().unwrap().unwrap()[4]));
    let mut dst = [42; 20];
    assert!(frame.copy_xrgb8888(&mut dst, 12).is_err());
    assert!(frame.copy_xrgb2101010(&mut dst, 12).unwrap());
    assert_eq!(&dst[..8], &packed[..8]);
    assert_eq!(&dst[8..12], &[42; 4]);
    assert_eq!(&dst[12..], &packed[8..]);
    let repeat = renderer.resolve(scene, hdr, 45).unwrap();
    wait(&repeat);
    assert_eq!(packed, repeat.xrgb2101010().unwrap().unwrap());
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn alpha_representation_is_per_draw_not_per_texture() {
    let mut renderer = renderer();
    let gray = solid(&renderer, [128; 4]);
    let zero = solid(&renderer, [255, 255, 255, 0]);
    let modes = [Alpha::Encoded, Alpha::Linear, Alpha::Straight];
    let draws: [_; 6] = std::array::from_fn(|i| Draw {
        color: Color::SRGB.with_alpha(modes[i % 3]),
        ..Draw::new(if i < 3 { &gray } else { &zero }, [i as i32, 0])
    });
    let frame = renderer.submit(plan([6, 1], &draws)).unwrap();
    wait(&frame);
    let pixels = frame.pixels().unwrap().unwrap();
    let alpha = 128.0 / 255.0;
    for (pixel, light) in pixels.iter().zip([2.03 * alpha, 0.4382, 0.4382 * alpha]) {
        close(*pixel, [light, light, light, alpha]);
    }
    for pixel in &pixels[3..] {
        close(*pixel, [0.0; 4]);
    }
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn black_replacements_precede_blur_and_overlay_cursors_follow_it() {
    let other = renderer();
    let mut renderer = renderer();
    let white = solid(&renderer, [255; 4]);
    let black = solid(&renderer, [0, 0, 0, 255]);
    // A foreign texture would fail validation on a display. Not even
    // preflight may consult its source when a private ancestor denies it.
    let foreign = solid(&other, [79, 22, 243, 255]);
    let panel = Panel {
        origin: [-1, 0],
        size: [7, 3],
        seconds: 0.,
        progress: 0.,
    };
    let mut draws = [
        Draw {
            size: [7, 3],
            ..Draw::new(&white, [0, 0])
        },
        Draw {
            size: [2, 3],
            ..Draw::new(&black, [0, 0])
        },
        Draw {
            size: [2, 3],
            ..Draw::new(&black, [2, 0])
        },
        Draw {
            overlay: true,
            ..Draw::new(&white, [3, 1])
        },
    ];
    let mut cursor = Draw::new(&black, [4, 1]);
    let reference = renderer
        .panel(
            Plan {
                cursor: Some(cursor),
                ..plan([7, 3], &draws)
            },
            Output::CAPTURE,
            3,
            panel,
        )
        .unwrap();
    draws[1].texture = &foreign;
    draws[1].privacy.private = true;
    draws[1].opacity = 0.;
    draws[2].texture = &foreign;
    draws[2].privacy.parent = Some(1);
    cursor.texture = &foreign;
    cursor.privacy.parent = Some(2);
    let scene = Plan {
        cursor: Some(cursor),
        ..plan([7, 3], &draws)
    };
    assert!(renderer.panel(scene, Output::SDR, 3, panel).is_err());
    let private = renderer.panel(scene, Output::CAPTURE, 3, panel).unwrap();
    let plain = renderer.resolve(scene, Output::CAPTURE, 3).unwrap();
    wait(&plain);
    for x in [0, 1, 2, 3, 11] {
        close(plain.pixels().unwrap().unwrap()[x], [0., 0., 0., 1.]);
    }
    let pixels = private.pixels().unwrap().unwrap();
    assert_eq!(pixels, reference.pixels().unwrap().unwrap());
    assert_eq!(private.xrgb8888().unwrap(), reference.xrgb8888().unwrap());
    // Panel edge at x=6 and the two overlays must remain unfiltered.
    for x in [6, 10] {
        close(pixels[x], [2.03, 2.03, 2.03, 1.]);
    }
    close(pixels[11], [0., 0., 0., 1.]);
    // x=2 has one lit neighbor at reduced resolution.
    close(pixels[2], [0.47096, 0.50344, 0.5684, 1.]);
    draws[3].overlay = false;
    draws[0].overlay = true;
    assert!(matches!(
        renderer.panel(plan([7, 3], &draws), Output::CAPTURE, 3, panel),
        Err(Error::InvalidLayout)
    ));
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn replacement_and_capture_preserve_in_flight_display_and_reject_invalid_panels() {
    let mut renderer = renderer();
    let white = solid(&renderer, [255; 4]);
    let draws = [Draw {
        privacy: Privacy {
            private: true,
            parent: None,
        },
        ..Draw::new(&white, [0, 0])
    }];
    let scene = plan([1, 1], &draws);
    let hdr = Output::hdr10(203, 1000).unwrap();
    let panel = Panel {
        origin: [0, 0],
        size: [1; 2],
        seconds: 0.,
        progress: 0.,
    };
    renderer.install(&Program::bundled().unwrap()).unwrap();
    let first = renderer.panel(scene, hdr, 13, panel).unwrap();
    let capture = renderer.panel(scene, Output::CAPTURE, 13, panel).unwrap();
    assert!(matches!(
        renderer.panel(
            scene,
            hdr,
            13,
            Panel {
                seconds: f32::NAN,
                ..panel
            }
        ),
        Err(Error::InvalidLayout)
    ));
    renderer.install(&Program::bundled().unwrap()).unwrap();
    let second = renderer.panel(scene, hdr, 13, panel).unwrap();
    wait(&second);
    assert_eq!(first.xrgb2101010().unwrap(), second.xrgb2101010().unwrap());
    assert_eq!(first.pixels().unwrap(), second.pixels().unwrap());
    close(
        first.pixels().unwrap().unwrap()[0],
        [1.68896, 1.72144, 1.7864, 1.],
    );
    close(
        capture.pixels().unwrap().unwrap()[0],
        [0.06496, 0.09744, 0.1624, 1.],
    );
}

fn report(label: &str, mut samples: Vec<Duration>) {
    samples.sort_unstable();
    let percentile = |pct: usize| samples[(samples.len() * pct).div_ceil(100) - 1];
    eprintln!("{label}: p50={:?} p99={:?}", percentile(50), percentile(99));
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn gpu_times_distinguish_packed_transfer_from_linear_readback() {
    let mut renderer = renderer();
    let plan = plan([32, 16], &[]);
    let linear = renderer.submit(plan).unwrap();
    let packed = renderer.submit_sdr(plan).unwrap();
    wait(&packed);
    let (total, readback) = packed.gpu_times().unwrap().unwrap();
    assert!(readback.unwrap() <= total);
    assert_eq!(packed.gpu_time().unwrap(), Some(total));
    assert_eq!(linear.gpu_times().unwrap().unwrap().1, None);
    assert!(linear.pixels().unwrap().is_some());
    assert!(packed.pixels().unwrap().is_some());
    assert!(packed.xrgb8888().unwrap().is_some());
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn offscreen_baseline() {
    baseline(Renderer::submit);
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn sdr_baseline() {
    baseline(Renderer::submit_sdr);
}

fn baseline(submit: fn(&mut Renderer, Plan<'_>) -> Result<Frame, Error>) {
    let mut renderer = renderer();
    let layout = Layout {
        size: [64, 64],
        offset: 0,
        stride: 256,
        format: Format::Xrgb8888,
    };
    let texture = renderer.upload(layout, &[127; 64 * 64 * 4]).unwrap();
    let draws = [Draw::new(&texture, [0, 0]), Draw::new(&texture, [32, 32])];
    let mut plan = plan([96, 96], &draws);
    plan.readback = false;
    let mut timings = Vec::new();
    let mut elapsed = Vec::new();
    let mut pending = 0;
    let mut gpu = Vec::new();
    let mut missed = 0;
    for i in 0..=128 {
        plan.target.frame = i;
        let start = Instant::now();
        plan.deadline = start + Duration::from_millis(16);
        let frame = submit(&mut renderer, plan).unwrap();
        let total = start.elapsed();
        // Lavapipe's sync-file export blocks on device idle; leave that path
        // to hardware and poll the nonblocking completion fence on software.
        assert!(frame.sync_file().is_none());
        if i > 0 {
            elapsed.push(total);
            pending += usize::from(!frame.is_ready().unwrap());
        }
        wait(&frame);
        assert_eq!(frame.target, plan.target);
        if i == 0 {
            eprintln!(
                "{}: DMA-BUF linear RGB advertised={}, sync_file={}",
                renderer.device_name(),
                renderer.accepts(Format::Xrgb8888, 0),
                frame.sync_file().is_some()
            );
            continue;
        }
        timings.push(frame.timings);
        missed += usize::from(Instant::now() > frame.deadline);
        gpu.push(frame.gpu_time().unwrap().unwrap());
    }
    eprintln!("output 7, 128 warm frames, 96x96, two draws, completion observed >16ms: {missed}");
    eprintln!("pending on first poll: {pending}/128");
    report("end-to-end submit", elapsed);
    report("prepare", timings.iter().map(|t| t.prepare).collect());
    report("record", timings.iter().map(|t| t.record).collect());
    report("submit", timings.iter().map(|t| t.submit).collect());
    report("GPU", gpu);
}
