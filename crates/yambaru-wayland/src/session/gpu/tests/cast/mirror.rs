use compio::time::timeout_at;
use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
use yambaru_color::Target;
use yambaru_core::control::{Role, Target as Owner, Transfer};
use yambaru_core::{Placement, Subscription};

use super::{
    BLACK, GraphicsConfig, OutputConfig, Point, Portal, Rect, STAMP, Session, Size, TestInput,
    assert_calibrated, attach, export, monitor, permission, pixel, position, receive, wait,
    workspace,
};
use crate::session::gpu::Mirror;
use crate::session::mirror::Proof;
use crate::{SceneProfile, Style, Timing};

const SINK: usize = 7;
const NAME: &str = "Projector";
const FLOAT: usize = 48 * 640 + 48;
const PATCH: usize = 240 * 640 + 160;

fn connect(session: &mut Session) -> Output {
    let output = Output::new(
        NAME.to_owned(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "Yambaru".into(),
            model: "Projector".into(),
        },
    );
    let mode = Mode {
        size: (800, 450).into(),
        refresh: 60_000,
    };
    output.change_current_state(Some(mode), None, None, None);
    let source = session.state.heads[0].output.name();
    session
        .state
        .add_mirror(SINK, output.clone(), source, vec!["Vault".into()]);
    session.state.sync_mirrors();
    output
}

fn copy<'a>(session: &'a mut Session, sink: &Output, target: Target) -> Mirror<'a> {
    let frame = session.last_flip(0).unwrap().0.frame;
    session
        .gpu
        .as_mut()
        .unwrap()
        .mirror(
            &mut session.state,
            SINK,
            sink,
            (0, frame),
            target,
            &mut Proof::default(),
        )
        .unwrap()
}

fn submit(session: &mut Session, sink: &Output) {
    assert!(matches!(
        copy(session, sink, Target::SDR),
        Mirror::Pending | Mirror::Image { .. }
    ));
}

