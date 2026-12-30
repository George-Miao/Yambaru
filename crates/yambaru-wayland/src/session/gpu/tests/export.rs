use std::io::ErrorKind;
use std::time::Duration;

use compio::runtime::Runtime;
use compio::time::{timeout, timeout_at};
use wayland_server::ListeningSocket;
use yambaru_color::Target;
use yambaru_render::Renderer;
use yambaru_render::effects::Program;

use super::{Session, TestInput, wait};
use crate::{Export, GraphicsConfig};

pub(super) async fn ready(session: &mut Session) {
    loop {
        session.dispatch().unwrap();
        if session.gpu.as_ref().unwrap().export_ready() {
            return;
        }
        if let Some(deadline) = session.deadline() {
            if let Ok(value) = timeout_at(deadline, session.ready()).await {
                value.unwrap();
            }
        } else {
            session.ready().await.unwrap();
        }
    }
}

fn sample(image: &Export, x: usize, y: usize) -> [u8; 4] {
    let index = (image.width as usize * y + x) * 4;
    image.bgra[index..index + 4].try_into().unwrap()
}

pub(super) fn revoked(session: &mut Session) {
    assert!(
        matches!(session.take_export(), Some(Err(error)) if error.kind() == ErrorKind::Interrupted)
    );
    assert!(session.take_export().is_none());
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn export_uses_a_fresh_permitted_scene_and_does_not_publish_a_flip() {
    let icd = std::env::var("VK_DRIVER_FILES").unwrap();
    assert!(icd.contains("lvp_icd") && !icd.contains(':'));
    Runtime::new().unwrap().block_on(async {
        timeout(Duration::from_secs(5), exercise()).await.unwrap();
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn parking_revokes_pending_and_completed_exports_only_from_the_affected_head() {
    let icd = std::env::var("VK_DRIVER_FILES").unwrap();
    assert!(icd.contains("lvp_icd") && !icd.contains(':'));
    Runtime::new().unwrap().block_on(async {
        timeout(Duration::from_secs(5), async {
            let dir = tempfile::tempdir().unwrap();
            let socket = ListeningSocket::bind_absolute(dir.path().join("park")).unwrap();
            let mut session = Session::create(socket, "seat0", || {}).unwrap();
            let renderer = Renderer::new(None).unwrap();
            assert!(renderer.device_name().contains("llvmpipe"));
            session.enable_gpu(renderer, None).unwrap();
            for id in 0..3 {
                let output = session
                    .state
                    .output(id, (id as i32 * 32, 0).into(), 1., (32, 32));
                session.add_gpu_output(id, output).unwrap();
            }
            for id in 0..3 {
                let frame = wait(&mut session, id).await;
                assert!(session.flip(frame, Duration::ZERO, 1));
            }

            session.fixture_export(0).unwrap();
            ready(&mut session).await;
            session
                .gpu
                .as_mut()
                .unwrap()
                .retarget(&mut session.state, 0, None);
            session.dispatch().unwrap();
            revoked(&mut session);
            assert_eq!(
                session.fixture_export(0).unwrap_err().kind(),
                ErrorKind::NotFound
            );

            session.fixture_export(2).unwrap();
            ready(&mut session).await;
            session
                .gpu
                .as_mut()
                .unwrap()
                .retarget(&mut session.state, 1, None);
            let image = session.take_export().unwrap().unwrap();
            assert_eq!((image.width, image.height), (32, 32));
            assert!(session.take_export().is_none());

            session.fixture_export(2).unwrap();
            session
                .gpu
                .as_mut()
                .unwrap()
                .retarget(&mut session.state, 2, None);
            revoked(&mut session);
            session.drain().await.unwrap();
            assert!(session.take_export().is_none());
        })
        .await
        .unwrap();
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn export_keeps_private_pixels_out_of_panel_blur_until_a_public_root_commit() {
    use std::io::Write;

    use yambaru_core::geometry::{Point, Rect, Size};

    use super::{attach, pixel, workspace};

    async fn capture(session: &mut Session) -> Export {
        session.fixture_export(0).unwrap();
        ready(session).await;
        session.take_export().unwrap().unwrap()
    }

    workspace::render(1, async |session| {
        session
            .configure_graphics(GraphicsConfig {
                effect: Some(Program::bundled().unwrap()),
                private_apps: vec!["Vault".into()],
                ..GraphicsConfig::default()
            })
            .unwrap();
        session.fixture_time(0);
        session.input(TestInput::Motion(540., 410., 1));

        // The top half is white and the bottom half is black. At y=240
        // only the preceding 2x2 block contributes white to the blur.
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[255; 64 * 32 * 4]).unwrap();
        file.set_len(64 * 64 * 4).unwrap();
        let (conn, queue, client, root) = attach(session, &file);
        let top = client.toplevel.as_ref().unwrap();
        top.set_app_id("Vault".into());
        client.attach_buffer(&queue.handle(), &root, &file);
        conn.flush().unwrap();
        workspace::settle(session).await;
        let target = session.state.focused_target().unwrap();
        session
            .workspace_float(
                target.placement,
                Some(Rect {
                    origin: Point { x: 288, y: 208 },
                    size: Size::new(64, 64).unwrap(),
                }),
            )
            .unwrap();
        workspace::settle(session).await;

        // Dispatch just the metadata, then present an unrelated cursor move.
        top.set_app_id("Public".into());
        conn.flush().unwrap();
        workspace::settle(session).await;
        session.input(TestInput::Motion(500., 410., 2));
        let frame = wait(session, 0).await;
        let bright = pixel(session, 0, 320, 224)[0];
        let edge = pixel(session, 0, 320, 240)[0];
        let dark = pixel(session, 0, 320, 256)[0];
        assert!(bright > 210);
        assert!(edge.saturating_sub(dark) > 30 && bright.saturating_sub(edge) > 30);
        assert!(session.flip(frame, session.state.started.elapsed(), frame.frame));

        let masked = capture(session).await;
        let tint = sample(&masked, 400, 240);
        assert!(tint[0] > 40 && tint[0] > tint[2]);
        assert_eq!(sample(&masked, 320, 224), tint);
        assert_eq!(sample(&masked, 320, 240), tint);
        assert!(sample(&masked, 500, 410)[0] > 235);

        // Repaint exactly the same bytes under the public ID.
        client.attach_buffer(&queue.handle(), &root, &file);
        conn.flush().unwrap();
        workspace::settle(session).await;
        let public = capture(session).await;
        assert!(sample(&public, 320, 224)[0] > 210);
        let filtered = sample(&public, 320, 240)[0];
        let dark = sample(&public, 320, 256);
        assert_eq!(dark, sample(&public, 400, 240));
        assert!(filtered.saturating_sub(dark[0]) > 30 && filtered < 200);

        // Tightening the live ID must mask even this confirmed public frame.
        top.set_app_id("Vault".into());
        conn.flush().unwrap();
        session.dispatch().unwrap();
        let restricted = capture(session).await;
        assert_eq!(sample(&restricted, 320, 240), sample(&restricted, 400, 240));
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn workspace_export_and_damage_follow_only_the_confirmed_generation() {
    use yambaru_color::style::Style;

    use crate::{SceneProfile, Timing, WindowConfig};

    let icd = std::env::var("VK_DRIVER_FILES").unwrap();
    assert!(icd.contains("lvp_icd") && !icd.contains(':'));
    Runtime::new().unwrap().block_on(async {
        timeout(Duration::from_secs(5), async {
            let dir = tempfile::tempdir().unwrap();
            let socket = ListeningSocket::bind_absolute(dir.path().join("workspace")).unwrap();
            let mut session = Session::create(socket, "seat0", || {}).unwrap();
            let renderer = Renderer::new(None).unwrap();
            assert!(renderer.device_name().contains("llvmpipe"));
            session.enable_gpu(renderer, None).unwrap();
            session.state.enable_render_workspaces().unwrap();
            session.add_render_workspace(0).unwrap();
            session.workspace_time(Duration::ZERO).unwrap();
            let windows = |opacity| {
                Some(WindowConfig {
                    profile: SceneProfile {
                        timing: Timing::REDUCED,
                        style: Style {
                            opacity,
                            ..Style::default()
                        },
                    },
                    ..WindowConfig::default()
                })
            };
            session
                .configure_scene(GraphicsConfig::default(), windows(255))
                .unwrap();
            session.input(TestInput::Motion(36., 34., 1));
            let first = wait(&mut session, 0).await;
            assert_eq!(session.workspace_gpu_damage(0), None);
            assert!(session.flip(first, Duration::ZERO, 1));
            let full = Some([0, 0, 640, 480]);
            assert_eq!(session.workspace_gpu_damage(0), full);

            session.input(TestInput::Motion(110., 34., 2));
            let queued = wait(&mut session, 0).await;
            session.fixture_export(0).unwrap();
            ready(&mut session).await;
            assert!(session.fail(queued));
            assert!(!session.flip(queued, Duration::from_millis(16), 2));
            assert_eq!(session.workspace_gpu_damage(0), full);
            assert_eq!(
                session
                    .configure_scene(GraphicsConfig::default(), windows(0))
                    .unwrap_err()
                    .kind(),
                ErrorKind::InvalidInput
            );
            let image = session.take_export().unwrap().unwrap();
            assert!((243..=246).contains(&sample(&image, 36, 34)[0]));
            assert_eq!(sample(&image, 110, 34), [0, 0, 0, 255]);

            let fresh = wait(&mut session, 0).await;
            assert!(session.flip(fresh, Duration::from_millis(32), 3));
            session.fixture_export(0).unwrap();
            ready(&mut session).await;
            let image = session.take_export().unwrap().unwrap();
            assert_eq!(sample(&image, 36, 34), [0, 0, 0, 255]);
            assert!((243..=246).contains(&sample(&image, 110, 34)[0]));

            session.input(TestInput::Motion(180., 34., 3));
            let stale = wait(&mut session, 0).await;
            session.fixture_export(0).unwrap();
            session.input(TestInput::RemoveOutput(0));
            session.add_render_workspace(0).unwrap();
            revoked(&mut session);
            assert_eq!(session.workspace_gpu_damage(0), None);
            assert!(!session.flip(stale, Duration::from_millis(48), 4));
            let replacement = wait(&mut session, 0).await;
            assert_ne!(replacement.generation, stale.generation);
            assert!(session.flip(replacement, Duration::from_millis(64), 5));
            assert_eq!(session.workspace_gpu_damage(0), full);
            session.drain().await.unwrap();
        })
        .await
        .unwrap();
    });
}

async fn exercise() {
    let dir = tempfile::tempdir().unwrap();
    let socket = ListeningSocket::bind_absolute(dir.path().join("private")).unwrap();
    let mut session = Session::create(socket, "seat0", || {}).unwrap();
    assert_eq!(
        session.request_export("test").unwrap_err().kind(),
        ErrorKind::Unsupported
    );
    let renderer = Renderer::new(None).unwrap();
    assert!(renderer.device_name().contains("llvmpipe"));
    session
        .configure_graphics(GraphicsConfig {
            effect: Some(Program::bundled().unwrap()),
            ..GraphicsConfig::default()
        })
        .unwrap();
    session.enable_gpu(renderer, None).unwrap();
    session.fixture_time(0);
    let head = session.state.output(0, (0, 0).into(), 1., (96, 80));
    session.add_gpu_output(0, head).unwrap();
    session
        .fixture_target(0, Target::hdr10(203, 1000).unwrap())
        .unwrap();
    let first = wait(&mut session, 0).await;
    assert_eq!(
        session.fixture_export(0).unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
    assert!(session.flip(first, Duration::ZERO, 1));
    assert!(session.take_export().is_none());

    // Keep a PQ flip pending while a newer pointer placement is exported.
    session.input(TestInput::Motion(12., 12., 1));
    let queued = wait(&mut session, 0).await;
    session.fixture_export(0).unwrap();
    assert_eq!(
        session.fixture_export(0).unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
    session.input(TestInput::Motion(80., 12., 2));
    ready(&mut session).await;
    let image = session.take_export().unwrap().unwrap();
    assert_eq!(
        (image.width, image.height, image.bgra.len()),
        (96, 80, 96 * 80 * 4)
    );
    assert_eq!(sample(&image, 12, 12), [0, 0, 0, 255]);
    assert!((243..=246).contains(&sample(&image, 80, 12)[0]));
    assert_eq!(session.pending_target(0), Some(queued));
    assert_eq!(session.last_flip(0).unwrap().0, first);
    assert!(session.take_export().is_none());

    session.fixture_time(750);
    session.fixture_export(0).unwrap();
    ready(&mut session).await;
    let later = session.take_export().unwrap().unwrap();
    assert!(sample(&later, 40, 40)[0] > sample(&image, 40, 40)[0]);
    assert_eq!(sample(&later, 80, 12), sample(&image, 80, 12));

    // A completed but uncollected result is still revocable. Replacing a
    // policy or removing a source never leaves old pixels for a future turn.
    session.fixture_export(0).unwrap();
    ready(&mut session).await;
    session
        .configure_graphics(GraphicsConfig::default())
        .unwrap();
    revoked(&mut session);
    session.fixture_export(0).unwrap();
    session.dispatch().unwrap();
    session.input(TestInput::RemoveOutput(0));
    let replacement = session.state.output(0, (0, 0).into(), 1., (32, 32));
    session.add_gpu_output(0, replacement).unwrap();
    revoked(&mut session);
    assert!(!session.flip(queued, Duration::from_millis(20), 2));
    let fresh = wait(&mut session, 0).await;
    assert_ne!(fresh.generation, queued.generation);
    assert!(session.flip(fresh, Duration::from_millis(30), 3));
    session.fixture_export(0).unwrap();
    ready(&mut session).await;
    let new = session.take_export().unwrap().unwrap();
    assert_eq!((new.width, new.height), (32, 32));
    session.fixture_export(0).unwrap();
    session.drain().await.unwrap();
    revoked(&mut session);
}
