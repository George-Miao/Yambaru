use std::thread;
use std::time::{Duration, Instant};

use yambaru_render::{
    Draw, DrmNode, Error, Format, Frame, Layout, Plan, Renderer, Target, Texture,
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
        Draw {
            texture: &background,
            origin: [-1, 0],
        },
        Draw {
            texture: &transparent,
            origin: [0, 0],
        },
        Draw {
            texture: &transparent,
            origin: [i32::MAX, i32::MIN],
        },
    ];
    let mut plan = plan([3, 2], &draws);
    plan.cursor = Some(Draw {
        texture: &cursor,
        origin: [0, 1],
    });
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
    let draws = [
        Draw {
            texture: &texture,
            origin: [0, 0],
        },
        Draw {
            texture: &foreign,
            origin: [1, 0],
        },
    ];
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
        let draws = [Draw {
            texture: &texture,
            origin: [0, 0],
        }];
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

fn report(label: &str, mut samples: Vec<Duration>) {
    samples.sort_unstable();
    let percentile = |pct: usize| samples[(samples.len() * pct).div_ceil(100) - 1];
    eprintln!("{label}: p50={:?} p99={:?}", percentile(50), percentile(99));
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn offscreen_baseline() {
    let mut renderer = renderer();
    let layout = Layout {
        size: [64, 64],
        offset: 0,
        stride: 256,
        format: Format::Xrgb8888,
    };
    let texture = renderer.upload(layout, &[127; 64 * 64 * 4]).unwrap();
    let draws = [
        Draw {
            texture: &texture,
            origin: [0, 0],
        },
        Draw {
            texture: &texture,
            origin: [32, 32],
        },
    ];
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
        let frame = renderer.submit(plan).unwrap();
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
