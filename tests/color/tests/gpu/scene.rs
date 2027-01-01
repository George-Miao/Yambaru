use std::array::from_fn;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

use yambaru_color::style::{Role, Style};
use yambaru_render::effects::{Animation, Event, Panel, WindowProgram};
use yambaru_render::{Damage, Window, WindowScene};

use super::*;

fn submit(gpu: &mut Renderer, plan: Plan<'_>, dest: Destination, windows: &[Window]) -> Frame {
    let scene = WindowScene {
        windows,
        ..Default::default()
    };
    gpu.windows(plan, target(dest), SEED, scene).unwrap()
}

fn identical(a: &Frame, b: &Frame, dest: Destination) {
    assert_eq!(a.pixels().unwrap().unwrap(), b.pixels().unwrap().unwrap());
    assert_eq!(bytes(a, dest), bytes(b, dest));
}

fn patch(texture: &Texture, origin: [i32; 2], size: [u32; 2], opacity: f32) -> Draw<'_> {
    let mut draw = Draw::new(texture, origin);
    draw.size = size;
    draw.opacity = opacity;
    draw
}

fn srgb(rgb: [u8; 3], alpha: f64) -> Light {
    Light::decode(
        Source::Untagged,
        Alpha::Straight,
        rgb.map(|c| f64::from(c) / 255.0),
        alpha,
    )
}

fn pq(code: u32, alpha: f64) -> Light {
    Light::decode(
        Source::Pq,
        Alpha::Straight,
        [f64::from(code) / 1023.0; 3],
        alpha,
    )
}

// Integrate disjoint areas of a pixel. The ring is the difference between
// two rounded rectangles, not a second translucent layer over the content.
fn decorate(point: [f64; 2], scale: f64, src: Light, ring: Light, gain: f64) -> Light {
    // Project onto the inset rectangle. Its entire interior is farther
    // than the two-pixel border, so only the outside needs a distance.
    let radius = (4.0 * scale).min(6.0);
    let [x, y] = point;
    let dx = ((x - 14.0).abs() - (8.0 - radius)).max(0.0);
    let dy = ((y - 11.0).abs() - (6.0 - radius)).max(0.0);
    let edge = dx.hypot(dy) - radius;
    let body = (0.5 - edge).clamp(0.0, 1.0);
    let inner = (0.5 - edge - 2.0 * scale).clamp(0.0, 1.0);
    let border = body - inner;
    let falloff = (1.0 - edge / (3.0 * scale)).clamp(0.0, 1.0);
    let shadow = (1.0 - body) * 0.6 * falloff.powi(2);
    let coverage = 0.75 * 0.8;
    let transmitted = src.transmittance * (2.0 / 3.0);
    Light {
        nits: from_fn(|i| coverage * (inner * gain * src.nits[i] + border * ring.nits[i])),
        transmittance: 1.0 - coverage * (body - inner * transmitted + shadow),
    }
}

