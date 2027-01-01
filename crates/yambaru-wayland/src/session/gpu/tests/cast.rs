use std::io::Write;
use std::time::Duration;

use compio::time::timeout_at;
use wayland_client::Connection;
use wayland_protocols::xdg::shell::client::xdg_toplevel::XdgToplevel;
use yambaru_color::{Calibration, Kind, Temperature};
use yambaru_core::Subscription;
use yambaru_core::control::Target;
use yambaru_core::geometry::{Point, Rect, Size};
use yambaru_kms::SignalPolicy;

use super::{Session, TestInput, attach, export, pixel, wait, workspace};
use crate::session::cast::tests::Portal;
use crate::session::native::slot::Slot;
use crate::{GraphicsConfig, OutputConfig, OutputRotation};

mod corners;
mod mirror;
mod permission;
mod ring;
mod sample;
mod window;

const BLACK: [u8; 4] = [0, 0, 0, 255];
const STAMP: Duration = Duration::new(19, 197_835_421);

pub(super) async fn receive(session: &mut Session, portal: &mut Portal) {
    loop {
        session.dispatch().unwrap();
        if portal.read(session) {
            return;
        }
        assert!(!portal.failed());
        if let Some(at) = session.deadline() {
            if let Ok(result) = timeout_at(at, session.ready()).await {
                result.unwrap();
            }
        } else {
            session.ready().await.unwrap();
        }
    }
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_preapproval_flip_cannot_start_the_stream_or_revoke_the_waiting_grant() {
    workspace::render(1, async |session| {
        workspace::settle(session).await;
        let mut portal = Portal::new(session);
        session.input(TestInput::Motion(400., 280., 1));
        let ordinary = wait(session, 0).await;
        portal.start(session, 0, true);
        portal.capture(session);
        assert!(session.flip(ordinary, Duration::from_secs(18), 2));
        let indicator = wait(session, 0).await;
        assert!(session.portal_attached());
        assert!(!portal.read(session));
        assert_eq!(portal.pixel(400, 280), [0; 4]);
        assert!(session.flip(indicator, STAMP, 3));
        receive(session, &mut portal).await;
        assert_eq!(portal.presented(), Some(STAMP));
        assert!(portal.pixel(400, 280)[0] > 235);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn cast_needs_its_own_indicator_flip_and_does_not_consume_the_cli_export() {
    workspace::render(1, async |session| {
        session.input(TestInput::Motion(400., 280., 1));
        workspace::settle(session).await;
        let mut portal = Portal::new(session);
        portal.start(session, 0, false);
        portal.capture(session);
        let stale = wait(session, 0).await;
        assert!(!portal.read(session));
        assert_eq!(portal.pixel(400, 280), [0; 4]);
        portal.close(session);
        assert_eq!(portal.pixel(400, 280), BLACK);
        portal.start(session, 0, true);
        portal.capture(session);
        // The desktop flipped, not the replacement's indicator. Keep the
        // broker up while refusing to publish either grant's pixels.
        assert!(session.flip(stale, Duration::from_secs(18), 2));
        assert!(session.portal_attached());
        assert!(session.state.next_cast().is_none());
        assert_eq!(portal.presented(), None);

        let fresh = wait(session, 0).await;
        let [blue, green, red, _] = pixel(session, 0, 0, 240);
        assert!(red > 220 && green < 32 && blue < 80);
        assert!(!portal.read(session));
        assert_eq!(portal.pixel(400, 280), [0; 4]);
        assert!(session.flip(fresh, STAMP, 3));
        assert_eq!(session.workspace_gpu_damage(0), Some([0, 0, 640, 480]));
        session.fixture_export(0).unwrap();
        export::ready(session).await;
        let cli = session.take_export().unwrap().unwrap();
        receive(session, &mut portal).await;
        assert_eq!(portal.presented(), Some(STAMP));
        assert!(portal.pixel(400, 280)[0] > 235);
        assert_eq!(portal.pixel(0, 240), BLACK);
        let offset = (280 * 640 + 400) * 4;
        assert_eq!(&cli.bgra[offset..offset + 4], &portal.pixel(400, 280));
        assert_eq!(&cli.bgra[240 * 640 * 4..][..4], &BLACK);
        assert!(session.take_export().is_none());
        assert_eq!(session.last_flip(0).unwrap().0, fresh);

        session.input(TestInput::Motion(520., 280., 2));
        let accepted = wait(session, 0).await;
        portal.capture(session);
        session.fixture_export(0).unwrap();
        assert!(session.request_lock());
        assert!(!session.flip(accepted, Duration::from_secs(20), 4));
        assert!(!session.portal_attached());
        assert_eq!(portal.pixel(520, 280), BLACK);
        export::revoked(session);
        let cover = wait(session, 0).await;
        let (_, image) = session.resolved(0, Kind::Sdr).unwrap();
        let (pixels, tail) = image.as_chunks::<4>();
        assert!(tail.is_empty());
        assert_eq!(pixels.len(), 640 * 480);
        assert!(pixels.iter().all(|pixel| *pixel == BLACK));
        assert!(session.flip(cover, Duration::from_secs(21), 5));
        assert_eq!(portal.pixel(520, 280), BLACK);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_late_neutral_flip_cannot_reuse_old_display_pixels_or_retint_a_stream() {
    workspace::render_desktop(async |session| {
        session.input(TestInput::Motion(400., 280., 1));
        workspace::settle(session).await;
        let mut portal = Portal::new(session);
        portal.start(session, 0, true);
        let old = wait(session, 0).await;
        let white = pixel(session, 0, 400, 280);
        assert!(white[..3].iter().all(|v| *v >= 254));
        // The indicator is already queued. Changing the monitor must not
        // revoke it, require client damage or republish color feedback.
        let warm = Temperature::new(3200).unwrap();
        session
            .gpu
            .as_mut()
            .unwrap()
            .set_temperature(&mut session.state, 0, warm);
        assert!(session.flip(old, STAMP, old.frame));
        let adjusted = wait(session, 0).await;
        let [b, g, r, _] = pixel(session, 0, 400, 280);
        assert!(b < g && g < r && r == white[2]);
        assert!(session.flip(adjusted, STAMP, adjusted.frame));
        assert_eq!(session.workspace_gpu_damage(0), Some([0, 0, 640, 480]));
        portal.capture(session);
        receive(session, &mut portal).await;
        let capture = portal.pixel(400, 280);
        assert!(capture[..3].iter().all(|v| v.abs_diff(245) <= 1));

        session
            .fixture_target(0, yambaru_color::Target::SDR)
            .unwrap();
        let restored = wait(session, 0).await;
        assert_eq!(pixel(session, 0, 400, 280), white);
        assert!(session.flip(restored, STAMP, restored.frame));
        assert!(session.portal_attached());
        assert_eq!(session.workspace_gpu_damage(0), Some([0, 0, 640, 480]));
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_late_flip_and_a_rejected_calibration_keep_the_share_and_resolve_again() {
    workspace::render_desktop(async |session| {
        session.input(TestInput::Motion(540., 410., 1));
        workspace::settle(session).await;
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[173; 16384]).unwrap();
        let _client = attach(session, &file);
        position(session).await;
        let mut portal = Portal::new(session);
        portal.start(session, 0, true);
        let original = wait(session, 0).await;
        let neutral = pixel(session, 0, 48, 48);
        assert_eq!(neutral, [173, 173, 173, 255]);
        let revision = session.privacy_revision();
        let profile = Calibration::from_icc(&yambaru_color_tests::monitor([1.; 3])).unwrap();
        let config = GraphicsConfig {
            outputs: [(
                "Yambaru-0".into(),
                OutputConfig {
                    calibration: Some(profile),
                    ..Default::default()
                },
            )]
            .into(),
            ..Default::default()
        };
        // This first indicator still belongs to the old display policy. A
        // profile-only change neither revokes that grant nor waits for damage.
        session.configure_graphics(config).unwrap();
        assert!(session.flip(original, STAMP, original.frame));
        let rejected = wait(session, 0).await;
        let calibrated = pixel(session, 0, 48, 48);
        assert!(calibrated[..3].iter().all(|c| c.abs_diff(107) <= 1));
        assert!(session.fail(rejected));
        let displayed = wait(session, 0).await;
        assert_eq!(pixel(session, 0, 48, 48), calibrated);
        assert!(session.flip(displayed, STAMP, displayed.frame));
        assert_eq!(session.workspace_gpu_damage(0), Some([0, 0, 640, 480]));
        portal.capture(session);
        receive(session, &mut portal).await;
        let shared = portal.pixel(48, 48);
        assert!(shared[..3].iter().all(|v| (165..=166).contains(v)));
        let shot = capture(session).await;
        assert_eq!(shot.as_chunks::<4>().0[48 * 640 + 48], shared);
        session
            .configure_graphics(GraphicsConfig::default())
            .unwrap();
        let restored = wait(session, 0).await;
        assert_eq!(pixel(session, 0, 48, 48), neutral);
        assert!(session.flip(restored, STAMP, restored.frame));
        assert_eq!(session.workspace_gpu_damage(0), Some([0, 0, 640, 480]));
        assert_eq!(session.privacy_revision(), revision);
        assert!(session.portal_attached());
        assert!(capture(session).await == shot);
    });
}

fn monitor() -> Calibration {
    Calibration::from_icc(&yambaru_color_tests::monitor([1., 2., 4.])).unwrap()
}

fn assert_calibrated(pixel: [u8; 4]) {
    // sRGB 173 decodes to 0.4179. The monitor's inverse powers give
    // 205.02, 164.84 and 106.56 in BGR order before display dithering.
    let [b, g, r, a] = pixel;
    assert!(
        b.abs_diff(205) <= 1 && g.abs_diff(165) <= 1 && r.abs_diff(107) <= 1 && a == 255,
        "calibrated gray: {pixel:?}"
    );
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_profile_configured_before_hotplug_stays_on_its_connector_after_replug() {
    async fn present_pair(session: &mut Session, x: f64, time: u32) {
        // Move the cursor on the unprofiled head so it too has a new flip.
        session.input(TestInput::Motion(x, 410., time));
        let right = wait(session, 1).await;
        assert_calibrated(pixel(session, 1, 240, 360));
        assert!(session.flip(right, STAMP, right.frame));
        let left = wait(session, 0).await;
        let [b, g, r, a] = pixel(session, 0, 160, 240);
        assert_eq!([g, r, a], [b, b, 255]);
        assert!(b.abs_diff(173) <= 1);
        assert!(session.flip(left, STAMP, left.frame));
        workspace::settle(session).await;
    }

    workspace::render_desktop(async |session| {
        workspace::unshaded(session);
        session
            .configure_graphics(GraphicsConfig {
                outputs: [(
                    "Yambaru-1".into(),
                    OutputConfig {
                        calibration: Some(monitor()),
                        ..Default::default()
                    },
                )]
                .into(),
                ..Default::default()
            })
            .unwrap();
        let _client = attach(session, &permission::solid(173));
        workspace::settle(session).await;

        let first = session.workspace_replug(1).unwrap();
        let desktop = session.workspace_scene().unwrap().desktop();
        let window = desktop.windows().next().unwrap();
        let other = desktop.active(first).unwrap();
        session
            .workspace_subscribe(other, "patch", Subscription::Saved)
            .unwrap();
        session.workspace_share(window, "patch").unwrap();
        present_pair(session, 540., 1).await;

        // The saved preview returns without a new client commit or reload.
        session.input(TestInput::RemoveOutput(1));
        workspace::settle(session).await;
        assert_ne!(session.workspace_replug(1).unwrap(), first);
        present_pair(session, 510., 2).await;
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn rotated_output_preserves_portrait_cursor_and_capture_but_scans_out_landscape() {
    workspace::render_desktop(async |session| {
        session.input(TestInput::RemoveOutput(0));
        let mode = smithay::output::Mode {
            size: (640, 480).into(),
            refresh: 60_000,
        };
        let config = OutputConfig {
            rotation: OutputRotation::new(90).unwrap(),
            ..Default::default()
        };
        let head = session
            .state
            .map_scanout(0, "software", "Portrait", mode, &config)
            .unwrap();
        session.add_gpu_output(0, head.clone()).unwrap();
        session.input(TestInput::Motion(400., 580., 1));
        workspace::settle(session).await;
        let mut portal = Portal::new(session);
        portal.start(session, 0, true);
        portal.capture(session);
        let fresh = wait(session, 0).await;
        let cursor = pixel(session, 0, 400, 580);
        assert!(cursor[0] > 235);
        let mut raw = vec![0x55; 2592 * 480];
        let frame = session.gpu_frame(0).unwrap();
        Slot::new(&mut raw, 640, 480, 2592)
            .unwrap()
            .resolve(
                frame,
                yambaru_kms::Encoding::Sdr,
                head.current_transform(),
                None,
            )
            .unwrap();
        let offset = 79 * 2592 + 580 * 4;
        assert_eq!(raw[offset..offset + 4], cursor);
        assert!(
            raw.as_chunks::<2592>()
                .0
                .iter()
                .all(|row| row[2560..] == [0x55; 32])
        );
        assert!(session.flip(fresh, STAMP, 3));
        receive(session, &mut portal).await;
        // The SDR export maps the same 203-nit cursor to code 245, not the
        // display's full-scale white.
        let capture = portal.pixel(400, 580);
        assert!(capture[..3].iter().all(|v| v.abs_diff(245) <= 1));
        assert_eq!(capture[3], 255);
        assert_eq!(portal.pixel(479, 639), BLACK);
        assert_eq!(session.workspace_gpu_damage(0), Some([0, 0, 480, 640]));
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn hdr_desktop_rerenders_sdr_stills_and_streams_and_revokes_on_fallback() {
    workspace::render_desktop(async |session| {
        workspace::unshaded(session);
        let profile = monitor();
        let policy = |private| GraphicsConfig {
            outputs: [(
                "Yambaru-0".into(),
                OutputConfig {
                    mode: SignalPolicy::Hdr,
                    calibration: Some(profile.clone()),
                    ..Default::default()
                },
            )]
            .into(),
            private_apps: if private {
                vec!["Vault".into()]
            } else {
                vec![]
            },
            ..Default::default()
        };
        session.configure_graphics(policy(false)).unwrap();
        session.install_keyboard(crate::keyboard::Profile::desktop().prepare().unwrap());
        session.input(TestInput::Motion(540., 410., 1));
        let (conn, queue, client, surface) = attach(session, &permission::solid(255));
        client.toplevel.as_ref().unwrap().set_app_id("Vault".into());
        surface.commit();
        conn.flush().unwrap();
        position(session).await;
        let _public = attach(session, &permission::solid(173));
        workspace::settle(session).await;
        // Leave the indicator edge unobscured and both patches at 1:1.
        let public = session.state.focused_target().unwrap();
        session
            .workspace_float(
                public.placement,
                Some(Rect {
                    origin: Point { x: 128, y: 208 },
                    size: Size::new(64, 64).unwrap(),
                }),
            )
            .unwrap();
        workspace::settle(session).await;
        let (receipt, reference) = screenshot(session, 42).await;
        assert!(session.finish_screenshot(receipt));
        workspace::settle(session).await;
        let index = 48 * 640 + 48;
        let white = reference.bgra.as_chunks::<4>().0[index];
        assert!(white[..3].iter().all(|v| v.abs_diff(245) <= 1));
        let sample = 240 * 640 + 160;
        let neutral = reference.bgra.as_chunks::<4>().0[sample];
        assert!(neutral[..3].iter().all(|v| (165..=166).contains(v)));

        let pq = yambaru_color::Target::hdr10(203, 1000).unwrap();
        session.fixture_target(0, pq).unwrap();
        let shown = wait(session, 0).await;
        let (target, frame) = session.resolved(0, Kind::Hdr10).unwrap();
        assert_eq!(target, shown);
        let code = u32::from_le_bytes(frame.as_chunks::<4>().0[index]);
        let gray = u32::from_le_bytes(frame.as_chunks::<4>().0[sample]);
        for shift in [0, 10, 20] {
            assert!((593..=595).contains(&((code >> shift) & 1023)));
            // Unlike white, 84.83-nit gray distinguishes PQ from a
            // resolve that incorrectly applies the channel curves first.
            assert!((502..=504).contains(&((gray >> shift) & 1023)));
        }
        assert!(session.flip(shown, STAMP, shown.frame));
        let (receipt, hdr) = screenshot(session, 42).await;
        assert!(session.finish_screenshot(receipt));
        assert!(hdr.bgra == reference.bgra);

        session.configure_graphics(policy(true)).unwrap();
        workspace::settle(session).await;
        let (receipt, masked) = screenshot(session, 42).await;
        assert_eq!(masked.bgra.as_chunks::<4>().0[index], BLACK);
        assert_eq!(masked.bgra.as_chunks::<4>().0[sample], neutral);
        assert!(session.finish_screenshot(receipt));
        let mut portal = Portal::new(session);
        portal.start(session, 0, true);
        portal.capture(session);
        let indicator = wait(session, 0).await;
        assert!(!portal.read(session));
        let (_, frame) = session.resolved(0, Kind::Hdr10).unwrap();
        assert_eq!(u32::from_le_bytes(frame.as_chunks::<4>().0[index]), code);
        assert_eq!(u32::from_le_bytes(frame.as_chunks::<4>().0[sample]), gray);
        assert!(session.flip(indicator, STAMP, indicator.frame));
        receive(session, &mut portal).await;
        assert_eq!(portal.pixel(48, 48), BLACK);
        assert_eq!(portal.pixel(160, 240), neutral);
        assert!(
            portal.pixel(540, 410)[..3]
                .iter()
                .all(|v| v.abs_diff(245) <= 1)
        );
        assert_eq!(portal.pixel(0, 240), BLACK);

        // Change only the private float's top quarter. Reusing the last
        // successful SDR image would leave it white after the rejection.
        let mut update = tempfile::tempfile().unwrap();
        update.write_all(&[173; 4096]).unwrap();
        update.write_all(&[255; 12288]).unwrap();
        client.attach_buffer(&queue.handle(), &surface, &update);
        conn.flush().unwrap();
        session.input(TestInput::Motion(510., 410., 20));
        let rejected = wait(session, 0).await;
        let (_, frame) = session.resolved(0, Kind::Hdr10).unwrap();
        assert_eq!(
            u32::from_le_bytes(frame.as_chunks::<4>().0[24 * 640 + 48]),
            gray
        );

        // A queued request on the old signal must be wiped, not resumed
        // against the newly rendered fallback with a stale indicator.
        portal.capture(session);
        session.fallback(rejected).unwrap();
        assert!(!session.portal_attached());
        assert_eq!(portal.pixel(540, 410), BLACK);
        assert_eq!(portal.pixel(160, 240), BLACK);
        let restored = wait(session, 0).await;
        assert!(pixel(session, 0, 48, 48)[0] >= 254);
        assert_calibrated(pixel(session, 0, 48, 24));
        assert_calibrated(pixel(session, 0, 160, 240));
        assert!(session.flip(restored, STAMP, restored.frame));
        let (receipt, fallback) = screenshot(session, 42).await;
        assert!(session.finish_screenshot(receipt));
        assert!(fallback.bgra == masked.bgra);
        assert_eq!(fallback.bgra.as_chunks::<4>().0[24 * 640 + 48], BLACK);

        workspace::settle(session).await;
        let mut fresh = Portal::new(session);
        fresh.start(session, 0, true);
        fresh.capture(session);
        let indicator = wait(session, 0).await;
        assert!(!fresh.read(session));
        assert!(session.flip(indicator, STAMP, indicator.frame));
        receive(session, &mut fresh).await;
        assert_eq!(fresh.pixel(48, 48), BLACK);
        assert_eq!(fresh.pixel(48, 24), BLACK);
        assert_eq!(fresh.pixel(160, 240), neutral);
        assert_eq!(portal.pixel(160, 240), BLACK);
    });
}

async fn position(session: &mut Session) {
    workspace::settle(session).await;
    let output = session.workspace_output(0).unwrap();
    let target = session
        .workspace_scene()
        .unwrap()
        .views(output)
        .next()
        .unwrap()
        .target;
    session
        .workspace_float(
            target.placement,
            Some(Rect {
                origin: Point { x: 16, y: 16 },
                size: Size::new(64, 64).unwrap(),
            }),
        )
        .unwrap();
    workspace::settle(session).await;
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn cast_masks_the_confirmed_application_before_resolve_and_honors_cursor_opt_out() {
    workspace::render(1, async |session| {
        session
            .configure_graphics(GraphicsConfig {
                private_apps: vec!["org.test.Private".into()],
                ..GraphicsConfig::default()
            })
            .unwrap();
        session.input(TestInput::Motion(540., 410., 1));
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[173; 16384]).unwrap();
        let (conn, _queue, client, surface) = attach(session, &file);
        let top = client.toplevel.as_ref().unwrap();
        top.set_app_id("org.test.Private".into());
        surface.commit();
        conn.flush().unwrap();
        position(session).await;
        let mut portal = Portal::new(session);
        portal.start(session, 0, false);
        portal.capture(session);
        let first = wait(session, 0).await;
        assert_eq!(pixel(session, 0, 48, 48), [173, 173, 173, 255]);
        assert!(pixel(session, 0, 540, 410)[0] > 235);
        assert!(session.flip(first, STAMP, 2));
        // Loosening the live metadata cannot retroactively authorize the
        // protected texture. No later display submission has been flipped.
        top.set_app_id("org.test.Public".into());
        surface.commit();
        conn.flush().unwrap();
        // Simultaneous readbacks of the same receipt have different cursor
        // permissions. Neither path can substitute its result for the other.
        session.fixture_export(0).unwrap();
        export::ready(session).await;
        let cli = session.take_export().unwrap().unwrap();
        assert!(cli.bgra[(410 * 640 + 540) * 4] > 235);
        receive(session, &mut portal).await;
        assert_eq!(portal.pixel(48, 48), BLACK);
        assert_eq!(portal.pixel(540, 410), BLACK);
        assert_eq!(portal.presented(), Some(STAMP));

        session.input(TestInput::Motion(500., 410., 2));
        workspace::settle(session).await;
        portal.capture(session);
        receive(session, &mut portal).await;
        let public = portal.pixel(48, 48);
        assert!(public[..3].iter().all(|value| (140..=210).contains(value)));
        assert_eq!(portal.pixel(500, 410), BLACK);

        // Conversely, restricting a live app must mask even the last
        // confirmed public image while the new commit awaits its flip.
        top.set_app_id("org.test.Private".into());
        surface.commit();
        conn.flush().unwrap();
        portal.capture(session);
        receive(session, &mut portal).await;
        assert_eq!(portal.pixel(48, 48), BLACK);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn failed_public_root_upload_keeps_retained_pixels_private() {
    workspace::render(1, async |session| {
        session
            .configure_graphics(GraphicsConfig {
                private_apps: vec!["org.test.Private".into()],
                ..Default::default()
            })
            .unwrap();
        session.input(TestInput::Motion(540., 410., 1));
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[173; 16384]).unwrap();
        let (conn, queue, client, surface) = attach(session, &file);
        let top = client.toplevel.as_ref().unwrap();
        top.set_app_id("org.test.Private".into());
        surface.commit();
        conn.flush().unwrap();
        position(session).await;

        let replacement = tempfile::tempfile().unwrap();
        replacement.set_len(16384).unwrap();
        top.set_app_id("org.test.Public".into());
        client.attach_buffer(&queue.handle(), &surface, &replacement);
        conn.flush().unwrap();
        session.server.dispatch(&mut session.state).unwrap();
        session.state.buffers.drop_root_upload_source();

        // The indicator forces a fresh display plan even if the rejected
        // attachment caused no damage. The old gray image is still on screen.
        let mut portal = Portal::new(session);
        portal.start(session, 0, false);
        portal.capture(session);
        let retained = wait(session, 0).await;
        assert_eq!(pixel(session, 0, 48, 48), [173, 173, 173, 255]);
        assert!(session.flip(retained, STAMP, retained.frame));
        receive(session, &mut portal).await;
        assert_eq!(portal.presented(), Some(STAMP));
        assert_eq!(portal.pixel(48, 48), BLACK);

        // A successful metadata-only commit can authorize that same image.
        surface.commit();
        conn.flush().unwrap();
        session.input(TestInput::Motion(500., 410., 2));
        let public = wait(session, 0).await;
        assert_eq!(pixel(session, 0, 48, 48), [173, 173, 173, 255]);
        let stamp = Duration::from_secs(20);
        assert!(session.flip(public, stamp, public.frame));
        portal.capture(session);
        receive(session, &mut portal).await;
        assert_eq!(portal.presented(), Some(stamp));
        let visible = portal.pixel(48, 48);
        assert!(visible[..3].iter().all(|v| (165..=166).contains(v)));
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn moving_private_root_needs_a_presented_public_commit_to_unmask() {
    workspace::render_desktop(async |session| {
        // The placement hint cannot distinguish these two XDG IDs.
        let prefix = "a".repeat(255);
        let private = format!("{prefix}.Private");
        session
            .configure_graphics(GraphicsConfig {
                private_apps: vec![private.clone()],
                ..Default::default()
            })
            .unwrap();
        session.input(TestInput::Motion(540., 410., 1));
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[173; 16384]).unwrap();
        let (conn, _queue, client, surface) = attach(session, &file);
        let top = client.toplevel.as_ref().unwrap();
        top.set_app_id(private.clone());
        surface.commit();
        conn.flush().unwrap();
        position(session).await;
        session
            .set_workspace_scene(crate::SceneProfile {
                timing: crate::Timing::new(0, 200, 0, 0, 0).unwrap(),
                style: Default::default(),
            })
            .unwrap();
        workspace::settle(session).await;

        // Move the float from x=16 to x=336 without committing the public ID.
        top.set_app_id(format!("{prefix}.Public"));
        conn.flush().unwrap();
        session.dispatch().unwrap();
        let target = session.state.focused_target().unwrap();
        session
            .workspace_float(
                target.placement,
                Some(Rect {
                    origin: Point { x: 336, y: 16 },
                    size: Size::new(64, 64).unwrap(),
                }),
            )
            .unwrap();
        workspace::settle(session).await;
        session.workspace_time(Duration::from_millis(100)).unwrap();
        let middle = wait(session, 0).await;
        let center = 48 * 640 + 208;
        assert_eq!(pixel(session, 0, 48, 48), BLACK);
        assert_eq!(pixel(session, 0, 208, 48), [173, 173, 173, 255]);
        assert_eq!(pixel(session, 0, 368, 48), BLACK);
        assert!(session.flip(middle, STAMP, middle.frame));
        assert_eq!(session.workspace_scene_active(0), Some(true));
        let masked = capture(session).await;
        assert_eq!(masked.as_chunks::<4>().0[center], BLACK);
        assert!(masked[(410 * 640 + 540) * 4] > 235);

        // Keep both the animation sample and the client pixels identical.
        // Even an applied commit cannot authorize the previous receipt.
        surface.commit();
        conn.flush().unwrap();
        session.input(TestInput::Motion(500., 410., 2));
        let public = wait(session, 0).await;
        assert_eq!(pixel(session, 0, 208, 48), [173, 173, 173, 255]);
        assert!(capture(session).await == masked);
        assert!(session.flip(public, Duration::from_secs(20), public.frame));
        let allowed = capture(session).await;
        let visible = allowed.as_chunks::<4>().0[center];
        assert!(visible[..3].iter().all(|v| (165..=166).contains(v)));

        // The reverse change restricts that same receipt immediately.
        top.set_app_id(private);
        conn.flush().unwrap();
        session.dispatch().unwrap();
        assert_eq!(capture(session).await.as_chunks::<4>().0[center], BLACK);
    });
}

fn click(session: &mut Session, time: u32) {
    session.input(TestInput::Button(0x110, true, time));
    session.input(TestInput::Button(0x110, false, time + 1));
}

fn enter(session: &mut Session, time: u32) {
    session.input(TestInput::Key(28, true, time));
    session.input(TestInput::Key(28, false, time + 1));
}

async fn screenshot(session: &mut Session, modifier: u32) -> (crate::Screenshot, crate::Export) {
    for (index, code) in [125, modifier, 25, 25, modifier, 125]
        .into_iter()
        .enumerate()
    {
        session.input(TestInput::Key(code, index < 3, 10 + index as u32));
    }
    receive_shot(session).await
}

async fn receive_shot(session: &mut Session) -> (crate::Screenshot, crate::Export) {
    loop {
        session.dispatch().unwrap();
        if let Some(image) = session.take_screenshot() {
            return image;
        }
        if let Some(at) = session.deadline() {
            if let Ok(result) = timeout_at(at, session.ready()).await {
                result.unwrap();
            }
        } else {
            session.ready().await.unwrap();
        }
    }
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn screenshot_picker_requires_a_visible_prompt_but_never_copies_it() {
    workspace::render_desktop(async |session| {
        session.install_keyboard(crate::keyboard::Profile::desktop().prepare().unwrap());
        session.input(TestInput::Motion(320., 360., 1));
        workspace::settle(session).await;
        for (index, code) in [125, 25, 25, 125].into_iter().enumerate() {
            session.input(TestInput::Key(code, index < 2, 2 + index as u32));
        }
        let rejected = wait(session, 0).await;
        assert!(pixel(session, 0, 1, 120)[0] > 230);
        assert!(session.fail(rejected));
        for down in [true, false] {
            session.input(TestInput::Key(28, down, 7));
        }
        let shown = wait(session, 0).await;
        assert!(pixel(session, 0, 1, 120)[0] > 230);
        assert!(pixel(session, 0, 320, 8)[0] > 0);
        assert!(session.flip(shown, STAMP, shown.frame));

        for down in [true, false] {
            session.input(TestInput::Key(46, down, 9));
        }
        let cursor = wait(session, 0).await;
        assert!(session.flip(cursor, STAMP, cursor.frame));
        session.input(TestInput::Button(0x110, true, 11));
        session.input(TestInput::Motion(240., 0., 12));
        let crop = wait(session, 0).await;
        assert_eq!(pixel(session, 0, 1, 120), BLACK);
        assert!(pixel(session, 0, 241, 125)[0] > 230);
        assert!(session.flip(crop, STAMP, crop.frame));
        session.input(TestInput::Button(0x110, false, 13));
        session.input(TestInput::Motion(300., 64., 14));
        let (receipt, image) = receive_shot(session).await;
        assert!(session.finish_screenshot(receipt));
        assert_eq!((image.width, image.height), (81, 361));
        for (i, &p) in image.bgra.as_chunks::<4>().0.iter().enumerate() {
            let (x, y) = (i % 81, i / 81);
            let cross = (x <= 6 && y <= 1) || (x <= 1 && y <= 6);
            assert_eq!(p, if cross { [255; 4] } else { BLACK }, "at {x},{y}");
        }
        let dismissed = wait(session, 0).await;
        assert_eq!(pixel(session, 0, 241, 125), BLACK);
        assert!(session.flip(dismissed, STAMP, dismissed.frame));
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn desktop_screenshot_masks_private_pixels_and_excludes_the_cursor() {
    workspace::render_desktop(async |session| {
        session.install_keyboard(crate::keyboard::Profile::desktop().prepare().unwrap());
        session.input(TestInput::Motion(540., 410., 1));
        workspace::settle(session).await;
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[173; 16384]).unwrap();
        let (conn, _queue, client, surface) = attach(session, &file);
        client
            .toplevel
            .as_ref()
            .unwrap()
            .set_app_id("Private".into());
        surface.commit();
        conn.flush().unwrap();
        position(session).await;
        session.state.set_presenting(true);
        // Move the cursor to submit a frame independently of the inhibitor.
        session.input(TestInput::Motion(530., 410., 2));
        let desktop = wait(session, 0).await;
        assert_eq!(pixel(session, 0, 8, 448), BLACK);
        assert_eq!(pixel(session, 0, 32, 24), [173, 173, 173, 255]);
        assert!(session.flip(desktop, STAMP, desktop.frame));
        let (first, public) = screenshot(session, 42).await;
        assert_eq!(public.bgra.as_chunks::<4>().0[448 * 640 + 8], BLACK);
        assert_eq!((public.width, public.height), (640, 480));
        assert!(public.bgra[(48 * 640 + 48) * 4] > 140);
        assert_eq!(public.bgra.as_chunks::<4>().0[410 * 640 + 530], BLACK);
        assert!(session.finish_screenshot(first));
        assert!(session.take_export().is_none());
        let (window, body) = screenshot(session, 29).await;
        assert_eq!((body.width, body.height), (64, 64));
        assert_eq!(body.bgra.len(), 64 * 64 * 4);
        for (y, row) in body.bgra.as_chunks::<{ 64 * 4 }>().0.iter().enumerate() {
            let start = ((y + 16) * 640 + 16) * 4;
            assert_eq!(row, &public.bgra[start..start + 64 * 4]);
        }
        assert!(session.finish_screenshot(window));

        session
            .configure_scene(
                GraphicsConfig {
                    private_apps: vec!["Private".into()],
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        session.input(TestInput::Motion(520., 410., 20));
        let fresh = wait(session, 0).await;
        assert_eq!(pixel(session, 0, 48, 48), [173, 173, 173, 255]);
        assert_eq!(pixel(session, 0, 32, 24), [173, 173, 173, 255]);
        assert!(pixel(session, 0, 520, 410)[0] > 235);
        assert!(session.flip(fresh, STAMP, fresh.frame));
        let (second, hidden) = screenshot(session, 42).await;
        assert_eq!(hidden.bgra.as_chunks::<4>().0[48 * 640 + 48], BLACK);
        assert_eq!(hidden.bgra.as_chunks::<4>().0[410 * 640 + 520], BLACK);
        assert!(session.request_lock());
        assert!(!session.finish_screenshot(second));
    });
}

fn translucent(test: impl AsyncFnOnce(&mut Session, Target, (&Connection, &XdgToplevel))) {
    workspace::render_desktop(async |session| {
        session.install_keyboard(crate::keyboard::Profile::desktop().prepare().unwrap());
        session
            .configure_scene(
                GraphicsConfig::default(),
                Some(crate::WindowConfig {
                    profile: crate::SceneProfile {
                        timing: crate::Timing::REDUCED,
                        style: crate::Style {
                            opacity: 128,
                            shadow: 0,
                            ..Default::default()
                        },
                    },
                    ..Default::default()
                }),
            )
            .unwrap();
        workspace::settle(session).await;
        let mut base = tempfile::tempfile().unwrap();
        base.write_all(&[238; 16384]).unwrap();
        let (conn, _queue, under, surface) = attach(session, &base);
        let role = under.toplevel.as_ref().unwrap();
        role.set_app_id("Vault".into());
        surface.commit();
        conn.flush().unwrap();
        workspace::settle(session).await;
        let mut top = tempfile::tempfile().unwrap();
        // A single asymmetric pixel at (155, 242) on the output.
        let mut pixels = [96; 16384];
        pixels.as_chunks_mut::<4>().0[34 * 64 + 27] = [24, 128, 232, 255];
        top.write_all(&pixels).unwrap();
        let _over = attach(session, &top);
        workspace::settle(session).await;
        let selected = session.state.focused_target().unwrap();
        session
            .workspace_float(
                selected.placement,
                Some(Rect {
                    // Center the float over the remaining half-width column.
                    // x=320 would be just outside its half-open right edge.
                    origin: Point { x: 128, y: 208 },
                    size: Size::new(64, 64).unwrap(),
                }),
            )
            .unwrap();
        workspace::settle(session).await;
        test(session, selected, (&conn, role)).await;
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn window_screenshot_redacts_the_backdrop_before_blending() {
    translucent(async |session, _, _| {
        let (all, display) = screenshot(session, 42).await;
        assert!(session.finish_screenshot(all));
        let (only, window) = screenshot(session, 29).await;
        assert!(session.finish_screenshot(only));
        assert_eq!((window.width, window.height), (64, 64));
        assert!(display.bgra[(208 * 640 + 128) * 4] > 100);
        assert!(display.bgra[(240 * 640 + 160) * 4] > 100);
        assert_eq!(window.bgra.as_chunks::<4>().0[0], BLACK);
        assert!((50..=80).contains(&window.bgra[(32 * 64 + 32) * 4]));
    });
}

pub(super) async fn capture(session: &mut Session) -> Vec<u8> {
    session.fixture_export(0).unwrap();
    export::ready(session).await;
    let image = session.take_export().unwrap().unwrap();
    assert_eq!((image.width, image.height), (640, 480));
    image.bgra
}

fn assert_wiped(portal: &Portal, pixels: &mut [u8]) {
    portal.read_pixels(pixels);
    let (pixels, tail) = pixels.as_chunks::<4>();
    assert!(tail.is_empty());
    assert!(pixels.iter().all(|pixel| *pixel == BLACK));
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn desktop_privacy_reload_requires_new_grants_and_fresh_permitted_flips() {
    workspace::render_desktop(async |session| {
        let protected = |ids: &[&str]| GraphicsConfig {
            private_apps: ids.iter().map(|id| (*id).to_owned()).collect(),
            ..GraphicsConfig::default()
        };
        let app = "org.test.Private";
        let other = "org.test.Other";
        let initial = session.privacy_revision();
        session.input(TestInput::Motion(540., 410., 1));
        workspace::settle(session).await;
        // Independent permitted reference: the same cursor, no client at all.
        let empty = capture(session).await;
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[173; 16384]).unwrap();
        let (conn, _queue, client, surface) = attach(session, &file);
        client.toplevel.as_ref().unwrap().set_app_id(app.into());
        surface.commit();
        conn.flush().unwrap();
        position(session).await;

        let mut old = Portal::new(session);
        old.start(session, 0, true);
        old.capture(session);
        let first = wait(session, 0).await;
        assert!(session.flip(first, STAMP, first.frame));
        let public = capture(session).await;
        receive(session, &mut old).await;
        let mut pixels = vec![0; 640 * 480 * 4];
        old.read_pixels(&mut pixels);
        assert!(pixels == public);
        // The capture target reserves 10% headroom. Neutral sRGB 173
        // resolves to 165.72 codes before ordered rounding, unlike scanout.
        let visible = old.pixel(48, 48);
        assert_eq!(visible[3], 255);
        assert!(visible[..3].iter().all(|v| (165..=166).contains(v)));

        // Keep a second indicator flip, an uncollected CLI result and a
        // writable SHM request backed by the prior public pixels outstanding.
        session.input(TestInput::Motion(500., 410., 2));
        let stale = wait(session, 0).await;
        session.fixture_export(0).unwrap();
        export::ready(session).await;
        old.capture(session);
        assert_eq!(old.pixel(48, 48), visible);
        session
            .configure_scene(protected(&[app, other]), None)
            .unwrap();
        let restricted = session.privacy_revision();
        assert_ne!(restricted, initial);
        assert!(!session.portal_attached());
        export::revoked(session);
        assert_wiped(&old, &mut pixels);
        assert!(!session.flip(stale, Duration::from_secs(20), stale.frame));

        session.input(TestInput::Motion(540., 410., 3));
        let mut private = Portal::new(session);
        private.start(session, 0, true);
        private.capture(session);
        let next = wait(session, 0).await;
        assert_eq!(pixel(session, 0, 48, 48), [173, 173, 173, 255]);
        // The previous confirmed desktop cannot be exported even while its
        // replacement is already submitted. Neither grant can use this flip
        // yet.
        session.fixture_export(0).unwrap();
        export::ready(session).await;
        let Some(Err(error)) = session.take_export() else {
            panic!("expected an interrupted pre-presentation capture");
        };
        assert!(matches!(
            error.get_ref().and_then(|e| e.downcast_ref::<yambaru_render::Error>()),
            Some(yambaru_render::Error::Io(e)) if e.kind() == std::io::ErrorKind::Interrupted
        ));
        assert!(!private.read(session));
        let stamp = Duration::from_secs(21);
        assert!(session.flip(next, stamp, next.frame));
        assert_eq!(session.workspace_gpu_damage(0), Some([0, 0, 640, 480]));
        session.fixture_export(0).unwrap();
        export::ready(session).await;

        // An equivalent set and then a rejected mixed update must preserve
        // this exact receipt, grant and already completed export.
        session
            .configure_scene(protected(&[other, app, app]), None)
            .unwrap();
        let mut invalid = GraphicsConfig::default();
        invalid.outputs.insert(
            "Disconnected".into(),
            OutputConfig {
                mode: SignalPolicy::Hdr,
                white_nits: 0,
                ..OutputConfig::default()
            },
        );
        assert_eq!(
            session.configure_scene(invalid, None).unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
        assert_eq!(session.privacy_revision(), restricted);
        assert!(session.take_export().unwrap().unwrap().bgra == empty);
        receive(session, &mut private).await;
        assert_eq!(private.presented(), Some(stamp));
        assert_eq!(private.pixel(48, 48), BLACK);
        assert!(private.pixel(540, 410)[0] > 235);
        private.read_pixels(&mut pixels);
        assert!(pixels == empty);
        assert_wiped(&old, &mut pixels);
        workspace::settle(session).await;
        assert_eq!(session.last_flip(0).unwrap().0, next);

        // Removing the rule is also a permission boundary. No client commit
        // is needed, but the new grant must earn a new indicator presentation.
        private.capture(session);
        session.fixture_export(0).unwrap();
        session
            .configure_scene(GraphicsConfig::default(), None)
            .unwrap();
        assert_ne!(session.privacy_revision(), restricted);
        assert_ne!(session.privacy_revision(), initial);
        assert!(!session.portal_attached());
        export::revoked(session);
        assert_wiped(&private, &mut pixels);
        let mut restored = Portal::new(session);
        restored.start(session, 0, true);
        restored.capture(session);
        let fresh = wait(session, 0).await;
        assert!(!restored.read(session));
        let stamp = Duration::from_secs(22);
        assert!(session.flip(fresh, stamp, fresh.frame));
        assert!(capture(session).await == public);
        receive(session, &mut restored).await;
        assert_eq!(restored.presented(), Some(stamp));
        restored.read_pixels(&mut pixels);
        assert!(pixels == public);
        assert_wiped(&private, &mut pixels);
    });
}
