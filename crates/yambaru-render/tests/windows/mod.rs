mod calibration;
mod magnification;
mod page;

use std::fs::{self, File};
use std::io::Write;
use std::time::Instant;

use yambaru_color::style::Style;
use yambaru_render::effects::{Animation, Event, WindowProgram};
use yambaru_render::{Damage, Window, WindowScene};

use super::{
    Draw, Error, Output, Panel, Plan, Privacy, Texture, Zoom, close, plan, renderer, solid, wait,
};

fn fill(texture: &Texture, size: [u32; 2]) -> Draw<'_> {
    Draw {
        size,
        ..Draw::new(texture, [0; 2])
    }
}

fn event(event: Event) -> Animation {
    Animation {
        event,
        progress: 0.625,
        seconds: 0.25,
        extent: [8., 4.],
        scale: 1.5,
    }
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn windows_isolate_subtrees_before_opacity_and_clipped_shadow() {
    let mut r = renderer();
    let white = solid(&r, [255; 4]);
    let dark = solid(&r, [0, 0, 0, 128]);
    assert!(white.is_owned());
    let size = [24, 14];
    let draws = [fill(&white, size), fill(&dark, size), fill(&white, size)];
    let window = Window {
        bounds: [5., 4., 17., 10.],
        opacity: 0.5,
        scale: 1.5,
        animation: Some(event(Event::Resize)),
        style: Style {
            radius: 2,
            ring: 0,
            shadow: 2,
            shadow_alpha: 255,
            ..Style::default()
        },
        ..Window::plain(0, 2, [3., 0., 20., 14.])
    };
    let second = Window {
        bounds: [20., 4., 22., 10.],
        opacity: 0.25,
        ..Window::plain(2, 1, [20., 5., 23., 9.])
    };
    let frame = r
        .windows(
            plan(size, &draws),
            Output::SDR,
            0,
            WindowScene {
                windows: &[window, second],
                ..Default::default()
            },
        )
        .unwrap();
    drop((white, dark));
    wait(&frame);
    let p = frame.pixels().unwrap().unwrap();
    // Premultiplied black child over opaque white. Moving opacity onto each
    // draw would instead leave a brighter root and a non-half alpha.
    let v = 0.5 * 2.03 * (127. / 255.);
    close(p[6 * 24 + 10], [v, v, v, 0.5]);
    close(p[6 * 24 + 2], [0.; 4]);
    // The capsule corner is centered on (8,7), not the sample's row.
    let distance = 4.5_f32.hypot(0.5) - 3.;
    let shadow = 0.5 * (1. - distance / 3.).powi(2);
    close(p[6 * 24 + 3], [0., 0., 0., shadow]);
    close(p[6 * 24 + 20], [0.5075, 0.5075, 0.5075, 0.25]);
    close(p[4 * 24 + 20], [0.; 4]);
    close(p[6 * 24 + 22], [0.; 4]);
    assert!(frame.history().is_none());
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn windows_redact_closing_ancestor_before_backdrop_and_cursor() {
    let mut r = renderer();
    let other = renderer();
    let private = solid(&other, [255; 4]);
    let white = solid(&r, [255; 4]);
    let path = std::env::temp_dir().join(format!("yambaru-{}-backdrop.wgsl", std::process::id()));
    File::create_new(&path).unwrap().write_all(
        b"fn window(p:vec4f,bg:vec4f,uv:vec2f,e:u32,t:f32,s:f32,n:vec2f,k:f32,w:f32)->vec3f{return vec3f(bg.r,uv.x,f32(e));}"
    ).unwrap();
    let program = WindowProgram::load(&path);
    fs::remove_file(path).unwrap();
    r.install_effects(None, Some(&program.unwrap())).unwrap();
    let size = [20, 8];
    let mut child = Draw::new(&private, [0, 0]);
    child.privacy = Privacy {
        private: false,
        parent: Some(1),
    };
    let draws = [
        fill(&white, size),
        fill(&private, size),
        fill(&white, size),
        child,
    ];
    let windows = [
        Window {
            scale: 1.5,
            animation: Some(event(Event::Close)),
            opacity: 0.,
            bounds: [1., 0., 11., 7.],
            ..Window::plain(1, 1, [3., 0., 15., 8.])
        },
        Window {
            scale: 1.5,
            animation: Some(event(Event::Resize)),
            ..Window::plain(2, 1, [2., 0., 14., 6.])
        },
    ];
    let cursor = Draw {
        origin: [19, 7],
        privacy: Privacy {
            parent: Some(3),
            private: false,
        },
        ..child
    };
    let plan = Plan {
        cursor: Some(cursor),
        ..plan(size, &draws)
    };
    let scene = WindowScene {
        windows: &windows,
        ..Default::default()
    };
    assert!(matches!(
        r.windows(plan, Output::SDR, 0, scene),
        Err(Error::ForeignTexture)
    ));
    // No protected sample or descriptor should even reach device checking.
    let f = r.windows(plan, Output::CAPTURE, 0, scene).unwrap();
    wait(&f);
    let p = f.pixels().unwrap().unwrap();
    close(p[0], [0., 0., 0., 1.]);
    close(p[159], [0., 0., 0., 1.]);
    close(p[4], [0., 2.5 / 12., 2., 1.]);
    close(p[2], [2.03, 0.5 / 12., 2., 1.]);
    close(p[6 * 20 + 3], [0., 0., 0., 1.]);
    close(p[6 * 20 + 2], [2.03, 2.03, 2.03, 1.]);

    let mirror = r.mirror(plan, Output::SDR, 0, scene).unwrap();
    wait(&mirror);
    let public = mirror.pixels().unwrap().unwrap();
    // Same permitted backdrop and ancestry, but no cursor on the mirror.
    assert_eq!(&public[..159], &p[..159]);
    close(public[159], [2.03, 2.03, 2.03, 1.]);
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn windows_pin_history_and_repaint_glass_footprint_only_on_matching_target() {
    let mut r = renderer();
    let white = solid(&r, [255; 4]);
    let black = solid(&r, [0, 0, 0, 255]);
    let size = [39, 21];
    let base = [fill(&white, size)];
    let panel = Panel {
        origin: [10, 7],
        size: [4, 5],
        seconds: 0.5,
        progress: 0.75,
    };
    let original = r
        .windows(
            Plan {
                readback: false,
                ..plan(size, &base)
            },
            Output::SDR,
            7,
            WindowScene {
                panel: Some(panel),
                ..Default::default()
            },
        )
        .unwrap();
    let history = original.history().unwrap();
    let old = original.image();
    drop(original);
    let draws = [fill(&white, size), fill(&black, size)];
    let w = Window {
        opacity: 0.7,
        animation: Some(event(Event::Open)),
        scale: 1.5,
        ..Window::plain(1, 1, [8., 8., 11., 11.])
    };
    let scene = WindowScene {
        windows: &[w],
        panel: Some(panel),
        damage: Some(Damage {
            previous: &history,
            rect: [8, 8, 11, 11],
        }),
        ..Default::default()
    };
    let plan = plan(size, &draws);
    let update = r.windows(plan, Output::SDR, 7, scene).unwrap();
    assert_ne!(update.image(), old);
    assert_eq!(update.repaint(), [7, 4, 17, 15]);
    let full = r
        .windows(
            plan,
            Output::SDR,
            7,
            WindowScene {
                damage: None,
                ..scene
            },
        )
        .unwrap();
    let mut next = plan;
    next.target.generation += 1;
    let stale = r.windows(next, Output::SDR, 7, scene).unwrap();
    let hdr = r
        .windows(plan, Output::hdr10(180, 1000).unwrap(), 7, scene)
        .unwrap();
    let capture = r
        .windows(
            Plan {
                readback: false,
                ..plan
            },
            Output::CAPTURE,
            7,
            scene,
        )
        .unwrap();
    assert!(capture.history().is_none());
    for frame in [&hdr, &capture, &stale] {
        assert_eq!(frame.repaint(), [0, 0, 39, 21]);
    }
    drop(history);
    wait(&capture);
    assert_eq!(
        full.pixels().unwrap().unwrap(),
        update.pixels().unwrap().unwrap()
    );
    assert_eq!(
        full.xrgb8888().unwrap().unwrap(),
        update.xrgb8888().unwrap().unwrap()
    );
    assert!(hdr.xrgb2101010().unwrap().is_some());
    r.retire().unwrap();
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn windows_motion_outlives_slot_pool_without_history_chains() {
    let mut r = renderer();
    let white = solid(&r, [255; 4]);
    let size = [96; 2];
    let draws = [fill(&white, size)];
    let mut frame_plan = plan(size, &draws);
    frame_plan.readback = false;
    let mut history = None;
    let mut cpu = Vec::new();
    let mut gpu = Vec::new();
    for tick in 0..=40 {
        let x = 20. + (tick % 2) as f32;
        let w = Window {
            bounds: [x, 20., x + 36., 38.],
            scale: 1.5,
            style: Style::default(),
            animation: Some(Animation {
                extent: [24., 12.],
                progress: tick as f32 / 40.,
                ..event(Event::Resize)
            }),
            ..Window::plain(0, 1, [0., 0., 96., 96.])
        };
        frame_plan.target.frame = tick;
        let scene = WindowScene {
            windows: &[w],
            damage: history.as_ref().map(|previous| Damage {
                previous,
                rect: [1, 1, 76, 57],
            }),
            ..Default::default()
        };
        let start = Instant::now();
        let frame = r.windows(frame_plan, Output::SDR, 0, scene).unwrap();
        let elapsed = start.elapsed();
        wait(&frame);
        if tick > 0 {
            assert_eq!(frame.repaint(), [1, 1, 76, 57]);
            cpu.push(elapsed);
            gpu.push(frame.gpu_time().unwrap().unwrap());
        }
        let bytes = frame.xrgb8888().unwrap().unwrap();
        let center = 4 * (29 * 96 + 38);
        assert_eq!(&bytes[center..center + 3], &[255; 3]);
        assert_eq!(&bytes[..3], &[0; 3]);
        history = frame.history();
    }
    eprintln!("{}: 40 warm 96x96 resize frames", r.device_name());
    super::report("end-to-end window submit", cpu);
    super::report("window GPU", gpu);
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn windows_admit_only_sources_inside_the_viewport_and_repaint() {
    let mut r = renderer();
    let other = renderer();
    let foreign = solid(&other, [255; 4]);
    let white = solid(&r, [255; 4]);
    let size = [8; 2];
    let base = [fill(&white, size)];
    let first = r
        .windows(
            Plan {
                readback: false,
                ..plan(size, &base)
            },
            Output::SDR,
            0,
            WindowScene::default(),
        )
        .unwrap();
    let history = first.history().unwrap();
    let draws = [base[0], fill(&foreign, size)];
    let actual = plan(size, &draws);
    let on_head = Window {
        opacity: 0.5,
        ..Window::plain(1, 1, [4., 0., 8., 8.])
    };
    let off_head = Window {
        clip: [-8., 0., -1., 8.],
        ..on_head
    };
    let outside = WindowScene {
        windows: &[off_head],
        ..Default::default()
    };
    let head = WindowScene {
        windows: &[on_head],
        ..Default::default()
    };
    assert!(matches!(
        r.windows(actual, Output::SDR, 0, head),
        Err(Error::ForeignTexture)
    ));
    let offscreen = r.windows(actual, Output::SDR, 0, outside).unwrap();
    let partial = r
        .windows(
            actual,
            Output::SDR,
            0,
            WindowScene {
                damage: Some(Damage {
                    previous: &history,
                    rect: [0, 0, 4, 8],
                }),
                ..head
            },
        )
        .unwrap();
    // A visible group can also have a clipped child. Its public layout
    // is required, but the device owning its unsampled texture is not.
    let child = Draw::new(&foreign, [0; 2]);
    let invalid = Draw {
        source: [f32::NAN; 4],
        ..child
    };
    assert!(matches!(
        r.windows(plan(size, &[base[0], invalid]), Output::SDR, 0, head),
        Err(Error::InvalidLayout)
    ));
    let hidden = [base[0], child];
    let clipped = r
        .windows(plan(size, &hidden), Output::SDR, 0, head)
        .unwrap();
    wait(&clipped);
    assert_eq!(partial.repaint(), [0, 0, 4, 8]);
    for image in [offscreen, partial, clipped] {
        assert_eq!(image.xrgb8888().unwrap(), first.xrgb8888().unwrap());
        assert!(image.commits().is_empty());
    }
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn mirror_denies_group_descendants_before_layout_and_device_admission() {
    let mut r = renderer();
    let other = renderer();
    let foreign = solid(&other, [255; 4]);
    let white = solid(&r, [255; 4]);
    let size = [7, 1];
    let hidden = |x, parent| Draw {
        privacy: Privacy {
            private: false,
            parent,
        },
        ..Draw::new(&foreign, [x, 0])
    };
    // Only the second group's last member is private. Its sibling owns
    // the first group, whose other member owns a separate placement.
    let draws = [
        fill(&white, size),
        hidden(0, Some(3)),
        hidden(1, None),
        hidden(2, None),
        Draw {
            privacy: Privacy {
                private: true,
                parent: None,
            },
            ..hidden(3, None)
        },
        Draw {
            source: [f32::NAN; 4],
            ..hidden(4, Some(2))
        },
        hidden(5, Some(usize::MAX)),
    ];
    let group = |first, x| Window {
        opacity: 0.5,
        ..Window::plain(first, 2, [x, 0., x + 2., 1.])
    };
    let windows = [group(1, 0.), group(3, 2.)];
    let scene = WindowScene {
        windows: &windows,
        ..Default::default()
    };
    let request = Plan {
        cursor: Some(Draw::new(&foreign, [6, 0])),
        ..plan(size, &draws)
    };
    let mirror = r.mirror(request, Output::SDR, 0, scene).unwrap();
    wait(&mirror);
    let pixels = mirror.pixels().unwrap().unwrap();
    for &pixel in &pixels[..6] {
        close(pixel, [0., 0., 0., 1.]);
    }
    close(pixels[6], [2.03, 2.03, 2.03, 1.]);
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn mirror_never_retains_display_pixels_or_accepts_a_display_view() {
    let mut r = renderer();
    let white = solid(&r, [255; 4]);
    let size = [4, 4];
    let mut private = fill(&white, size);
    private.privacy.private = true;
    let request = Plan {
        readback: false,
        ..plan(size, std::slice::from_ref(&private))
    };
    let scene = WindowScene::default();
    let source = r.windows(request, Output::SDR, 0, scene).unwrap();
    wait(&source);
    let history = source.history().unwrap();
    let retained = WindowScene {
        damage: Some(Damage {
            previous: &history,
            rect: [0; 4],
        }),
        ..scene
    };
    let zoomed = WindowScene {
        magnification: Zoom::default().increased().view(size, [1., 1.]).unwrap(),
        ..scene
    };
    for (target, invalid) in [
        (Output::CAPTURE, scene),
        (Output::SDR, retained),
        (Output::SDR, zoomed),
    ] {
        assert!(matches!(
            r.mirror(request, target, 0, invalid),
            Err(Error::InvalidLayout)
        ));
    }
    let mirror = r.mirror(request, Output::SDR, 0, scene).unwrap();
    wait(&mirror);
    assert!(mirror.history().is_none());
    assert_eq!(
        mirror.xrgb8888().unwrap().unwrap(),
        [[0, 0, 0, 255]; 16].as_flattened()
    );
    let restored = r.windows(request, Output::SDR, 0, retained).unwrap();
    wait(&restored);
    assert_eq!(restored.repaint(), [0; 4]);
    assert_eq!(restored.xrgb8888().unwrap(), source.xrgb8888().unwrap());
    assert_ne!(restored.xrgb8888().unwrap(), mirror.xrgb8888().unwrap());
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn windows_validate_public_layout_before_culling_but_never_inspect_redactions() {
    let mut r = renderer();
    let other = renderer();
    let foreign = solid(&other, [255; 4]);
    let off = Draw::new(&foreign, [12, 12]);
    for invalid in [
        Draw {
            opacity: f32::NAN,
            ..off
        },
        Draw {
            source: [0., 0., 1., 2.],
            ..off
        },
        Draw {
            origin: [0, 0],
            opacity: 0.,
            source: [f32::NAN; 4],
            ..off
        },
    ] {
        for scene in [
            plan([2; 2], std::slice::from_ref(&invalid)),
            Plan {
                cursor: Some(invalid),
                ..plan([2; 2], &[])
            },
        ] {
            assert!(matches!(r.submit_sdr(scene), Err(Error::InvalidLayout)));
        }
    }

    let masked = Draw {
        origin: [0; 2],
        opacity: f32::NAN,
        source: [f32::NAN; 4],
        privacy: Privacy {
            private: true,
            parent: None,
        },
        ..off
    };
    let cursor = Draw {
        origin: [1; 2],
        privacy: Privacy {
            private: false,
            parent: Some(0),
        },
        ..masked
    };
    let scene = Plan {
        cursor: Some(cursor),
        ..plan([2; 2], std::slice::from_ref(&masked))
    };
    let frame = r.resolve(scene, Output::CAPTURE, 0).unwrap();
    wait(&frame);
    let pixels = frame.pixels().unwrap().unwrap();
    close(pixels[0], [0., 0., 0., 1.]);
    close(pixels[3], [0., 0., 0., 1.]);
    close(pixels[1], [0.; 4]);
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn windows_off_head_damage_preserves_pixels_without_running_glass_or_hooks() {
    let mut r = renderer();
    let other = renderer();
    let sentinel = solid(&other, [255; 4]);
    let white = solid(&r, [255; 4]);
    let size = [8; 2];
    let draws = [fill(&white, size)];
    let panel = Panel {
        origin: [1; 2],
        size: [4; 2],
        seconds: 1.,
        progress: 0.5,
    };
    let full = WindowScene {
        panel: Some(panel),
        ..Default::default()
    };
    let base = r
        .windows(
            Plan {
                readback: false,
                ..plan(size, &draws)
            },
            Output::SDR,
            3,
            full,
        )
        .unwrap();
    let history = base.history().unwrap();
    let glass = r.windows(plan(size, &draws), Output::SDR, 3, full).unwrap();
    let animation = Some(event(Event::Resize));
    let windows = [Window {
        scale: 1.5,
        animation,
        ..Window::plain(0, 1, [0., 0., 8., 8.])
    }];
    let unreachable = [fill(&sentinel, size)];
    let plan = Plan {
        cursor: Some(Draw::new(&sentinel, [1; 2])),
        ..plan(size, &unreachable)
    };
    for rect in [[-8, 0, -1, 8], [8, 0, 11, 3], [3, 4, 3, 7]] {
        let scene = WindowScene {
            windows: &windows,
            damage: Some(Damage {
                previous: &history,
                rect,
            }),
            ..full
        };
        let frame = r.windows(plan, Output::SDR, 3, scene).unwrap();
        wait(&frame);
        assert_eq!(frame.repaint(), [0; 4]);
        assert_eq!(frame.xrgb8888().unwrap(), base.xrgb8888().unwrap());
        assert_eq!(frame.pixels().unwrap(), glass.pixels().unwrap());
    }
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn windows_reject_bad_partitions_and_mismatched_motion_before_submission() {
    let mut r = renderer();
    let white = solid(&r, [255; 4]);
    let size = [4; 2];
    let draws = [
        fill(&white, size),
        Draw {
            overlay: true,
            ..fill(&white, size)
        },
    ];
    let plan = plan(size, &draws);
    let w = Window::plain(0, 1, [0., 0., 4., 4.]);
    let panel = Panel {
        origin: [0; 2],
        size,
        seconds: 0.,
        progress: 0.,
    };
    for windows in [
        &[w, w][..],
        &[Window {
            first: usize::MAX,
            ..w
        }],
        &[Window { count: 2, ..w }],
        &[Window {
            animation: Some(event(Event::Open)),
            ..w
        }],
        &[Window {
            opacity: f32::NAN,
            ..w
        }],
    ] {
        let scene = WindowScene {
            windows,
            panel: Some(panel),
            ..Default::default()
        };
        assert!(matches!(
            r.windows(plan, Output::SDR, 0, scene),
            Err(Error::InvalidLayout)
        ));
    }
    let frame = r
        .windows(
            plan,
            Output::SDR,
            0,
            WindowScene {
                windows: &[w],
                panel: Some(panel),
                ..Default::default()
            },
        )
        .unwrap();
    wait(&frame);
    close(frame.pixels().unwrap().unwrap()[0], [2.03, 2.03, 2.03, 1.]);
}