#[test]
#[ignore = "requires isolated validated Lavapipe"]
fn rounded_window_in_linear_light() {
    let mut gpu = renderer();
    let size = [28, 22];
    let gray = upload(&gpu, Format::Xrgb8888, [1, 1], &[[128; 4]]);
    let video = upload(&gpu, Format::Xrgb2101010, [1, 1], &[ar30([769; 3], 0)]);
    let red = upload(&gpu, Format::Xrgb8888, [1, 1], &[[0, 0, 255, 0]]);
    let mut draws = [
        patch(&gray, [0, 0], size, 0.5),
        patch(&video, [6, 5], [16, 12], 0.5),
        patch(&red, [6, 5], [16, 12], 0.25),
    ];
    draws[1].color = Color::PQ;
    let back = srgb([128; 3], 0.5);
    let source = srgb([255, 0, 0], 0.25).over(pq(769, 0.5));
    for (role, color, gain) in [
        (Role::Active, [128, 181, 255], 1.0),
        (Role::Inactive, [97, 113, 134], 0.8),
        (Role::Urgent, [255, 182, 66], 1.0),
        (Role::Preview, [191, 155, 255], 0.6),
    ] {
        let ring = srgb(color, 1.0);
        for scale in [1.0, 1.5] {
            let window = Window {
                first: 1,
                count: 2,
                bounds: [6.0, 5.0, 22.0, 17.0],
                clip: [3.0, 1.0, 20.0, 21.0],
                style: Style {
                    radius: 4,
                    ring: 2,
                    shadow: 3,
                    opacity: 204,
                    inactive_dim: 51,
                    preview_dim: 102,
                    backdrop_dim: 85,
                    shadow_alpha: 153,
                },
                role,
                scale,
                opacity: 0.75,
                animation: None,
            };
            for dest in [Destination::Hdr, Destination::Display] {
                let frame = ready(submit(&mut gpu, plan(size, &draws), dest, &[window]));
                check(&frame, dest, size, 4, |x, y| {
                    if !(3..20).contains(&x) || !(1..21).contains(&y) {
                        return back;
                    }
                    let point = [f64::from(x) + 0.5, f64::from(y) + 0.5];
                    decorate(point, scale.into(), source, ring, gain).over(back)
                });
            }
        }
    }
}

fn load(shader: &str) -> io::Result<WindowProgram> {
    let directory = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()?;
    let path = directory.path().join("window.wgsl");
    fs::File::options()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&path)?
        .write_all(shader.as_bytes())?;
    WindowProgram::load(&path)
}

const PROBE: &str = "
fn window(pixel:vec4f, uv:vec2f, event:u32, progress:f32, seconds:f32,
          extent:vec2f, scale:f32, white:f32) -> vec3f {
    let signal = vec3f(-white * (f32(event) + uv.x + progress),
                       seconds + uv.y + extent.x, scale + extent.y);
    return pixel.a * signal + vec3f(0., pixel.g, pixel.b);
}";

const BACKDROP: &str = "
fn window(pixel:vec4f, backdrop:vec4f, uv:vec2f, event:u32, progress:f32,
          seconds:f32, extent:vec2f, scale:f32, white:f32) -> vec3f {
    return 0.5 * pixel.a * backdrop.rgb;
}";

fn animated(first: usize, event: Event, progress: f32, seconds: f32) -> Window {
    Window {
        first,
        count: 1,
        bounds: [2.0, 1.0, 14.0, 10.0],
        clip: [4.0, 0.0, 15.0, 11.0],
        style: Style {
            radius: 0,
            ring: 0,
            shadow: 0,
            ..Style::default()
        },
        role: Role::Active,
        scale: 1.5,
        opacity: 1.0,
        animation: Some(Animation {
            event,
            progress,
            seconds,
            extent: [8.0, 6.0],
            scale: 1.5,
        }),
    }
}

