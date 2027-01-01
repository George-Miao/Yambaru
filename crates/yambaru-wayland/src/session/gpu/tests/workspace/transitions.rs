use std::io::Write;
use std::os::fd::AsFd;
use std::time::Duration;

use wayland_client::protocol::wl_shm::{Format, WlShm};
use yambaru_color::Kind;

use super::{Client, Session, Tile, plain_tiles, render_desktop, settle, sync, wait};
use crate::keyboard::{Action, Profile};
use crate::{SceneProfile, Style, TestInput, Timing};

const PERIOD: Duration = Duration::from_millis(200);

fn desktop(session: &mut Session) {
    session.install_keyboard(Profile::desktop().prepare().unwrap());
    session.input(TestInput::Motion(540., 410., 1));
    plain_tiles(session);
}

async fn animate(session: &mut Session) {
    let ms = PERIOD.as_millis() as u16;
    session
        .set_workspace_scene(SceneProfile {
            timing: Timing::new(ms, ms, ms, ms, ms).unwrap(),
            style: Style {
                radius: 0,
                ring: 0,
                shadow: 0,
                shadow_alpha: 0,
                preview_dim: 0,
                inactive_dim: 0,
                ..Style::default()
            },
        })
        .unwrap();
    settle(session).await;
}

fn commit(tile: &Tile, shm: &WlShm, width: i32, bands: [u8; 2]) {
    let mut file = tempfile::tempfile().unwrap();
    let stride = width * 4;
    for shade in bands {
        let block = [shade; 640 * 4 * 8];
        for _ in 0..30 {
            file.write_all(&block[..stride as usize * 8]).unwrap();
        }
    }
    let qh = tile.queue.handle();
    let pool = shm.create_pool(file.as_fd(), stride * 480, &qh, ());
    let buffer = pool.create_buffer(0, width, 480, stride, Format::Xrgb8888, &qh, ());
    tile.root.attach(Some(&buffer), 0, 0);
    tile.root.damage_buffer(0, 0, width, 480);
    tile.root.commit();
    tile.conn.flush().unwrap();
}

async fn half_width(session: &mut Session, bands: [u8; 2]) -> (Tile, WlShm) {
    let mut tile = Tile::map(session, bands[0]).await;
    let mut queue = tile.conn.new_event_queue();
    let mut client = Client::default();
    tile.conn.display().get_registry(&queue.handle(), ());
    sync(session, &tile.conn, &mut queue, &mut client);
    tile.queue.dispatch_pending(&mut tile.app).unwrap();
    let shm = client.shm.unwrap();
    commit(&tile, &shm, 320, bands);
    (tile, shm)
}

fn check(pixels: &[[u8; 4]], x: usize, y: usize, shade: u8) {
    let [b, g, r, a] = pixels[y * 640 + x];
    assert_eq!([g, r, a], [b, b, 255]);
    assert!(b.abs_diff(shade) <= 1, "({x}, {y}): {b} vs {shade}");
}

const FIRST: [u8; 2] = [60, 100];
const SECOND: [u8; 2] = [160, 200];

