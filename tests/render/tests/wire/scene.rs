//! Real client commits and output receipts. Only the motion clock and the
//! final flip decision are controlled by the test.

mod image;

use std::fs;
use std::path::Path;
use std::time::Duration;

use image::{BLACK, CLOSE, Image, OPEN, RESIZE, STABLE};
use yambaru_color::style::Style;
use yambaru_core::Placement;
use yambaru_core::geometry::{Point, Rect, Size};
use yambaru_render::effects::WindowProgram;
use yambaru_wayland::TestInput::{Button, Motion};
use yambaru_wayland::{GraphicsConfig, SceneProfile, Timing, WindowConfig};

use super::{Client, Event, Host, Window};

const APP: &str = "org.example.Scene";
const LEFT: u32 = 0x110;

pub(super) fn exercise(socket: &Path, host: &mut Host) {
    let path = socket.with_file_name("window.wgsl");
    fs::write(&path, image::HOOK).unwrap();
    let timing = Timing::new(160, 200, 200, 140, 100).unwrap();
    for head in 0..2 {
        let start = head as u64 * 1000;
        advance(host, start);
        configure(host, &path, timing, false);
        host.drain();
        let mut client = map(socket, host, head);
        active(host, head, true);
        advance(host, start + 80);
        let open = Image::read(host, head);
        open.check(180, 180, OPEN);
        host.flip(open.target);
        host.drain();
        advance(host, start + 160);
        let stable = Image::read(host, head);
        stable.check(180, 180, STABLE);
        stable.check(1, 1, BLACK);
        if head == 0 {
            // Captures use the confirmed, not the just submitted, sample.
            image::capture(host, OPEN);
        }
        host.flip(stable.target);
        host.drain();
        active(host, head, false);
        if head == 0 {
            image::capture(host, STABLE);
        }
        appearance(host, &mut client, head, &path, timing);
        resize(host, &mut client, head, start);
        close(host, client, head, start);
    }
    advance(host, 2000);
    configure(host, &path, Timing::REDUCED, false);
    host.drain();
    let mut client = map(socket, host, 0);
    active(host, 0, false);
    image::capture(host, STABLE);
    configure(host, &path, Timing::REDUCED, true);
    let protected = Image::read(host, 0);
    protected.check(240, 240, STABLE);
    host.flip(protected.target);
    host.drain();
    image::capture(host, BLACK);
    // A failed replacement must not drop either privacy or the current hook.
    reject(host);
    client.window.commit_acked(320, 480, [255; 3]).unwrap();
    let retained = Image::read(host, 0);
    retained.check(240, 240, STABLE);
    host.flip(retained.target);
    host.drain();
    image::capture(host, BLACK);
    configure(host, &path, Timing::REDUCED, false);
    host.drain();
    image::capture(host, STABLE);
    client.window.close().unwrap();
    host.drain();
    active(host, 0, false);
    image::capture(host, BLACK);

    // Keep the connection alive across cancellation. The isolated runner
    // requires clean thread completion, socket removal and validation.
    let mut late = Client::configured(socket, "Late", Some(APP)).unwrap();
    assert!(late.window.ack_configure());
    late.window.surface().commit();
    late.sync();
    host.drain();
    active(host, 0, false);
    image::capture(host, BLACK);
    late.window.commit_acked(320, 480, [255; 3]).unwrap();
    let pending = Image::read(host, 0);
    pending.check(240, 240, STABLE);
    host.cancel(pending.target);
    drop(late);
}

fn window(path: &Path, timing: Timing) -> WindowConfig {
    let style = Style {
        radius: 12,
        ring: 0,
        inactive_dim: 0,
        ..Style::default()
    };
    WindowConfig {
        profile: SceneProfile { style, timing },
        hook: Some(WindowProgram::load(path).unwrap()),
        ..WindowConfig::default()
    }
}

fn configure(host: &Host, path: &Path, timing: Timing, private: bool) {
    let config = GraphicsConfig {
        private_apps: if private {
            vec![APP.to_owned()]
        } else {
            Vec::new()
        },
        ..GraphicsConfig::default()
    };
    let window = window(path, timing);
    host.session(move |s| s.configure_scene(config, Some(window)).unwrap());
}

