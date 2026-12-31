use yambaru_core::Placement;
use yambaru_core::control::{Target as Owner, Transfer};

use super::super::{cast, export, layer};
use super::{
    Kind, Session, State, TestInput, columns, gray, pixel, plain_tiles, render_desktop, run,
    settle, wait,
};
use crate::keyboard::Action;
use crate::native::Touch;
use crate::session::cast::tests::Portal;

// The same physical contact is on the right at 1x but on the left at 2x.
fn tap(session: &mut Session, time: u32) {
    tap_at(session, 400., time);
}

fn tap_at(session: &mut Session, x: f64, time: u32) {
    for phase in [
        Touch::Down {
            slot: 0,
            position: (x / 640., 0.5),
            time,
        },
        Touch::Frame,
        Touch::Up {
            slot: 0,
            time: time + 1,
        },
        Touch::Frame,
    ] {
        session.workspace_touch(1, Some("Yambaru-0"), phase);
    }
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn panel_input_follows_the_accepted_view_not_a_submission_or_retry() {
    render_desktop(async |session| {
        let [mut left, mut right] = columns(session).await;
        session.set_touch_capability(true);
        session.input(TestInput::Motion(160., 240., 2));
        settle(session).await;
        for (time, action, zoomed, value) in [
            (10, Action::ZoomIn, true, 73),
            (20, Action::ResetZoom, false, 185),
        ] {
            session.state.shortcut(action, None);
            let rejected = wait(session, 0).await;
            gray(session, 400, 240, value);
            tap(session, time);
            left.focus(session, !zoomed);
            right.focus(session, zoomed);
            assert!(session.fail(rejected));
            let retry = wait(session, 0).await;
            gray(session, 400, 240, value);
            tap(session, time + 2);
            left.focus(session, !zoomed);
            right.focus(session, zoomed);
            assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
            tap(session, time + 4);
            settle(session).await;
            left.focus(session, zoomed);
            right.focus(session, !zoomed);
        }
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn export_keeps_the_full_scene_and_the_indicator_and_lock_cannot_be_cropped() {
    render_desktop(async |session| {
        let tiles = columns(session).await;
        for tile in &tiles {
            tile.app
                .toplevel
                .as_ref()
                .unwrap()
                .set_app_id("org.test.Public".into());
            tile.root.commit();
            tile.conn.flush().unwrap();
        }
        settle(session).await;
        session.input(TestInput::Motion(160., 240., 2));
        session.state.shortcut(Action::ZoomIn, None);
        let zoomed = wait(session, 0).await;
        gray(session, 400, 240, 73);
        assert!(session.flip(zoomed, session.state.started.elapsed(), zoomed.frame));
        session.fixture_export(0).unwrap();
        export::ready(session).await;
        let image = session.take_export().unwrap().unwrap();
        let offset = (240 * 640 + 400) * 4;
        assert_eq!((image.width, image.height), (640, 480));
        // The capture target leaves 10% headroom: sRGB 185 scaled by
        // 1/1.1 in linear light and re-encoded is 177, not display 185.
        assert!(
            image.bgra[offset].abs_diff(177) <= 1,
            "full-scene sample: {:?}",
            &image.bgra[offset..offset + 4]
        );

        let mut portal = Portal::new(session);
        portal.start(session, 0, false);
        portal.capture(session);
        let indicated = wait(session, 0).await;
        gray(session, 400, 240, 185);
        let [b, g, r, _] = pixel(session, 0, 0, 240);
        assert!(r > 220 && g < 32 && b < 80);
        assert!(session.flip(indicated, session.state.started.elapsed(), indicated.frame));
        cast::receive(session, &mut portal).await;
        assert_eq!(portal.pixel(400, 240), image.bgra[offset..offset + 4]);
        assert_ne!(portal.pixel(0, 240), [b, g, r, 255]);
        portal.close(session);
        let resumed = wait(session, 0).await;
        gray(session, 400, 240, 73);
        assert!(session.request_lock());
        assert!(!session.flip(resumed, session.state.started.elapsed(), resumed.frame));
        let cover = wait(session, 0).await;
        let (_, bytes) = session.resolved(0, Kind::Sdr).unwrap();
        assert!(
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| *p == [0, 0, 0, 255])
        );
        assert!(session.flip(cover, session.state.started.elapsed(), cover.frame));
        assert!(session.lock_covered());
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn zoom_transfers_only_after_retirement_including_pointer_removal() {
    run(2, State::enable_desktop, async |session| {
        let _tiles = columns(session).await;
        session.input(TestInput::Motion(160., 240., 2));
        settle(session).await;
        session.state.shortcut(Action::ZoomIn, None);
        let first = wait(session, 0).await;
        gray(session, 400, 240, 73);

        // A zoom is in flight. The faster peer can draw the new pointer,
        // but cannot display a second zoom even before that first flip.
        session.input(TestInput::Motion(800., 240., 3));
        let peer = wait(session, 1).await;
        assert!(pixel(session, 1, 240, 360)[0] > 235);
        assert!(pixel(session, 1, 250, 360)[0] < 235);
        assert!(session.flip(peer, session.state.started.elapsed(), peer.frame));
        assert!(session.flip(first, session.state.started.elapsed(), first.frame));
        let rejected = wait(session, 0).await;
        gray(session, 400, 240, 185);
        assert!(session.fail(rejected));
        session.input(TestInput::Motion(800., 242., 4));
        let peer = wait(session, 1).await;
        assert!(pixel(session, 1, 250, 363)[0] < 235);
        assert!(session.flip(peer, session.state.started.elapsed(), peer.frame));
        let retry = wait(session, 0).await;
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
        let transferred = wait(session, 1).await;
        assert!(pixel(session, 1, 250, 363)[0] > 235);
        assert!(session.flip(
            transferred,
            session.state.started.elapsed(),
            transferred.frame
        ));

        // The seat's pointer is still logically inside the second display.
        // A keyboard-only seat must instead center the focused display.
        session.state.pointer_device(false);
        settle(session).await;
        let view = |s: &Session, head| s.state.presented_magnification(head).unwrap();
        assert_eq!(view(session, 0).pan(), [320, 240]);
        assert_eq!(view(session, 1).shift(), 0);
        session.state.pointer_device(true);
        settle(session).await;
        assert_eq!(view(session, 0).shift(), 0);
        assert_eq!(view(session, 1).pan(), [240, 363]);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn magnified_hotspot_stays_on_the_hit_side_of_a_fractional_boundary() {
    render_desktop(async |session| {
        let _tiles = columns(session).await;
        plain_tiles(session);
        settle(session).await;
        session.input(TestInput::Motion(319.75, 240., 2));
        for _ in 0..3 {
            session.state.shortcut(Action::ZoomIn, None);
        }
        let target = wait(session, 0).await;
        // At 8x, pan x=2238. The vertical arm around source texel 319
        // covers [306,330), not [314,338) around its right neighbor.
        for x in [306, 329] {
            assert!(pixel(session, 0, x, 256)[0] > 235);
        }
        for x in [305, 330] {
            gray(session, x, 256, if x < 306 { 73 } else { 185 });
        }
        assert!(session.flip(target, session.state.started.elapsed(), target.frame));
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn keyboard_only_zoom_follows_a_panel_until_it_returns_the_keyboard() {
    run(2, State::enable_desktop, async |session| {
        let [first, app] = columns(session).await;
        let window = app.owner.placement.window;
        let output = session.workspace_output(1).unwrap();
        let workspace = session
            .workspace_scene()
            .unwrap()
            .desktop()
            .active(output)
            .unwrap();
        session
            .workspace_move_home(first.owner.placement.window, workspace)
            .unwrap();
        session.workspace_move_home(window, workspace).unwrap();
        settle(session).await;
        let other = Owner {
            output,
            placement: Placement { workspace, window },
        };
        assert_eq!(session.workspace_focus(other).unwrap(), Transfer::Applied);
        settle(session).await;
        session.state.pointer_device(false);
        session.set_touch_capability(true);
        let close = layer::keyboard_panel(session);
        settle(session).await;
        assert_eq!(session.workspace_keyboard().unwrap().1, Some(other));
        tap(session, 3);
        assert!(session.state.layer_focused());
        session.state.shortcut(Action::ZoomIn, None);
        settle(session).await;
        let view = |s: &Session, head| s.state.presented_magnification(head).unwrap();
        assert_eq!(view(session, 0).pan(), [320, 240]);
        assert_eq!(view(session, 1).shift(), 0);

        // Clear demand without unmapping the panel, moving a mouse or
        // damaging a client. The panel's head has no window underneath.
        tap_at(session, 80., 5);
        settle(session).await;
        assert!(!session.state.layer_focused());
        assert_eq!(view(session, 0).shift(), 0);
        assert_eq!(view(session, 1).pan(), [480, 360]);
        tap(session, 7);
        settle(session).await;
        assert!(session.state.layer_focused());
        assert_eq!(view(session, 0).pan(), [320, 240]);
        close(session);
        settle(session).await;
        assert!(!session.state.layer_focused());
        assert_eq!(view(session, 0).shift(), 0);
        assert_eq!(view(session, 1).pan(), [480, 360]);
    });
}