#[test]
#[ignore = "requires isolated validated Lavapipe"]
fn window_hook_and_replacement() {
    let mut gpu = renderer();
    let size = [16, 11];
    let white = upload(&gpu, Format::Xrgb8888, [1, 1], &[[255; 4]]);
    let draws = [patch(&white, [2, 1], [12, 9], 0.5)];
    let request = plan(size, &draws);
    let probe = load(PROBE).unwrap();
    gpu.install_effects(None, Some(&probe)).unwrap();
    let cases = [
        (Event::Stable, 0.0, 1.0, 0.0),
        (Event::Open, 1.0, 0.25, 0.75),
        (Event::Resize, 2.0, 0.5, 0.125),
        (Event::Close, 3.0, 0.75, 0.5),
    ];
    let draw = |gpu: &mut Renderer, event, progress, seconds, dest| {
        let window = animated(0, event, progress, seconds);
        submit(gpu, request, dest, &[window])
    };
    for (event, id, progress, seconds) in cases {
        for dest in [Destination::Hdr, Destination::Display] {
            let frame = ready(draw(&mut gpu, event, progress, seconds, dest));
            check(&frame, dest, size, 2, |x, y| {
                if !(4..14).contains(&x) || !(1..10).contains(&y) {
                    return srgb([0; 3], 0.0);
                }
                let u = (f64::from(x) - 1.5) / 12.0;
                let v = (f64::from(y) - 0.5) / 9.0;
                Light {
                    nits: [
                        -0.5 * WHITE * (id + u + f64::from(progress)),
                        WHITE / 2.0 + 50.0 * (8.0 + v + f64::from(seconds)),
                        WHITE / 2.0 + 375.0,
                    ],
                    transmittance: 0.5,
                }
            });
        }
    }
    let render = |gpu: &mut Renderer| draw(gpu, Event::Open, 0.25, 0.75, Destination::Hdr);
    let good = ready(render(&mut gpu));
    for bad in ["fn window(".to_owned(), PROBE.replace("uv.x", "dpdx(uv.x)")] {
        assert_eq!(load(&bad).unwrap_err().kind(), io::ErrorKind::InvalidData);
        identical(&good, &ready(render(&mut gpu)), Destination::Hdr);
    }
    // Hold frames from both pipeline generations until the last submission
    // completes. Replacement must affect only later work.
    let prior = render(&mut gpu);
    gpu.install_effects(None, Some(&load(BACKDROP).unwrap()))
        .unwrap();
    let next = render(&mut gpu);
    gpu.install_effects(None, Some(&probe)).unwrap();
    let restored = ready(render(&mut gpu));
    identical(&good, &ready(prior), Destination::Hdr);
    identical(&good, &restored, Destination::Hdr);
    let replaced = ready(next);
    check(&replaced, Destination::Hdr, size, 2, |x, y| {
        let covered = (4..14).contains(&x) && (1..10).contains(&y);
        srgb([0; 3], if covered { 0.5 } else { 0.0 })
    });
}

#[test]
#[ignore = "requires isolated validated Lavapipe"]
fn permitted_backdrop() {
    let mut gpu = renderer();
    gpu.install_effects(None, Some(&load(BACKDROP).unwrap()))
        .unwrap();
    let size = [16, 11];
    let pixels: [_; 16 * 11] = from_fn(|i| ar30([500 + i as u32; 3], 0));
    let video = upload(&gpu, Format::Xrgb2101010, size, &pixels);
    let paper = upload(&gpu, Format::Xrgb8888, [1, 1], &[[255; 4]]);
    let tint = upload(&gpu, Format::Xrgb8888, [1, 1], &[[0, 0, 255, 0]]);
    let window = animated(3, Event::Resize, 0.75, 0.25);
    let mut previous = None;
    for (secret, rgb) in [(&paper, [255; 3]), (&tint, [255, 0, 0])] {
        let mut draws = [
            Draw::new(&video, [0, 0]),
            patch(secret, [5, 1], [3, 9], 1.0),
            patch(secret, [10, 1], [3, 9], 1.0),
            patch(&paper, [2, 1], [12, 9], 1.0),
        ];
        draws[0].color = Color::PQ;
        draws[1].privacy.private = true;
        draws[2].privacy.parent = Some(1);
        let [display, capture] = [Destination::Hdr, Destination::Capture].map(|dest| {
            let frame = ready(submit(&mut gpu, plan(size, &draws), dest, &[window]));
            check(&frame, dest, size, 3, |x, y| {
                let mut light = if (1..10).contains(&y) && matches!(x, 5..=7 | 10..=12) {
                    let color = if dest == Destination::Capture {
                        [0; 3]
                    } else {
                        rgb
                    };
                    srgb(color, 1.0)
                } else {
                    pq(500 + 16 * y + x, 1.0)
                };
                if (4..14).contains(&x) && (1..10).contains(&y) {
                    light.nits = light.nits.map(|v| v / 2.0);
                }
                light
            });
            frame
        });
        if let Some((old, permitted)) = previous {
            assert_ne!(
                bytes(&old, Destination::Hdr),
                bytes(&display, Destination::Hdr)
            );
            identical(&permitted, &capture, Destination::Capture);
        }
        previous = Some((display, capture));
        // A closing copy cannot inherit even the allowed caller's access.
        let close = animated(3, Event::Close, 0.75, 0.25);
        let dest = Destination::Capture;
        let denied = ready(submit(&mut gpu, plan(size, &draws), dest, &[close]));
        check(&denied, dest, size, 2, |x, y| {
            if (4..14).contains(&x) && (1..10).contains(&y) {
                srgb([0; 3], 1.0)
            } else {
                pq(500 + 16 * y + x, 1.0)
            }
        });
    }
}

