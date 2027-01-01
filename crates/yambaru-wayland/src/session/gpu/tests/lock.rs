use std::io::{ErrorKind, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use compio::runtime::Runtime;
use compio::time::timeout;
use wayland_client::protocol::{wl_output, wl_registry, wl_shm, wl_surface};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1;
use wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_surface_v1 as surface, ext_session_lock_v1 as lock,
};
use wayland_server::ListeningSocket;
use yambaru_color::Kind;
use yambaru_core::control::Role;
use yambaru_render::Renderer;
use yambaru_render::effects::Program;

use super::{Client, Session, TestInput, attach, export, pixel, sync, wait, workspace};
use crate::GraphicsConfig;
use crate::keyboard::Profile;
use crate::session::tests::receive;

#[derive(Default)]
pub(super) struct Locker {
    manager: Option<ExtSessionLockManagerV1>,
    output: Option<wl_output::WlOutput>,
    configured: Option<(u32, u32)>,
    locked: bool,
}

impl Locker {
    pub(super) fn bind(
        &mut self,
        registry: &wl_registry::WlRegistry,
        name: u32,
        interface: &str,
        qh: &QueueHandle<Client>,
    ) {
        match interface {
            "ext_session_lock_manager_v1" => self.manager = Some(registry.bind(name, 1, qh, ())),
            "wl_output" => self.output = Some(registry.bind(name, 1, qh, ())),
            _ => (),
        }
    }
}

delegate_noop!(Client: ignore ExtSessionLockManagerV1);
delegate_noop!(Client: ignore wl_output::WlOutput);

impl Dispatch<lock::ExtSessionLockV1, ()> for Client {
    fn event(
        client: &mut Self,
        _: &lock::ExtSessionLockV1,
        event: lock::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        assert!(matches!(event, lock::Event::Locked));
        let locker = client.locker.as_mut().unwrap();
        assert!(!locker.locked);
        locker.locked = true;
    }
}

impl Dispatch<surface::ExtSessionLockSurfaceV1, ()> for Client {
    fn event(
        client: &mut Self,
        surface: &surface::ExtSessionLockSurfaceV1,
        event: surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let surface::Event::Configure {
            serial,
            width,
            height,
        } = event
        else {
            panic!("unexpected lock surface event");
        };
        surface.ack_configure(serial);
        client.locker.as_mut().unwrap().configured = Some((width, height));
    }
}

fn exercise(test: impl AsyncFnOnce(&mut Session, &Connection, &wl_surface::WlSurface)) {
    let icd = std::env::var("VK_DRIVER_FILES").unwrap();
    assert!(icd.contains("lvp_icd") && !icd.contains(':'));
    Runtime::new().unwrap().block_on(async {
        timeout(Duration::from_secs(5), async {
            let dir = tempfile::tempdir().unwrap();
            let socket = ListeningSocket::bind_absolute(dir.path().join("gpu-lock")).unwrap();
            let mut session = Session::create(socket, "seat0", || {}).unwrap();
            let renderer = Renderer::new(None).unwrap();
            assert!(renderer.device_name().contains("llvmpipe"));
            session.enable_gpu(renderer, None).unwrap();
            session.state.enable_render_workspaces().unwrap();
            session.add_render_workspace(0).unwrap();
            session.workspace_time(Duration::ZERO).unwrap();
            session
                .configure_graphics(GraphicsConfig {
                    effect: Some(Program::bundled().unwrap()),
                    ..GraphicsConfig::default()
                })
                .unwrap();
            session.fixture_time(750);
            let mut file = tempfile::tempfile().unwrap();
            file.write_all(&[0xad; 16384]).unwrap();
            let (conn, _queue, _client, surface) = attach(&mut session, &file);
            workspace::settle(&mut session).await;
            test(&mut session, &conn, &surface).await;
            session.drain().await.unwrap();
        })
        .await
        .unwrap();
    });
}

