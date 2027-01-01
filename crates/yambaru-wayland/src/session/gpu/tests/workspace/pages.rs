use std::io::Write;
use std::os::fd::AsFd;
use std::time::Duration;

use wayland_client::protocol::wl_shm::Format;
use wayland_client::protocol::wl_subsurface::WlSubsurface;

use super::{
    Client, Session, State, Tile, columns, gray, plain_tiles, render_desktop, run, settle, sync,
    wait,
};
use crate::keyboard::{Action, Profile};
use crate::{SceneProfile, Style, TestInput, Timing};

fn page(session: &Session, tile: &Tile) -> Option<(u64, usize)> {
    session.gpu.as_ref().unwrap().heads[0]
        .workspace
        .as_ref()
        .unwrap()
        .page_frame(tile.owner.placement.workspace)
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn styled_slide_reuses_both_pages_until_a_live_commit_changes_one() {
    render_desktop(async |session| {
        let [left, _right] = columns(session).await;
        let mut wallpaper = super::super::layer::wallpaper(session);
        wallpaper(session, 110);
        session.state.shortcut(Action::NextWorkspace, None);
        settle(session).await;
        let other = Tile::map(session, 45).await;
        session
            .set_workspace_scene(SceneProfile {
                timing: Timing::new(0, 200, 0, 0, 200).unwrap(),
                style: Style {
                    inactive_dim: 0,
                    preview_dim: 0,
                    ..Style::default()
                },
            })
            .unwrap();
        settle(session).await;
        session.state.shortcut(Action::PreviousWorkspace, None);
        settle(session).await;

        // The first visible sample hands off focus. That legitimately
        // changes the ring on the next receipt, and that page alone.
        session.workspace_time(Duration::from_millis(40)).unwrap();
        let shown = wait(session, 0).await;
        assert!(session.flip(shown, session.state.started.elapsed(), shown.frame));
        let inactive = page(session, &left).unwrap();
        let departing = page(session, &other).unwrap();
        session.workspace_time(Duration::from_millis(50)).unwrap();
        let focused = wait(session, 0).await;
        assert!(session.flip(focused, session.state.started.elapsed(), focused.frame));
        assert_eq!(page(session, &left), None);
        assert_eq!(page(session, &other), Some(departing));
        session.workspace_time(Duration::from_millis(60)).unwrap();
        let start = wait(session, 0).await;
        gray(session, 160, 80, 73);
        gray(session, 480, 80, 185);
        gray(session, 160, 440, 45);
        gray(session, 600, 440, 110);
        assert!(session.flip(start, session.state.started.elapsed(), start.frame));
        let arriving = page(session, &left).unwrap();
        let leaving = page(session, &other).unwrap();
        assert_ne!(arriving, inactive);
        assert_eq!(arriving.1, 2);
        assert_eq!(leaving.1, 1);

        wallpaper(session, 210);
        let updated = wait(session, 0).await;
        gray(session, 600, 440, 210);
        assert!(session.flip(updated, session.state.started.elapsed(), updated.frame));
        assert_eq!(page(session, &left), Some(arriving));
        assert_eq!(page(session, &other), Some(leaving));
        session.workspace_time(Duration::from_millis(75)).unwrap();
        let moved = wait(session, 0).await;
        gray(session, 160, 215, 73);
        gray(session, 480, 215, 185);
        gray(session, 600, 440, 210);
        assert!(session.flip(moved, session.state.started.elapsed(), moved.frame));
        assert_eq!(page(session, &left), Some(arriving));
        assert_eq!(page(session, &other), Some(leaving));

        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[221; 16384]).unwrap();
        left.app
            .attach_buffer(&left.queue.handle(), &left.root, &file);
        left.conn.flush().unwrap();
        let changed = wait(session, 0).await;
        gray(session, 160, 80, 221);
        assert_eq!(page(session, &left), Some(arriving));
        assert!(session.fail(changed));
        assert_eq!(page(session, &left), Some(arriving));

        session.workspace_time(Duration::from_millis(85)).unwrap();
        let retry = wait(session, 0).await;
        gray(session, 160, 80, 221);
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
        assert_eq!(
            page(session, &left),
            None,
            "new client pixels rendered live"
        );
        assert_eq!(page(session, &other), Some(leaving));

        session.workspace_time(Duration::from_millis(90)).unwrap();
        let fresh = wait(session, 0).await;
        gray(session, 160, 80, 221);
        assert!(session.flip(fresh, session.state.started.elapsed(), fresh.frame));
        let replacement = page(session, &left).unwrap();
        assert_ne!(replacement, arriving);
        session.input(TestInput::Motion(350., 135., 10));
        let cursor = wait(session, 0).await;
        gray(session, 160, 80, 221);
        assert!(session.flip(cursor, session.state.started.elapsed(), cursor.frame));
        assert_eq!(page(session, &left), Some(replacement));

        session.workspace_time(Duration::from_millis(200)).unwrap();
        settle(session).await;
        assert_eq!(page(session, &left), None);
        assert_eq!(page(session, &other), None);
    });
}

