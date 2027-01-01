use std::io::Write;
use std::os::unix::net::UnixStream;
use std::time::Duration;

use compio::runtime::Runtime;
use compio::time::timeout;
use wayland_client::{Connection, Proxy};
use wayland_server::ListeningSocket;
use yambaru_render::Renderer;
use yambaru_render::effects::{Program, WindowProgram};

use super::{Session, TestInput, assert_green, attach, pixel, ready, sample, wait, workspace};
use crate::session::tests::{Client, attach_window, receive};
use crate::{GraphicsConfig, SceneProfile, Timing, WindowConfig};

#[test]
#[ignore = "requires isolated Lavapipe"]
fn workspace_export_hides_the_departing_page_even_from_panel_alpha() {
    workspace::render(1, async |session| {
        session.input(TestInput::Motion(540., 410., 1));
        session.fixture_time(0);
        // Paint white over clear space, black over either a client or an
        // opaque redaction. Ordinary SDR readback would hide the difference.
        let mut hook = tempfile::NamedTempFile::new().unwrap();
        hook.write_all(
            b"fn effect(bg: vec4f, t: f32, p: f32, white: f32) -> vec4f {
                return vec4f(vec3f(white * (1.0 - bg.a)), 1.0);
            }",
        )
        .unwrap();
        let mut tint = tempfile::NamedTempFile::new().unwrap();
        tint.write_all(b"fn window(p:vec4f,uv:vec2f,e:u32,t:f32,s:f32,n:vec2f,k:f32,w:f32)->vec3f{return vec3f(0.,w,0.);}").unwrap();
        session
            .configure_scene(
                GraphicsConfig {
                    effect: Some(Program::load(hook.path()).unwrap()),
                    ..Default::default()
                },
                Some(WindowConfig {
                    profile: SceneProfile {
                        timing: Timing::new(0, 200, 0, 0, 0).unwrap(),
                        style: Default::default(),
                    },
                    hook: Some(WindowProgram::load(tint.path()).unwrap()),
                    ..Default::default()
                }),
            )
            .unwrap();
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[255; 64 * 64 * 4]).unwrap();
        let _client = attach(session, &file);
        workspace::settle(session).await;
        // Mapping may first submit the empty desktop. Sample a cursor
        // update over the fully settled client, before retiring the slot.
        session.input(TestInput::Motion(530., 410., 2));
        let baseline = wait(session, 0).await;
        let tint = pixel(session, 0, 110, 240);
        assert!(tint[1] > 220 && tint[2] < 30, "{tint:?}");
        assert!(session.flip(baseline, session.state.started.elapsed(), baseline.frame));
        workspace::settle(session).await;

        // At the first flip the old page keeps the tint outside the panel,
        // but only the new, empty workspace is part of the capture.
        let output = session.workspace_output(0).unwrap();
        let second = session
            .workspace_scene()
            .unwrap()
            .desktop()
            .list(output)
            .unwrap()[1];
        session.workspace_activate(second).unwrap();
        let frame = wait(session, 0).await;
        assert_eq!(pixel(session, 0, 110, 240), tint);
        let over_client = pixel(session, 0, 176, 240);
        assert!(over_client[0] < 5, "{over_client:?}");
        assert!(session.flip(frame, session.state.started.elapsed(), frame.frame));
        session.fixture_export(0).unwrap();
        ready(session).await;
        let image = session.take_export().unwrap().unwrap();
        let over_clear = sample(&image, 176, 240);
        assert!(over_clear[0] > 220, "{over_clear:?}");
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn raw_export_tracks_cursor_covered_windows_only_within_panel_taps() {
    let icd = std::env::var("VK_DRIVER_FILES").unwrap();
    assert!(icd.contains("lvp_icd") && !icd.contains(':'));
    Runtime::new().unwrap().block_on(async {
        timeout(Duration::from_secs(5), exercise()).await.unwrap();
    });
}

async fn exercise() {
    let dir = tempfile::tempdir().unwrap();
    let socket = ListeningSocket::bind_absolute(dir.path().join("panel")).unwrap();
    let mut session = Session::create(socket, "seat0", || {}).unwrap();
    let renderer = Renderer::new(None).unwrap();
    assert!(renderer.device_name().contains("llvmpipe"));
    session.enable_gpu(renderer, None).unwrap();
    let head = session.state.output(0, (0, 0).into(), 1., (324, 128));
    session.add_gpu_output(0, head).unwrap();
    session
        .configure_graphics(GraphicsConfig {
            effect: Some(Program::bundled().unwrap()),
            private_apps: vec!["Vault".into()],
            ..GraphicsConfig::default()
        })
        .unwrap();
    session.fixture_time(0);
    session.input(TestInput::Motion(160., 110., 1));

    let mut green = tempfile::tempfile().unwrap();
    green.write_all(&[0, 255, 0, 255].repeat(64 * 64)).unwrap();
    let (app, events, window, root) = attach(&mut session, &green);
    let top = window.toplevel.as_ref().unwrap();
    let position = |x| TestInput::Position {
        client: 1,
        surface: root.id().protocol_id(),
        x,
        y: 32,
    };
    session.input(position(14));

    // Keep pointer focus on a separate client so protecting the green window
    // cannot also revoke the red cursor through its owner's privacy policy.
    let (server, peer) = UnixStream::pair().unwrap();
    session.connect_test(2, server).unwrap();
    let conn = Connection::from_socket(peer).unwrap();
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    let mut client = Client::default();
    conn.display().get_registry(&qh, ());
    conn.flush().unwrap();
    session.dispatch().unwrap();
    receive(&mut queue, &mut client);
    let mut red = tempfile::tempfile().unwrap();
    red.write_all(&[0, 0, 255, 255].repeat(64 * 64)).unwrap();
    let owner = attach_window(&mut session, &red, &conn, &mut queue, &mut client);
    session.input(TestInput::Position {
        client: 2,
        surface: owner.id().protocol_id(),
        x: 256,
        y: 32,
    });
    let pointer = client.seat.as_ref().unwrap().get_pointer(&qh, ());
    conn.flush().unwrap();
    workspace::settle(&mut session).await;
    session.input(TestInput::Motion(288., 64., 2));
    let frame = wait(&mut session, 0).await;
    assert_green(pixel(&session, 0, 77, 64));
    assert_eq!(pixel(&session, 0, 78, 64), [0, 0, 0, 255]);
    assert!(session.flip(frame, session.state.started.elapsed(), frame.frame));
    receive(&mut queue, &mut client);
    let cursor = client.compositor.as_ref().unwrap().create_surface(&qh, ());
    pointer.set_cursor(client.pointer_enter.unwrap(), Some(&cursor), 274, 32);
    client.attach_buffer(&qh, &cursor, &red);
    conn.flush().unwrap();

    // The first panel column (81) reads the 80-81 pair and its neighbors.
    // Shift the window and cursor together by one pixel so the last green
    // column moves from 77 (unsampled) to 78 (the outermost blur tap).
    for (x, sampled) in [(14, false), (15, true)] {
        session.input(position(x));
        session.input(TestInput::Motion(f64::from(x + 274), 64., 3 + x as u32));
        top.set_app_id("Public".into());
        window.attach_buffer(&events.handle(), &root, &green);
        app.flush().unwrap();
        workspace::settle(&mut session).await;

        let permit = session.fixture_export(0).unwrap();
        ready(&mut session).await;
        let image = session.take_export().unwrap().unwrap();
        for col in [x, x + 63] {
            for row in [32, 95] {
                let [b, g, r, a] = sample(&image, col as usize, row);
                assert!(r > 220 && b < 30 && g < 30 && a == 255, "{b} {g} {r} {a}");
            }
        }
        let edge = sample(&image, 81, 64);
        let tint = sample(&image, 82, 64);
        assert!(tint[0] > 40 && tint[0] > tint[2]);
        if sampled {
            assert!(edge[1].saturating_sub(tint[1]) > 25, "{edge:?} {tint:?}");
        } else {
            assert!(edge.into_iter().zip(tint).all(|(a, b)| a.abs_diff(b) <= 1));
        }
        assert!(permit.current(&session));
        top.set_app_id("Vault".into());
        app.flush().unwrap();
        session.dispatch().unwrap();
        assert_eq!(permit.current(&session), !sampled, "x={x}");
    }
    session.drain().await.unwrap();
}