async fn resolve<T>(
    session: &mut Session,
    sink: &Output,
    target: Target,
    inspect: impl FnOnce(Mirror<'_>) -> T,
) -> T {
    loop {
        match copy(session, sink, target) {
            Mirror::Pending => {}
            result => return inspect(result),
        }
        if let Some(at) = session.deadline() {
            if let Ok(result) = timeout_at(at, session.ready()).await {
                result.unwrap();
            }
        } else {
            session.ready().await.unwrap();
        }
        session.dispatch().unwrap();
    }
}

async fn image(
    session: &mut Session,
    sink: &Output,
    target: Target,
    inspect: impl FnOnce(&[[u8; 4]]),
) -> u64 {
    let frame = resolve(session, sink, target, |result| {
        let Mirror::Image {
            source_frame,
            size,
            pixels,
            ..
        } = result
        else {
            panic!("mirror lost its public workspace");
        };
        assert_eq!(size, [640, 480]);
        let (pixels, tail) = pixels.as_chunks::<4>();
        assert!(tail.is_empty());
        inspect(pixels);
        source_frame
    })
    .await;
    session.gpu.as_mut().unwrap().cancel_mirror(SINK);
    frame
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_late_mirror_needs_a_new_flip_and_does_not_relabel_an_older_resolve() {
    workspace::render_desktop(async |session| {
        workspace::unshaded(session);
        let (conn, queue, app, surface) = attach(session, &permission::solid(173));
        position(session).await;
        let sink = connect(session);
        assert!(matches!(copy(session, &sink, Target::SDR), Mirror::Blank));
        let stale = wait(session, 0).await;
        session.state.invalidate_mirrors();
        assert!(session.flip(stale, STAMP, stale.frame));
        assert!(matches!(copy(session, &sink, Target::SDR), Mirror::Blank));
        let first = wait(session, 0).await;
        assert!(session.flip(first, STAMP, first.frame));

        // Submit a newer texture but don't confirm it until the mirror has
        // sampled the original. Keep the real job even on a synchronous GPU.
        app.attach_buffer(&queue.handle(), &surface, &permission::solid(211));
        conn.flush().unwrap();
        let next = wait(session, 0).await;
        assert_eq!(pixel(session, 0, 48, 48), [211, 211, 211, 255]);
        submit(session, &sink);
        assert!(session.flip(next, STAMP, next.frame));
        let sampled = image(session, &sink, Target::SDR, |pixels| {
            assert_eq!(pixels[FLOAT], [173, 173, 173, 255]);
        })
        .await;
        assert_eq!(sampled, first.frame);
        let sampled = image(session, &sink, Target::SDR, |pixels| {
            assert_eq!(pixels[FLOAT], [211, 211, 211, 255]);
        })
        .await;
        assert_eq!(sampled, next.frame);

        // A restriction and its reversal in one flush must still retire
        // the outstanding resolve before a new source receipt can be used.
        submit(session, &sink);
        let top = app.toplevel.as_ref().unwrap();
        top.set_app_id("Vault".into());
        top.set_app_id("Public".into());
        conn.flush().unwrap();
        session.server.dispatch(&mut session.state).unwrap();
        assert!(matches!(copy(session, &sink, Target::SDR), Mirror::Blank));
        workspace::settle(session).await;
        submit(session, &sink);
        session.state.remove_mirror(SINK);
        session.state.sync_mirrors();
        assert!(matches!(copy(session, &sink, Target::SDR), Mirror::Blank));
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn mirror_privacy_and_calibration_are_independent_of_the_monitor_cast_and_cli() {
    workspace::render_desktop(async |session| {
        workspace::unshaded(session);
        session
            .configure_graphics(GraphicsConfig {
                outputs: [(
                    NAME.into(),
                    OutputConfig {
                        calibration: Some(monitor()),
                        ..Default::default()
                    },
                )]
                .into(),
                ..Default::default()
            })
            .unwrap();
        session.input(TestInput::Motion(540., 410., 1));
        let (conn, _queue, app, surface) = attach(session, &permission::solid(255));
        app.toplevel.as_ref().unwrap().set_app_id("Vault".into());
        surface.commit();
        conn.flush().unwrap();
        position(session).await;
        let _public = attach(session, &permission::solid(173));
        workspace::settle(session).await;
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
        let sink = connect(session);
        workspace::settle(session).await;
        let mut portal = Portal::new(session);
        portal.start(session, 0, false);
        portal.capture(session);
        let marker = wait(session, 0).await;
        // The displayed SDR patches include ordered dithering.
        let white = pixel(session, 0, 48, 48);
        let gray = pixel(session, 0, 160, 240);
        assert!(white[..3].iter().all(|v| *v >= 254), "white: {white:?}");
        assert!(
            gray[..3].iter().all(|v| v.abs_diff(173) <= 1),
            "gray: {gray:?}"
        );
        assert!(session.flip(marker, STAMP, marker.frame));
        session.fixture_export(0).unwrap();
        session.dispatch().unwrap();
        let sampled = image(session, &sink, Target::SDR, |pixels| {
            assert_eq!(pixels[FLOAT], BLACK);
            assert_calibrated(pixels[PATCH]);
            assert_eq!(pixels[410 * 640 + 540], BLACK);
            assert_eq!(pixels[240 * 640], BLACK);
        })
        .await;
        assert_eq!(sampled, marker.frame);
        export::ready(session).await;
        let cli = session.take_export().unwrap().unwrap();
        receive(session, &mut portal).await;
        let white = portal.pixel(48, 48);
        assert!(white[..3].iter().all(|v| v.abs_diff(245) <= 1));
        assert_eq!(cli.bgra.as_chunks::<4>().0[FLOAT], white);
        assert!(cli.bgra[(410 * 640 + 540) * 4] > 235);

        let pq = Target::hdr10(203, 1000).unwrap();
        image(session, &sink, pq, |pixels| {
            assert_eq!(u32::from_le_bytes(pixels[FLOAT]), 3 << 30);
            let gray = u32::from_le_bytes(pixels[PATCH]);
            for shift in [0, 10, 20] {
                assert!((502..=504).contains(&((gray >> shift) & 1023)));
            }
        })
        .await;
    });
}

async fn shared(session: &mut Session) -> (Output, Owner, Owner) {
    workspace::settle(session).await;
    let home = session.state.focused_target().unwrap();
    let window = home.placement.window;
    let output = session.workspace_replug(1).unwrap();
    let workspace = session
        .workspace_scene()
        .unwrap()
        .desktop()
        .active(output)
        .unwrap();
    session
        .workspace_subscribe(workspace, "shared", Subscription::Saved)
        .unwrap();
    session.workspace_share(window, "shared").unwrap();
    let other = Owner {
        output,
        placement: Placement { window, workspace },
    };
    let sink = connect(session);
    workspace::settle(session).await;
    assert_eq!(session.displayed_role(home), Some(Role::Owner));
    assert_eq!(session.displayed_role(other), Some(Role::Preview));

    // Keep the completed job until after transfer, including on a GPU that
    // finishes inline. Only the sampled, now stale permission can reject it.
    resolve(session, &sink, Target::SDR, |result| {
        let Mirror::Image { pixels, .. } = result else {
            panic!("missing shared tile");
        };
        gray(pixels.as_chunks::<4>().0[PATCH], 173);
    })
    .await;
    (sink, home, other)
}

fn gray(pixel: [u8; 4], value: u8) {
    assert!(
        pixel[..3].iter().all(|v| v.abs_diff(value) <= 1),
        "{pixel:?}"
    );
    assert_eq!(pixel[3], 255);
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_shared_tile_needs_both_presented_and_current_ownership() {
    workspace::render_desktop(async |session| {
        session
            .set_workspace_scene(SceneProfile {
                timing: Timing::REDUCED,
                style: Style {
                    inactive_dim: 255,
                    preview_dim: 0,
                    ..Style::default()
                },
            })
            .unwrap();
        session.input(TestInput::Motion(540., 410., 1));
        let _float = attach(session, &permission::solid(211));
        position(session).await;
        let _tile = attach(session, &permission::solid(173));
        let (sink, home, other) = shared(session).await;
        let first = session.last_flip(0).unwrap().0.frame;
        assert_eq!(session.workspace_focus(other).unwrap(), Transfer::Applied);

        // Control has already left, but the local owner frame is still up.
        resolve(session, &sink, Target::SDR, |result| {
            assert!(matches!(result, Mirror::Blank));
        })
        .await;
        let hidden = |pixels: &[[u8; 4]]| {
            assert_eq!(pixels[PATCH], BLACK);
            gray(pixels[FLOAT], 211);
        };
        assert_eq!(image(session, &sink, Target::SDR, hidden).await, first);
        workspace::settle(session).await;
        assert_eq!(session.displayed_role(home), Some(Role::Preview));
        let preview = session.last_flip(0).unwrap().0.frame;
        let shot = super::capture(session).await;
        assert!(
            shot.as_chunks::<4>().0[PATCH][..3]
                .iter()
                .all(|v| (165..=166).contains(v))
        );
        assert_eq!(image(session, &sink, Target::SDR, hidden).await, preview);

        // Explicit selection does not turn the presented preview into an
        // owner sample. The unrelated, inactive float stays public throughout.
        assert_eq!(session.workspace_focus(home).unwrap(), Transfer::Applied);
        assert_eq!(image(session, &sink, Target::SDR, hidden).await, preview);
        workspace::settle(session).await;
        assert_eq!(session.displayed_role(home), Some(Role::Owner));
        image(session, &sink, Target::SDR, |pixels| {
            gray(pixels[PATCH], 173);
            gray(pixels[FLOAT], 211);
        })
        .await;
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_removed_ring_exposes_a_contributor_whose_stale_resolve_must_be_dropped() {
    workspace::render_desktop(async |session| {
        // Every local pixel of the tile is ring. Only the neutral mirror
        // reveals its client, so the proof must use the neutral geometry too.
        session
            .set_workspace_scene(SceneProfile {
                timing: Timing::REDUCED,
                style: Style {
                    radius: 0,
                    ring: 255,
                    ..Style::default()
                },
            })
            .unwrap();
        session.input(TestInput::Motion(540., 410., 1));
        let _tile = attach(session, &permission::solid(173));
        let (sink, _, other) = shared(session).await;
        let shot = super::capture(session).await;
        let [b, g, r, a] = shot.as_chunks::<4>().0[PATCH];
        assert!(b > g && g > r && a == 255);

        assert_eq!(session.workspace_focus(other).unwrap(), Transfer::Applied);
        let preview = wait(session, 0).await;
        assert!(session.flip(preview, STAMP, preview.frame));
        resolve(session, &sink, Target::SDR, |result| {
            assert!(matches!(result, Mirror::Stale));
        })
        .await;
        let retried = image(session, &sink, Target::SDR, |pixels| {
            assert_eq!(pixels[PATCH], BLACK);
        })
        .await;
        assert_eq!(retried, preview.frame);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn an_exit_between_live_windows_does_not_mask_the_public_tile() {
    workspace::render_desktop(async |session| {
        session
            .set_workspace_scene(SceneProfile {
                timing: Timing::new(0, 0, 0, 200, 0).unwrap(),
                style: Style {
                    inactive_dim: 0,
                    ring: 0,
                    ..Style::default()
                },
            })
            .unwrap();
        session.input(TestInput::Motion(540., 410., 1));
        let sink = connect(session);
        let _lower = attach(session, &permission::solid(113));
        workspace::settle(session).await;
        let float = |session: &mut Session, x| {
            let target = session.state.focused_target().unwrap();
            session
                .workspace_float(
                    target.placement,
                    Some(Rect {
                        origin: Point { x, y: 208 },
                        size: Size::new(64, 64).unwrap(),
                    }),
                )
                .unwrap();
        };
        let (conn, _events, mut closing, _surface) = attach(session, &permission::solid(247));
        workspace::settle(session).await;
        float(session, 128);
        workspace::settle(session).await;
        let _upper = attach(session, &permission::solid(173));
        workspace::settle(session).await;
        float(session, 352);
        workspace::settle(session).await;
        const UPPER: usize = 240 * 640 + 384;
        image(session, &sink, Target::SDR, |pixels| {
            gray(pixels[PATCH], 247);
            gray(pixels[UPPER], 173);
        })
        .await;

        closing.toplevel.take().unwrap().destroy();
        conn.flush().unwrap();
        workspace::settle(session).await;
        session
            .workspace_time(std::time::Duration::from_millis(80))
            .unwrap();
        let mid = wait(session, 0).await;
        let local = pixel(session, 0, 160, 240);
        assert!(
            (115..246).contains(&local[0]),
            "expected a fading exit: {local:?}"
        );
        assert!(session.flip(mid, STAMP, mid.frame));
        image(session, &sink, Target::SDR, |pixels| {
            gray(pixels[PATCH], 113);
            gray(pixels[UPPER], 173);
        })
        .await;
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_slow_mirror_can_still_take_a_flip_from_before_a_sibling_reload() {
    workspace::render_desktop(async |session| {
        workspace::unshaded(session);
        let sink = connect(session);
        let other = Output::new("Public".into(), sink.physical_properties());
        let source = session.state.heads[0].output.name();
        session.state.add_mirror(SINK + 1, other, source, vec![]);
        session.state.sync_mirrors();
        let (conn, events, client, surface) = attach(session, &permission::solid(91));
        position(session).await;
        let old = image(session, &sink, Target::SDR, |pixels| {
            gray(pixels[FLOAT], 91)
        })
        .await;
        client.attach_buffer(&events.handle(), &surface, &permission::solid(175));
        conn.flush().unwrap();
        let latest = wait(session, 0).await;
        assert!(session.flip(latest, STAMP, latest.frame));
        assert_ne!(old, latest.frame);
        let mut profile = GraphicsConfig::default();
        profile
            .outputs
            .entry(NAME.into())
            .or_default()
            .mirror_private_apps
            .push("Vault".into());
        profile
            .outputs
            .entry("Public".into())
            .or_default()
            .mirror_private_apps
            .push("Chat".into());
        session.state.reload_mirror_privacy(&profile);
        let copied = image(session, &sink, Target::SDR, |pixels| {
            gray(pixels[FLOAT], 175)
        })
        .await;
        assert_eq!(copied, latest.frame);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_passive_workspace_and_lock_withdraw_the_entire_mirror() {
    workspace::render_desktop(async |session| {
        session.install_keyboard(crate::keyboard::Profile::desktop().prepare().unwrap());
        let _client = attach(session, &permission::solid(173));
        let sink = connect(session);
        workspace::settle(session).await;
        for (i, code) in [125, 24, 24, 125].into_iter().enumerate() {
            session.input(TestInput::Key(code, i < 2, 10 + i as u32));
        }
        workspace::settle(session).await;
        assert_eq!(
            session.workspace_status(0).unwrap().overview_number,
            Some(1)
        );
        assert!(matches!(copy(session, &sink, Target::SDR), Mirror::Blank));
        session.input(TestInput::Key(1, true, 21));
        session.input(TestInput::Key(1, false, 22));
        workspace::settle(session).await;
        submit(session, &sink);
        assert!(session.request_lock());
        assert!(matches!(copy(session, &sink, Target::SDR), Mirror::Blank));
    });
}