fn child(tile: &Tile, x: i32, y: i32) -> (WlSubsurface, impl Fn(u8) + '_) {
    let qh = tile.queue.handle();
    let surface = tile
        .app
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&qh, ());
    let role =
        tile.app
            .subcompositor
            .as_ref()
            .unwrap()
            .get_subsurface(&surface, &tile.root, &qh, ());
    role.set_position(x, y);
    tile.app
        .xdg
        .as_ref()
        .unwrap()
        .set_window_geometry(0, 0, 64, 64);
    (role, move |gray| {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[gray; 16384]).unwrap();
        tile.app.attach_buffer(&qh, &surface, &file);
        tile.root.commit();
        tile.conn.flush().unwrap();
    })
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn styled_slide_reuses_static_tiles_beside_a_live_tree_under_an_exclusive_panel() {
    run(0, State::enable_desktop, async |session| {
        let output = session.state.output(0, (0, 0).into(), 1.7, (1088, 816));
        session
            .state
            .connect_workspace(0, &output, &output.name())
            .unwrap();
        session.add_gpu_output(0, output).unwrap();
        session.set_show_fps(true);
        let mut wallpaper = super::super::layer::wallpaper(session);
        wallpaper(session, 110);
        let mut panel = super::super::layer::exclusive_panel(session);
        panel(session, 215);
        let [left, right] = columns(session).await;
        // The upper child of the left tree moves entirely off screen.
        // Its remaining surfaces must stay live in their own window.
        let (_, paint) = child(&left, 0, 0);
        paint(123);
        let (upper, repaint) = child(&left, 0, -60);
        repaint(91);
        settle(session).await;
        session.state.shortcut(Action::NextWorkspace, None);
        settle(session).await;
        let other = Tile::map(session, 45).await;
        let (_, overlay) = child(&other, 32, 0);
        overlay(91);
        let timing = Timing::new(0, 200, 0, 0, 200).unwrap();
        session
            .set_workspace_scene(SceneProfile {
                timing,
                style: Style {
                    radius: 10,
                    shadow: 0,
                    inactive_dim: 0,
                    preview_dim: 0,
                    ..Style::default()
                },
            })
            .unwrap();
        settle(session).await;
        session.state.shortcut(Action::PreviousWorkspace, None);
        settle(session).await;

        let instant = |dy: i32| {
            (0..=2000)
                .map(|i| Duration::from_micros(i * 100))
                .find(|&at| (480. * (1. - timing.workspace(false).phase(at))).round() as i32 == dy)
                .unwrap()
        };
        let mut cached = None;
        // Ten logical rows are exactly seventeen physical rows.
        for dy in [180, 170, 160, 151, 150, 140, 131, 130] {
            session.workspace_time(instant(dy)).unwrap();
            if dy == 150 {
                paint(147);
                panel(session, 200);
            } else if dy == 140 {
                overlay(67);
            }
            let frame = wait(session, 0).await;
            gray(session, 272, 25, if dy <= 150 { 200 } else { 215 });
            gray(session, 272, 360, if dy <= 150 { 147 } else { 123 });
            let bottom = (f64::from(416 - dy) * 1.7).round() as u32;
            gray(session, 816, bottom - 5, 185);
            gray(session, 816, bottom + 1, 110);
            // Three collapsed draws represent two windows, not all three.
            // The live window still has its colored ring.
            let [b, _, r, _] = super::pixel(session, 0, 1, 360);
            assert!(b > r);
            gray(session, 145, 780, 45);
            gray(session, 400, 780, if dy <= 140 { 67 } else { 91 });
            gray(session, 816, 780, 110);
            assert!(session.flip(frame, session.state.started.elapsed(), frame.frame));
            if dy == 160 {
                let arriving = page(session, &right).unwrap();
                let leaving = page(session, &other).unwrap();
                assert_eq!(arriving.1, 1);
                assert_eq!(leaving.1, 2);
                cached = Some((arriving, leaving));
            } else if dy == 151 || dy == 131 {
                // The panel inset starts one pixel later than the page crop.
                // At 151 the image is warm, at 131 it has been invalidated.
                assert_eq!(page(session, &other), None);
            } else if let Some((arriving, leaving)) = cached {
                assert_eq!(page(session, &right), Some(arriving));
                match dy {
                    140 => assert_eq!(page(session, &other), None),
                    130 => {
                        let rebuilt = page(session, &other).expect("cold cache realigns");
                        assert_ne!(rebuilt, leaving);
                        assert_eq!(rebuilt.1, 2);
                    }
                    _ => assert_eq!(page(session, &other), Some(leaving)),
                }
            }
        }

        // The departing samples disappear between 130 and 50, shifting
        // every index. Both arriving children now stay visible, and one
        // repaints on every flip. Its neighbor must keep its original image.
        upper.set_position(32, 0);
        let (arriving, _) = cached.unwrap();
        for dy in [50, 40, 30, 20] {
            session.workspace_time(instant(dy)).unwrap();
            let shade = (100 + dy) as u8;
            paint(shade);
            let frame = wait(session, 0).await;
            gray(session, 145, 360, shade);
            gray(session, 400, 360, 91);
            gray(session, 816, 360, 185);
            assert!(session.flip(frame, session.state.started.elapsed(), frame.frame));
            assert_eq!(page(session, &right), Some(arriving), "offset {dy}");
        }
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn fractional_stripes_follow_the_letterbox_and_only_reuse_the_matching_phase() {
    run(0, State::enable_desktop, async |session| {
        let output = session.state.output(0, (0, 0).into(), 1.7, (1088, 816));
        session
            .state
            .connect_workspace(0, &output, &output.name())
            .unwrap();
        session.add_gpu_output(0, output).unwrap();
        session.install_keyboard(Profile::desktop().prepare().unwrap());
        session.input(TestInput::Motion(540., 410., 1));
        plain_tiles(session);
        let _other = Tile::map(session, 40).await;
        session.state.shortcut(Action::NextWorkspace, None);
        settle(session).await;
        let tile = Tile::map(session, 160).await;
        let mut queue = tile.conn.new_event_queue();
        let mut client = Client::default();
        tile.conn.display().get_registry(&queue.handle(), ());
        sync(session, &tile.conn, &mut queue, &mut client);

        // 320x476 contained in a half-width 320x480 tile leaves two rows above
        // the client. Moving two more rows at 170% starts at row 7, not 6.
        let mut file = tempfile::tempfile().unwrap();
        for y in 0..476 {
            let shade = if y / 8 % 2 == 0 { 224 } else { 72 };
            file.write_all(&[shade; 320 * 4]).unwrap();
        }
        let qh = tile.queue.handle();
        let pool = client
            .shm
            .unwrap()
            .create_pool(file.as_fd(), 320 * 476 * 4, &qh, ());
        let buffer = pool.create_buffer(0, 320, 476, 320 * 4, Format::Xrgb8888, &qh, ());
        tile.root.attach(Some(&buffer), 0, 0);
        tile.root.damage_buffer(0, 0, 320, 476);
        tile.root.commit();
        tile.conn.flush().unwrap();
        settle(session).await;
        session.state.shortcut(Action::PreviousWorkspace, None);
        settle(session).await;
        let timing = Timing::new(0, 200, 0, 0, 200).unwrap();
        session
            .set_workspace_scene(SceneProfile {
                timing,
                style: Style {
                    radius: 0,
                    ring: 0,
                    shadow: 0,
                    inactive_dim: 0,
                    preview_dim: 0,
                    ..Style::default()
                },
            })
            .unwrap();
        settle(session).await;
        session.state.shortcut(Action::NextWorkspace, None);
        settle(session).await;

        let mut cached = None;
        for dy in [20, 12, 10, 2] {
            let at = (0..=2000)
                .map(|i| Duration::from_micros(i * 100))
                .find(|&at| (480. * (1. - timing.workspace(false).phase(at))).round() as i32 == dy)
                .unwrap();
            session.workspace_time(at).unwrap();
            let frame = wait(session, 0).await;
            let row = (f64::from(dy + 2) * 1.7).round() as u32;
            gray(session, 272, row - 1, 0);
            gray(session, 272, row + 2, 224);
            gray(session, 272, row + 20, 72);
            assert!(session.flip(frame, session.state.started.elapsed(), frame.frame));
            let owner = |y: u32| {
                session
                    .state
                    .workspace_target_at((160., (f64::from(y) + 0.5) / 1.7).into())
            };
            assert_eq!(owner(row - 1), None);
            assert_eq!(owner(row), Some(tile.owner));
            match dy {
                20 => cached = Some(page(session, &tile).unwrap()),
                10 => assert_eq!(page(session, &tile), cached),
                _ => assert_eq!(page(session, &tile), None),
            }
        }
    });
}