fn blocked(session: &mut Session) {
    assert!(session.locked());
    assert_eq!(
        session.fixture_export(0).unwrap_err().kind(),
        ErrorKind::PermissionDenied
    );
    assert_eq!(
        session.request_export("test").unwrap_err().kind(),
        ErrorKind::PermissionDenied
    );
}

fn frame_pixels(bytes: &[u8]) -> &[[u8; 4]] {
    assert_eq!(bytes.len(), 640 * 480 * 4);
    bytes.as_chunks::<4>().0
}

fn black(session: &Session) {
    let (_, bytes) = session.resolved(0, Kind::Sdr).unwrap();
    assert!(frame_pixels(bytes).iter().all(|p| *p == [0, 0, 0, 255]));
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn pin_survives_another_clients_fullscreen_but_never_the_lock_cover() {
    workspace::render_desktop(async |session| {
        session.install_keyboard(Profile::desktop().prepare().unwrap());
        workspace::unshaded(session);
        session.input(TestInput::Motion(580., 410., 1));
        let mut white = tempfile::tempfile().unwrap();
        white.write_all(&[255; 16384]).unwrap();
        let _pin = attach(session, &white);
        workspace::settle(session).await;
        for (i, code) in [125, 20, 20, 125].into_iter().enumerate() {
            session.input(TestInput::Key(code, i < 2, 10 + i as u32));
        }
        workspace::settle(session).await;

        let mut gray = tempfile::tempfile().unwrap();
        gray.write_all(&[173; 16384]).unwrap();
        let (conn, _queue, app, _root) = attach(session, &gray);
        workspace::settle(session).await;
        app.toplevel.as_ref().unwrap().set_fullscreen(None);
        conn.flush().unwrap();
        let full = wait(session, 0).await;
        // The retained fullscreen square spans x=80..560. The centered
        // 64x64 pin must occlude it without hiding either side.
        for (x, expected) in [(160, 173), (320, 255), (480, 173)] {
            let [b, g, r, a] = pixel(session, 0, x, 240);
            assert_eq!([g, r, a], [b, b, 255]);
            assert!(b.abs_diff(expected) <= 1, "x={x}: {b} vs {expected}");
        }
        assert!(session.flip(full, session.state.started.elapsed(), full.frame));

        assert!(session.request_lock());
        let rejected = wait(session, 0).await;
        black(session);
        assert!(session.fail(rejected));
        assert!(!session.lock_covered());
        blocked(session);
        let retry = wait(session, 0).await;
        black(session);
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
        assert!(session.lock_covered());
        blocked(session);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn scratchpad_needs_a_confirmed_summon_over_fullscreen_and_stays_below_lock() {
    workspace::render_desktop(async |session| {
        session.install_keyboard(Profile::desktop().prepare().unwrap());
        // Sample the actual slot edges, not a ring or drop shadow.
        session
            .set_workspace_scene(crate::SceneProfile {
                timing: crate::Timing::REDUCED,
                style: crate::Style {
                    ring: 0,
                    shadow: 0,
                    inactive_dim: 0,
                    preview_dim: 0,
                    ..Default::default()
                },
            })
            .unwrap();
        session.input(TestInput::Motion(580., 410., 1));
        let mut white = tempfile::tempfile().unwrap();
        white.write_all(&[255; 16384]).unwrap();
        let (conn, mut queue, mut app, root) = attach(session, &white);
        app.seat.as_ref().unwrap().get_keyboard(&queue.handle(), ());
        conn.flush().unwrap();
        workspace::settle(session).await;
        receive(&mut queue, &mut app);
        assert_eq!(app.focused.as_ref(), Some(&root));
        let (head, owner) = session.workspace_keyboard().unwrap();
        let pad = owner.unwrap();

        for (i, code) in [125, 42, 12, 12, 42, 125].into_iter().enumerate() {
            session.input(TestInput::Key(code, i < 3, 10 + i as u32));
        }
        let hidden = wait(session, 0).await;
        assert!(pixel(session, 0, 160, 240)[0] < 128);
        assert!(session.flip(hidden, session.state.started.elapsed(), hidden.frame));
        workspace::settle(session).await;
        receive(&mut queue, &mut app);
        assert_eq!(app.focused, None);
        assert_eq!(session.displayed_role(pad), None);

        let mut gray = tempfile::tempfile().unwrap();
        gray.write_all(&[173; 16384]).unwrap();
        let (other, _queue, background, _root) = attach(session, &gray);
        workspace::settle(session).await;
        background.toplevel.as_ref().unwrap().set_fullscreen(None);
        other.flush().unwrap();
        let full = wait(session, 0).await;
        assert!(pixel(session, 0, 320, 240)[0].abs_diff(173) <= 1);
        assert!(session.flip(full, session.state.started.elapsed(), full.frame));
        workspace::settle(session).await;

        let toggle = |s: &mut Session, time: u32| {
            for (i, code) in [125, 12, 12, 125].into_iter().enumerate() {
                s.input(TestInput::Key(code, i < 2, time + i as u32));
            }
        };
        let shown = |s: &Session| {
            // The retained 64x64 pad covers only the center of fullscreen.
            for (x, expected) in [(287, 173), (288, 255), (320, 255), (351, 255), (352, 173)] {
                let [b, g, r, a] = pixel(s, 0, x, 240);
                assert_eq!([g, r, a], [b, b, 255]);
                assert!(b.abs_diff(expected) <= 1, "x={x}: {b} vs {expected}");
            }
        };
        let mut pending = |s: &mut Session| {
            shown(s);
            conn.display().sync(&queue.handle(), ());
            conn.flush().unwrap();
            s.dispatch().unwrap();
            receive(&mut queue, &mut app);
            assert_eq!(app.focused, None);
            assert_eq!(s.displayed_role(pad), None);
            assert_ne!(s.workspace_keyboard(), Some((head, Some(pad))));
        };
        toggle(session, 20);
        let rejected = wait(session, 0).await;
        pending(session);
        assert!(session.fail(rejected));
        assert_eq!(session.displayed_role(pad), None);
        assert_ne!(session.workspace_keyboard(), Some((head, Some(pad))));
        let retry = wait(session, 0).await;
        pending(session);
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
        let mut confirmed = async |s: &mut Session| {
            assert_eq!(s.displayed_role(pad), Some(Role::Owner));
            assert_eq!(s.workspace_keyboard(), Some((head, Some(pad))));
            conn.display().sync(&queue.handle(), ());
            conn.flush().unwrap();
            workspace::settle(s).await;
            receive(&mut queue, &mut app);
            assert_eq!(app.focused.as_ref(), Some(&root));
            app.focus_edges
        };
        let edges = confirmed(session).await;

        // Reverse the dismissal while the fullscreen-only frame awaits its
        // flip. Rejecting it must not lose the recall or cause a keyboard
        // leave/enter.
        toggle(session, 30);
        let hide = wait(session, 0).await;
        assert!(pixel(session, 0, 320, 240)[0].abs_diff(173) <= 1);
        toggle(session, 40);
        assert!(session.fail(hide));
        let replacement = wait(session, 0).await;
        shown(session);
        assert!(session.flip(
            replacement,
            session.state.started.elapsed(),
            replacement.frame
        ));
        assert_eq!(confirmed(session).await, edges);

        assert!(session.request_lock());
        let cover = wait(session, 0).await;
        black(session);
        assert!(session.flip(cover, session.state.started.elapsed(), cover.frame));
        assert!(session.lock_covered());
        blocked(session);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn mixed_desktop_lock_needs_both_covers_and_a_fresh_cover_after_pq_loss() {
    workspace::render_desktop(async |session| {
        session.add_render_workspace(1).unwrap();
        session
            .fixture_target(0, yambaru_color::Target::hdr10(203, 1000).unwrap())
            .unwrap();
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[255; 16384]).unwrap();
        let _client = attach(session, &file);
        workspace::settle(session).await;

        assert!(session.request_lock());
        let hdr = wait(session, 0).await;
        let sdr = wait(session, 1).await;
        let (_, bytes) = session.resolved(0, Kind::Hdr10).unwrap();
        assert!(
            frame_pixels(bytes)
                .iter()
                .all(|p| u32::from_le_bytes(*p) & 0x3fff_ffff == 0)
        );
        let (_, bytes) = session.resolved(1, Kind::Sdr).unwrap();
        assert!(
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| *p == [0, 0, 0, 255])
        );
        assert!(session.flip(sdr, Duration::from_millis(30), 2));
        assert!(!session.lock_covered());
        assert!(session.flip(hdr, Duration::from_millis(40), 2));
        assert!(session.lock_covered());
        let interval = session.lock_interval().unwrap();

        session
            .fixture_target(0, yambaru_color::Target::SDR)
            .unwrap();
        assert!(!session.lock_covered());
        blocked(session);
        let rejected = wait(session, 0).await;
        black(session);
        assert!(session.fail(rejected));
        assert!(!session.lock_covered());
        let retry = wait(session, 0).await;
        black(session);
        assert!(session.flip(retry, Duration::from_millis(70), 3));
        assert!(session.lock_covered());
        assert_eq!(session.lock_interval(), Some(interval));
        blocked(session);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn accepted_desktop_and_ready_export_cannot_cross_lock_or_replug() {
    exercise(async |session, conn, surface| {
        let mut queue = conn.new_event_queue();
        let qh = queue.handle();
        let mut client = Client::default();
        conn.display().get_registry(&qh, ());
        sync(session, conn, &mut queue, &mut client);
        let previous = session.last_flip(0).unwrap().0;
        surface.frame(&qh, 9);
        client
            .presentation
            .as_ref()
            .unwrap()
            .feedback(surface, &qh, 9);
        surface.commit();
        conn.flush().unwrap();
        session.input(TestInput::Motion(300., 380., 1));
        let stale = wait(session, 0).await;
        let (_, desktop) = session.resolved(0, Kind::Sdr).unwrap();
        assert!(frame_pixels(desktop).iter().any(|p| p[0] > 128));
        session.fixture_export(0).unwrap();
        export::ready(session).await;

        // No dispatch between lock and collection or between lock and the
        // old controller receipt. Neither path may publish the desktop.
        assert!(session.request_lock());
        blocked(session);
        export::revoked(session);
        assert!(!session.flip(stale, Duration::from_millis(20), 2));
        assert_eq!(session.last_flip(0).unwrap().0, previous);
        let fallback = wait(session, 0).await;
        black(session);
        assert!(session.fail(fallback));
        let retry = wait(session, 0).await;
        assert_ne!(retry, fallback);
        black(session);
        assert!(session.flip(retry, Duration::from_millis(40), 3));
        assert!(sync(session, conn, &mut queue, &mut client).is_empty());
        assert!(
            client
                .feedback
                .iter()
                .all(|(_, sequence)| sequence.is_none())
        );
        assert_eq!(session.workspace_gpu_damage(0), None);

        session.input(TestInput::RemoveOutput(0));
        session.add_render_workspace(0).unwrap();
        let replacement = wait(session, 0).await;
        assert_ne!(replacement.generation, retry.generation);
        assert!(!session.flip(retry, Duration::from_millis(50), 4));
        black(session);
        assert!(session.flip(replacement, Duration::from_millis(60), 5));
        blocked(session);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn unsent_desktop_retires_before_shm_cover_and_fresh_unlock() {
    exercise(async |session, _, _| {
        // Stop precisely between Vulkan submission and checking its fence,
        // independent of how quickly this software driver completes it.
        session.fixture_time(500);
        let clock = session.state.effect_clock();
        let gpu = session.gpu.as_mut().unwrap();
        gpu.revision += 1;
        let head = &mut gpu.heads[0];
        let now = head.next.max(Instant::now());
        head.schedule(gpu.epoch, gpu.revision, now).unwrap();
        let (unsent, deadline) = head.queue.due(now).unwrap();
        head.compose(
            &mut session.state,
            unsent,
            deadline,
            &gpu.cursor,
            clock,
            Default::default(),
        )
        .unwrap();
        assert_eq!(session.state.head(0).queued.rendering, Some(unsent));
        session.fixture_export(0).unwrap();
        assert!(session.request_lock());
        let (server, peer) = UnixStream::pair().unwrap();
        session.admit_locker(server).unwrap();
        let conn = Connection::from_socket(peer).unwrap();
        let mut queue = conn.new_event_queue();
        let qh = queue.handle();
        let mut client = Client {
            locker: Some(Locker::default()),
            ..Client::default()
        };
        conn.display().get_registry(&qh, ());
        sync(session, &conn, &mut queue, &mut client);
        assert!(session.gpu.as_ref().unwrap().export_ready());
        export::revoked(session);
        let manager = client.locker.as_ref().unwrap().manager.as_ref().unwrap();
        let lock = manager.lock(&qh, ());
        sync(session, &conn, &mut queue, &mut client);
        let fallback = wait(session, 0).await;
        assert_ne!(fallback, unsent);
        black(session);
        assert!(!client.locker.as_ref().unwrap().locked);
        assert!(session.flip(fallback, Duration::from_millis(20), 2));
        sync(session, &conn, &mut queue, &mut client);
        let locker = client.locker.as_ref().unwrap();
        assert!(locker.locked);
        let root = client.compositor.as_ref().unwrap().create_surface(&qh, ());
        let indicator = client.compositor.as_ref().unwrap().create_surface(&qh, ());
        let child = client
            .sub
            .as_ref()
            .unwrap()
            .get_subsurface(&indicator, &root, &qh, ());
        child.set_position(104, 300);
        let _role = lock.get_lock_surface(&root, locker.output.as_ref().unwrap(), &qh, ());
        sync(session, &conn, &mut queue, &mut client);
        assert_eq!(client.locker.as_ref().unwrap().configured, Some((640, 480)));

        // Top: half-alpha premultiplied white. Bottom: transparent, over
        // the bright desktop. Only black is permissible underneath either.
        const BYTES: usize = 640 * 480 * 4;
        let mut file = tempfile::tempfile().unwrap();
        file.set_len(BYTES as u64).unwrap();
        file.write_all(&vec![128; BYTES / 2]).unwrap();
        let pool = client
            .shm
            .as_ref()
            .unwrap()
            .create_pool(file.as_fd(), BYTES as i32, &qh, ());
        let buffer = pool.create_buffer(0, 640, 480, 640 * 4, wl_shm::Format::Argb8888, &qh, ());
        let tile = pool.create_buffer(0, 8, 8, 32, wl_shm::Format::Xrgb8888, &qh, ());
        indicator.attach(Some(&tile), 0, 0);
        indicator.damage(0, 0, 8, 8);
        indicator.frame(&qh, 10);
        indicator.commit();
        root.attach(Some(&buffer), 0, 0);
        root.damage(0, 0, 640, 480);
        root.frame(&qh, 11);
        client
            .presentation
            .as_ref()
            .unwrap()
            .feedback(&root, &qh, 11);
        root.commit();
        buffer.destroy();
        conn.flush().unwrap();
        let ui = wait(session, 0).await;
        let (_, pixels) = session.resolved(0, Kind::Sdr).unwrap();
        let (white, transparent) = frame_pixels(pixels).split_at(640 * 240);
        // sRGB OETF(128/255) = 188, with one code of quantization latitude.
        assert!(
            white
                .iter()
                .all(|p| p[3] == 255 && p[..3].iter().all(|c| (187..=189).contains(c)))
        );
        for (index, &pixel) in transparent.iter().enumerate() {
            let (x, y) = (index % 640, 240 + index / 640);
            if (104..112).contains(&x) && (300..308).contains(&y) {
                assert_eq!(pixel, [128, 128, 128, 255]);
            } else {
                assert_eq!(pixel, [0, 0, 0, 255]);
            }
        }
        assert!(sync(session, &conn, &mut queue, &mut client).is_empty());
        assert!(client.feedback.is_empty());
        assert!(session.flip(ui, Duration::from_millis(40), 3));
        let mut done = sync(session, &conn, &mut queue, &mut client);
        done.sort_unstable();
        assert_eq!(done, [(10, 40), (11, 40)]);
        assert_eq!(client.feedback, [(11, Some(3))]);
        blocked(session);

        // The role survives standby but even an unchanged UI has to be
        // presented again. A failed wake frame cannot restore the keyboard.
        let interval = session.lock_interval().unwrap();
        assert!(session.locker_ready());
        session.state.invalidate_lock_output(0);
        assert!(!session.lock_covered());
        assert!(!session.locker_ready());
        let wake = wait(session, 0).await;
        assert!(session.fail(wake));
        let retry = wait(session, 0).await;
        assert!(!session.locker_ready());
        let (_, pixels) = session.resolved(0, Kind::Sdr).unwrap();
        assert_eq!(&pixels[(300 * 640 + 104) * 4..][..4], &[128, 128, 128, 255]);
        assert!(session.flip(retry, Duration::from_millis(45), 4));
        session.dispatch().unwrap();
        assert_eq!(session.lock_interval(), Some(interval));
        assert!(session.locker_ready());
        blocked(session);

        // The old root resource is gone, but the immutable texture survives.
        // A synchronized update waits for a parent commit without an attach.
        let next = pool.create_buffer(0, 8, 8, 32, wl_shm::Format::Argb8888, &qh, ());
        indicator.attach(Some(&next), 0, 0);
        indicator.damage(0, 0, 8, 8);
        indicator.frame(&qh, 12);
        indicator.commit();
        assert!(sync(session, &conn, &mut queue, &mut client).is_empty());
        root.frame(&qh, 13);
        root.commit();
        conn.flush().unwrap();
        let update = wait(session, 0).await;
        let (_, pixels) = session.resolved(0, Kind::Sdr).unwrap();
        let tile_start = (300 * 640 + 104) * 4;
        assert_eq!(&pixels[tile_start..tile_start + 4], &pixels[..4]);
        assert!((187..=189).contains(&pixels[0]));
        assert!(session.flip(update, Duration::from_millis(50), 5));
        let mut done = sync(session, &conn, &mut queue, &mut client);
        done.sort_unstable();
        assert_eq!(done, [(12, 50), (13, 50)]);

        // Unlock before a UI flip cannot promote it or revive old history.
        root.frame(&qh, 14);
        root.commit();
        conn.flush().unwrap();
        let stale = wait(session, 0).await;
        lock.unlock_and_destroy();
        conn.flush().unwrap();
        session.dispatch().unwrap();
        assert!(!session.state.covering());
        blocked(session);
        assert!(!session.flip(stale, Duration::from_millis(60), 6));
        let restored = wait(session, 0).await;
        blocked(session);
        let (_, desktop) = session.resolved(0, Kind::Sdr).unwrap();
        assert!(frame_pixels(desktop).iter().any(|p| p[0] > 128));
        assert!(session.flip(restored, Duration::from_millis(80), 7));
        session.dispatch().unwrap();
        assert!(!session.locked());
        assert_eq!(session.workspace_gpu_damage(0), Some([0, 0, 640, 480]));
        session.fixture_export(0).unwrap();
        export::ready(session).await;
        let desktop = session.take_export().unwrap().unwrap();
        assert!(frame_pixels(&desktop.bgra).iter().any(|p| p[0] > 128));
    });
}