#[test]
#[ignore = "requires isolated validated Lavapipe"]
fn history_matches_full_redraw() {
    let mut gpu = renderer();
    let size = [48, 32];
    let white = upload(&gpu, Format::Xrgb8888, [1, 1], &[[255; 4]]);
    let video = upload(&gpu, Format::Xrgb2101010, [1, 1], &[ar30([769; 3], 0)]);
    let background = patch(&white, [0, 0], size, 0.5);
    let tile = |x| {
        let mut draw = patch(&video, [x, 12], [8, 8], 1.0);
        draw.color = Color::PQ;
        draw
    };
    let old = [background, tile(9)];
    let moved = [background, tile(20)];
    let panel = Panel {
        origin: [7, 6],
        size: [28, 12],
        seconds: 0.0,
        progress: 0.5,
    };
    let window = |x| Window {
        bounds: [x, 12.0, x + 8.0, 20.0],
        style: Style {
            radius: 3,
            ring: 1,
            shadow: 2,
            ..Style::default()
        },
        ..Window::plain(1, 1, [0.0, 0.0, 48.0, 32.0])
    };
    let scene = WindowScene {
        windows: &[window(9.0)],
        panel: Some(panel),
        ..Default::default()
    };
    let dest = Destination::Hdr;
    let mut plan_old = plan(size, &old);
    plan_old.readback = false;
    let prior = ready(gpu.windows(plan_old, target(dest), SEED, scene).unwrap());
    let history = prior.history().unwrap();
    drop(prior);
    let damage = Damage {
        previous: &history,
        rect: [7, 10, 30, 22],
    };
    let mut request = plan(size, &moved);
    request.target.frame += 1;
    request.target.revision += 1;
    let scene = WindowScene {
        windows: &[window(20.0)],
        ..scene
    };
    let partial = WindowScene {
        damage: Some(damage),
        ..scene
    };
    let render = |gpu: &mut Renderer, plan, scene| {
        ready(gpu.windows(plan, target(dest), SEED, scene).unwrap())
    };
    let retained = render(&mut gpu, request, partial);
    let [left, top, right, bottom] = retained.repaint();
    assert!(left <= 4 && top <= 3 && right >= 38 && bottom >= 21);
    assert_ne!(retained.repaint(), [0, 0, 48, 32]);
    identical(&retained, &render(&mut gpu, request, scene), dest);
    // A history from a disconnected output must never supply even one
    // supposedly undamaged pixel to the next generation.
    request.target.generation += 1;
    let isolated = [tile(20)];
    request.draws = &isolated;
    let scene = WindowScene {
        windows: &[Window {
            first: 0,
            ..window(20.0)
        }],
        ..scene
    };
    let partial = WindowScene {
        damage: Some(damage),
        ..scene
    };
    let fresh = render(&mut gpu, request, partial);
    assert_eq!(fresh.repaint(), [0, 0, 48, 32]);
    identical(&fresh, &render(&mut gpu, request, scene), dest);
}