fn reject(host: &Host) {
    host.session(|s| {
        let mut window = WindowConfig::default();
        window.profile.style.opacity = 0;
        assert!(
            s.configure_scene(GraphicsConfig::default(), Some(window))
                .is_err()
        );
    });
}

fn advance(host: &Host, ms: u64) {
    host.session(move |s| s.workspace_time(Duration::from_millis(ms)).unwrap());
}

#[track_caller]
fn active(host: &Host, head: usize, expected: bool) {
    assert_eq!(
        host.session(move |s| s.workspace_scene_active(head)),
        Some(expected)
    );
}

fn map(socket: &Path, host: &mut Host, head: usize) -> Client {
    host.session(move |s| s.workspace_open_on(head).unwrap());
    let mut client = Client::configured(socket, "Scene", Some(APP)).unwrap();
    assert!(client.window.ack_configure());
    client.window.commit_acked(320, 480, [255; 3]).unwrap();
    client.sync();
    host.drain();
    client
}

fn appearance(host: &mut Host, client: &mut Client, head: usize, path: &Path, timing: Timing) {
    // One-third opacity times the stable hook's 3/4 white gives the same
    // linear 1/4 white as the resize midpoint, but with square corners.
    const STYLED: [u32; 3] = RESIZE;
    let mut window = window(path, timing);
    let style = Style {
        opacity: 85,
        radius: 0,
        ..window.profile.style
    };
    window.appearance.try_insert(APP.to_owned(), style).unwrap();

    // The new ID is pending. Reload against the committed ID without a new
    // buffer, a clock tick or a change to the global profile.
    client.window.set_app_id("org.example.Scene.Other");
    client.sync();
    host.drain();
    host.session(move |s| {
        s.configure_scene(GraphicsConfig::default(), Some(window))
            .unwrap();
    });
    let pending = Image::read(host, head);
    pending.check(180, 180, STYLED);
    host.fail(pending.target);
    if head == 0 {
        // Changing the style rules invalidates the old capture history.
        // A rejected replacement cannot authorize either set of pixels.
        host.expect_capture_interrupted();
    }
    let present = |host: &mut Host, body, corner| {
        let image = Image::read(host, head);
        image.check(180, 180, body);
        image.check(1, 1, corner);
        host.flip(image.target);
        host.drain();
    };
    present(host, STYLED, STYLED);
    if head == 0 {
        image::capture(host, STYLED);
    }

    // Metadata-only commits switch between fallback and the retained rule
    // after a rejected reload. Removing the rule restores the same buffer.
    reject(host);
    client.window.surface().commit();
    client.sync();
    present(host, STABLE, BLACK);
    client.window.set_app_id(APP);
    client.window.surface().commit();
    client.sync();
    present(host, STYLED, STYLED);
    configure(host, path, timing, false);
    present(host, STABLE, BLACK);
}