// The seam is the bottom of the first page and the top of the second,
// regardless of travel direction. Check the bands relative to that seam:
// revealing two stationary windows through a moving clip must not pass.
async fn pages(session: &mut Session, at: Duration) -> usize {
    session.workspace_time(at).unwrap();
    let frame = wait(session, 0).await;
    let pixels = session.resolved(0, Kind::Sdr).unwrap().1.as_chunks::<4>().0;
    let seam = (0..480)
        .find(|&y| pixels[y * 640 + 160][0] > 128)
        .unwrap_or(480);
    for y in 0..480 {
        let (bands, row) = if y < seam {
            (FIRST, 480 - seam + y)
        } else {
            (SECOND, y - seam)
        };
        check(pixels, 160, y, bands[row / 240]);
    }
    assert!(session.flip(frame, session.state.started.elapsed(), frame.frame));
    settle(session).await;
    seam
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn adjacent_workspaces_slide_together_in_both_directions() {
    render_desktop(async |session| {
        desktop(session);
        let (first, _first_shm) = half_width(session, FIRST).await;
        settle(session).await;
        // Compare public pixels in the export color space, independently
        // of the scanout transfer function used by the band checks.
        let public_gray = super::super::cast::capture(session).await[(400 * 640 + 160) * 4];
        assert!(public_gray > 0);
        session.state.shortcut(Action::NextWorkspace, None);
        settle(session).await;
        let (second, _second_shm) = half_width(session, SECOND).await;
        settle(session).await;
        animate(session).await;

        session.state.shortcut(Action::PreviousWorkspace, None);
        assert_eq!(pages(session, Duration::ZERO).await, 0);
        let down = pages(session, PERIOD / 5).await;
        assert!((1..480).contains(&down));
        let at = |s: &Session, y: usize| s.state.workspace_target_at((160., y as f64).into());
        assert_eq!(at(session, down - 1), Some(first.owner));
        assert_eq!(at(session, down), None, "outgoing page took input");
        let public = super::super::cast::capture(session).await;
        let image = public.as_chunks::<4>().0;
        check(image, 160, down - 1, public_gray);
        check(image, 160, down, 0);
        assert!(pages(session, PERIOD / 2).await > down);
        assert_eq!(pages(session, PERIOD).await, 480);

        session.state.shortcut(Action::NextWorkspace, None);
        assert_eq!(pages(session, PERIOD).await, 480);
        let up = pages(session, PERIOD + PERIOD / 5).await;
        assert!((1..480).contains(&up));
        assert!(pages(session, PERIOD + PERIOD / 2).await < up);
        assert_eq!(pages(session, PERIOD * 2).await, 0);
        assert_eq!(at(session, 0), Some(second.owner));

        // Reversing before presentation must start from the last visible
        // seam, not the rejected frame or either destination.
        session.state.shortcut(Action::PreviousWorkspace, None);
        assert_eq!(pages(session, PERIOD * 2).await, 0);
        let turn = PERIOD * 2 + PERIOD / 5;
        let before = pages(session, turn).await;
        session.workspace_time(turn + PERIOD / 5).unwrap();
        let pending = wait(session, 0).await;
        session.state.shortcut(Action::NextWorkspace, None);
        assert!(session.fail(pending));
        assert_eq!(pages(session, turn + PERIOD / 5).await, before);
        assert_eq!(at(session, before - 1), None);
        assert_eq!(at(session, before), Some(second.owner));
        assert!((1..before).contains(&pages(session, turn + PERIOD / 2).await));
        assert_eq!(pages(session, PERIOD * 4).await, 0);
        assert_eq!(session.workspace_scene_active(0), Some(false));
    });
}

async fn width(session: &mut Session, tile: &Tile, shade: u8) -> f64 {
    let frame = wait(session, 0).await;
    let pixels = session.resolved(0, Kind::Sdr).unwrap().1.as_chunks::<4>().0;
    // A moving edge can cover part of one pixel. Its coverage must be
    // identical from top to bottom, and no second partial column is valid.
    let row = &pixels[240 * 640..241 * 640];
    // Output dithering can move each channel by one code value.
    for (x, color) in row.iter().enumerate() {
        for y in [0, 479] {
            check(pixels, x, y, color[0]);
        }
    }
    let solid = row.iter().take_while(|p| p[0].abs_diff(shade) <= 1).count();
    let lit = row.iter().take_while(|p| p[0] > 1).count();
    assert!((solid..=solid + 1).contains(&lit));
    for x in 0..solid {
        check(pixels, x, 240, shade);
    }
    for x in lit..640 {
        check(pixels, x, 240, 0);
    }
    assert!(session.flip(frame, session.state.started.elapsed(), frame.frame));
    settle(session).await;
    let fit = session
        .workspace_surface(tile.owner.placement.window)
        .unwrap()
        .displayed(tile.owner.output)
        .unwrap()
        .fit();
    let [x, y, r, b] = fit.bounds();
    assert_eq!([x, y, b], [0., 0., 480.]);
    assert!(
        r >= solid as f64 - 0.02 && r <= lit as f64 + 0.02,
        "{r} vs {solid}..{lit}"
    );
    r
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn fullscreen_ack_expands_the_tile_without_losing_height() {
    render_desktop(async |session| {
        desktop(session);
        let (mut tile, shm) = half_width(session, [73; 2]).await;
        assert_eq!(width(session, &tile, 73).await, 320.);
        animate(session).await;

        tile.app.toplevel.as_ref().unwrap().set_fullscreen(None);
        tile.focus(session, true);
        assert_eq!(tile.app.fullscreen, Some(true));
        commit(&tile, &shm, 640, [185; 2]);
        assert_eq!(width(session, &tile, 185).await, 320.);

        let mut edge = 320.;
        for at in [PERIOD / 5, PERIOD / 2] {
            session.workspace_time(at).unwrap();
            if at == PERIOD / 5 {
                let rejected = wait(session, 0).await;
                assert!(session.fail(rejected));
                assert_eq!(
                    session.state.workspace_target_at((319., 8.).into()),
                    Some(tile.owner)
                );
                assert_eq!(session.state.workspace_target_at((320., 8.).into()), None);
            }
            let next = width(session, &tile, 185).await;
            assert!(edge < next && next < 640., "{at:?}: {edge} -> {next}");
            edge = next;
            let hit = |x: f64| session.state.workspace_target_at((x, 8.).into());
            assert_eq!(hit(edge - 0.01), Some(tile.owner));
            assert_eq!(hit(edge), None);
        }
        session.workspace_time(PERIOD).unwrap();
        assert_eq!(width(session, &tile, 185).await, 640.);
    });
}