#[test]
#[ignore = "requires isolated validated Lavapipe"]
fn repaint_clears_old_content_right_up_to_a_retained_edge() {
    let mut gpu = renderer();
    let size = [17, 11];
    let solid = upload(&gpu, Format::Xrgb8888, [1, 1], &[[210, 180, 30, 255]]);
    let old = [patch(&solid, [0, 0], size, 1.)];
    for dest in [Destination::Display, Destination::Hdr] {
        let mut initial = plan(size, &old);
        initial.readback = false;
        let prior = ready(submit(&mut gpu, initial, dest, &[]));
        let history = prior.history().unwrap();
        let blank = ready(submit(&mut gpu, plan(size, &[]), dest, &[]));
        // Erase a moving desktop beneath a one-pixel panel on any edge,
        // then exercise all four borders and a one-pixel repair.
        for rect in [
            [0, 1, 17, 11],
            [1, 0, 17, 11],
            [0, 0, 16, 11],
            [0, 0, 17, 10],
            [1, 1, 16, 10],
            [8, 5, 9, 6],
        ] {
            let [l, t, r, b] = rect;
            let mut request = plan(size, &[]);
            request.target.frame += 1;
            request.target.revision += 1;
            let scene = WindowScene {
                damage: Some(Damage {
                    previous: &history,
                    rect,
                }),
                ..Default::default()
            };
            let changed = ready(gpu.windows(request, target(dest), SEED, scene).unwrap());
            assert_eq!(changed.repaint(), rect);
            let before = bytes(&prior, dest);
            let cleared = bytes(&blank, dest);
            for (i, &pixel) in bytes(&changed, dest).iter().enumerate() {
                let (x, y) = (i as i32 % 17, i as i32 / 17);
                let expected = if (l..r).contains(&x) && (t..b).contains(&y) {
                    cleared[i]
                } else {
                    before[i]
                };
                assert_eq!(pixel, expected, "damage={rect:?} at ({x}, {y})");
            }
        }
    }
}

#[test]
#[ignore = "requires isolated validated Lavapipe"]
fn temperature_resolves_the_complete_retained_image_without_repainting_layers() {
    let mut gpu = renderer();
    let size = [8, 6];
    let white = upload(&gpu, Format::Xrgb8888, [1, 1], &[[255; 4]]);
    let draws = [patch(&white, [0, 0], size, 1.0)];
    let scene = WindowScene::default();
    for dest in [Destination::Display, Destination::Hdr] {
        let neutral = target(dest);
        let warm = neutral.with_temperature(Temperature::new(2800).unwrap());
        let mut full = plan(size, &draws);
        full.readback = false;
        let prior = ready(gpu.windows(full, neutral, SEED, scene).unwrap());
        let history = prior.history().unwrap();
        // No layer has changed. Empty surface damage must preserve white
        // instead of clearing it, but every scanout pixel needs a new tint.
        let mut unchanged = plan(size, &[]);
        unchanged.readback = false;
        unchanged.target.frame += 1;
        let retained = WindowScene {
            damage: Some(Damage {
                previous: &history,
                rect: [0; 4],
            }),
            ..scene
        };
        let adjusted = ready(gpu.windows(unchanged, warm, SEED, retained).unwrap());
        assert_eq!(adjusted.repaint(), [0, 0, 8, 6]);
        let expected = ready(gpu.windows(plan(size, &draws), warm, SEED, scene).unwrap());
        assert_eq!(bytes(&adjusted, dest), bytes(&expected, dest));
        assert_ne!(bytes(&adjusted, dest), bytes(&prior, dest));
        drop(expected);

        // The warm frame must publish its own output identity. Otherwise
        // returning to neutral would leave the scanout tinted indefinitely.
        let history = adjusted.history().unwrap();
        unchanged.target.frame += 1;
        let retained = WindowScene {
            damage: Some(Damage {
                previous: &history,
                rect: [0; 4],
            }),
            ..scene
        };
        let restored = ready(gpu.windows(unchanged, neutral, SEED, retained).unwrap());
        assert_eq!(restored.repaint(), [0, 0, 8, 6]);
        assert_eq!(bytes(&restored, dest), bytes(&prior, dest));
    }
}