fn resize(host: &mut Host, client: &mut Client, head: usize, start: u64) {
    advance(host, start + 200);
    host.session(move |s| {
        let desktop = s.workspace_scene().unwrap().desktop();
        let workspace = desktop.active(s.workspace_output(head).unwrap()).unwrap();
        let window = desktop.members(workspace).next().unwrap();
        let rect = Rect {
            origin: Point { x: 160, y: 120 },
            size: Size::new(160, 240).unwrap(),
        };
        s.workspace_float(Placement { window, workspace }, Some(rect))
            .unwrap();
    });
    client.take(|e| {
        matches!(
            e,
            Event::Window(Window::Configure {
                width: 160,
                height: 240,
                ..
            })
        )
    });
    // Deliberately withhold the ack. Admission waits for the real layout
    // barrier, not an arbitrary number of dispatches or a clock jump.
    host.drain();
    active(host, head, true);
    advance(host, start + 300);
    let pending = Image::read(host, head);
    pending.check(180, 180, RESIZE);
    pending.check(48, 180, BLACK);
    // While the candidate is held and again after rejecting its stale
    // receipt, the old 320 x 480 body is still the input authority.
    pointer(host, client, head, 48, 180, 10, Some((48., 180.)));
    host.fail(pending.target);
    pointer(host, client, head, 64, 180, 20, Some((64., 180.)));
    let midpoint = Image::read(host, head);
    midpoint.check(180, 180, RESIZE);
    midpoint.check(81, 61, BLACK);
    host.flip(midpoint.target);
    host.drain();
    if head == 0 {
        image::capture(host, RESIZE);
    }
    pointer(host, client, head, 81, 61, 30, None);
    // The still-current 320 x 480 commit is fitted into [80,60,320,420].
    pointer(host, client, head, 170, 180, 40, Some((120., 160.)));
    host.drain();
    advance(host, start + 400);
    let end = Image::read(host, head);
    end.check(120, 180, BLACK);
    end.check(180, 180, STABLE);
    host.flip(end.target);
    let damage = host.session(move |s| s.workspace_gpu_damage(head)).unwrap();
    end.check_damage(damage);
    host.drain();
    active(host, head, false);
    // A change of privacy interval forces a fresh scene. Use an unmapped
    // ID so the image and animation tick stay the same for the comparison.
    host.session(|s| {
        s.configure_graphics(GraphicsConfig {
            private_apps: vec!["org.example.Unmapped".into()],
            ..GraphicsConfig::default()
        })
        .unwrap();
    });
    let full = Image::read(host, head);
    full.compare(&end);
    host.flip(full.target);
    full.check_full(host.session(move |s| s.workspace_gpu_damage(head)).unwrap());
    host.drain();
    pointer(host, client, head, 200, 180, 50, Some((80., 120.)));
    host.drain();
}

fn pointer(
    host: &Host,
    client: &mut Client,
    head: usize,
    x: u32,
    y: u32,
    time: u32,
    local: Option<(f64, f64)>,
) {
    let time = time + 100 * head as u32;
    host.input(Motion(
        head as f64 * 640. + f64::from(x),
        f64::from(y),
        time,
    ));
    host.input(Button(LEFT, true, time + 1));
    host.input(Button(LEFT, false, time + 2));
    client.sync();
    if let Some(expected) = local {
        let actual = client.events().iter().rev().find_map(|e| match e {
            Event::Window(Window::Motion { x, y } | Window::PointerEnter { x, y }) => {
                Some((*x, *y))
            }
            _ => None,
        });
        assert_eq!(
            actual,
            Some(expected),
            "pointer at ({x},{y}), output {head}"
        );
    }
    for (pressed, at) in [(true, time + 1), (false, time + 2)] {
        let delivered = client.events().iter().any(|e| matches!(e,
            Event::Window(Window::Button { button: LEFT, time, pressed: down, .. }) if *time == at && *down == pressed));
        assert_eq!(
            delivered,
            local.is_some(),
            "button at ({x},{y}), output {head}"
        );
    }
}

fn close(host: &mut Host, mut client: Client, head: usize, start: u64) {
    // This is the late ack. The real commit is square, not the configured
    // rectangle. Its fit now has 40 logical pixels of letterbox above and
    // below.
    assert!(client.window.ack_configure());
    let buffer = client.shm(1);
    buffer.paint([255; 4]);
    client.commit(&buffer, 1);
    client.sync();
    host.drain();
    client.expect(Event::Release(1));
    client.take(|e| matches!(e, Event::Displayed { id: 1, .. }));
    pointer(host, &mut client, head, 200, 140, 60, None);
    pointer(host, &mut client, head, 200, 200, 70, Some((32., 32.)));
    host.drain();
    buffer.paint([0, 0, 0, 255]);
    advance(host, start + 500);
    client.window.close().unwrap();
    host.drain();
    active(host, head, true);
    advance(host, start + 570);
    let exit = Image::read(host, head);
    exit.check(240, 240, CLOSE);
    exit.check(200, 140, BLACK);
    host.flip(exit.target);
    host.drain();
    if head == 0 {
        image::capture(host, BLACK);
    }
    advance(host, start + 640);
    let gone = Image::read(host, head);
    gone.check(240, 240, BLACK);
    host.flip(gone.target);
    host.drain();
    active(host, head, false);
}
