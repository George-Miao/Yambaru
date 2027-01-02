use std::io::Write;
use std::os::fd::AsFd;
use std::time::Duration;

use wayland_client::protocol::wl_shm::{Format, WlShm};
use yambaru_color::Kind;
use yambaru_core::geometry::{Point, Rect, Size};

use super::flight::{arm, successor};
use super::pages::page;
use super::{Client, Session, State, Tile, plain_tiles, render_desktop, run, settle, sync, wait};
use crate::keyboard::{Action, Profile};
use crate::native::{Gesture, Phase};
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

fn commit(tile: &Tile, shm: &WlShm, width: i32, bands: [u8; 2], stripe: usize) {
    let mut file = tempfile::tempfile().unwrap();
    let stride = width * 4;
    for shade in bands {
        let mut block = [shade; 640 * 4 * 8];
        let block = &mut block[..stride as usize * 8];
        for row in block.chunks_exact_mut(stride as usize) {
            row[..stripe * 4].fill(224);
        }
        for _ in 0..30 {
            file.write_all(block).unwrap();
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
    commit(&tile, &shm, 320, bands, 0);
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

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_flush_contour_reaches_the_rounded_page_edge() {
    use crate::session::projected::tests::bind_viewporter;

    run(0, State::enable_desktop, async |session| {
        // Smithay rounds the 670-row mode up to 395 logical rows. The
        // fitted body has to stop at the framebuffer, not at row 671.5.
        let output = session.state.output(0, (0, 0).into(), 1.7, (1088, 670));
        session
            .state
            .connect_workspace(0, &output, &output.name())
            .unwrap();
        session.add_gpu_output(0, output).unwrap();
        desktop(session);
        let fill = async |session: &mut Session, shade| {
            let tile = Tile::map(session, shade).await;
            let (viewport, ..) = bind_viewporter(session, &tile.conn, &tile.root);
            viewport.set_destination(320, 395);
            tile.root.commit();
            tile.conn.flush().unwrap();
            settle(session).await;
            (tile, viewport)
        };
        let (first, _a) = fill(session, 210).await;
        session.state.shortcut(Action::NextWorkspace, None);
        settle(session).await;
        let (_second, _b) = fill(session, 70).await;
        animate(session).await;
        session
            .state
            .navigation_gesture(1, Gesture::Swipe, Phase::Begin);
        session.state.navigation_gesture(
            1,
            Gesture::Swipe,
            Phase::Update {
                delta: (0., 200.),
                scale: 1.,
                rotation: 0.,
            },
        );
        let shown = wait(session, 0).await;
        super::gray(session, 272, 339, 210);
        super::gray(session, 272, 340, 70);
        assert!(session.flip(shown, session.state.started.elapsed(), shown.frame));
        assert!(page(session, &first).is_some());
        session
            .state
            .navigation_gesture(1, Gesture::Swipe, Phase::End { cancelled: false });
        let release = wait(session, 0).await;
        super::gray(session, 272, 339, 210);
        assert!(session.flip(release, session.state.started.elapsed(), release.frame));
        let hit = |y| session.state.workspace_target_at((160., y / 1.7).into());
        assert_eq!(hit(339.9), Some(first.owner));
        assert_eq!(hit(340.), None);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_magnified_texel_keeps_its_phase_when_a_sliding_page_repaints() {
    use wayland_client::protocol::wl_output::Transform;

    use crate::session::projected::tests::bind_viewporter;

    run(0, State::enable_desktop, async |session| {
        let output = session.state.output(0, (0, 0).into(), 1.7, (1088, 816));
        session
            .state
            .connect_workspace(0, &output, &output.name())
            .unwrap();
        session.add_gpu_output(0, output).unwrap();
        desktop(session);
        let first = Tile::map(session, 73).await;
        let handle = first.queue.handle();
        let child = first
            .app
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&handle, ());
        let role = first.app.subcompositor.as_ref().unwrap().get_subsurface(
            &child,
            &first.root,
            &handle,
            (),
        );
        role.set_position(160, 0);
        let (root_view, shm, qh) = bind_viewporter(session, &first.conn, &first.root);
        let (child_view, ..) = bind_viewporter(session, &first.conn, &child);
        for viewport in [&root_view, &child_view] {
            viewport.set_source(0., 3072. - 1. / 256., 1., 2. / 256.);
        }
        root_view.set_destination(320, 480);
        child_view.set_destination(160, 480);
        child.set_buffer_transform(Transform::_90);
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[32; 3072 * 4]).unwrap();
        file.write_all(&[219; 1024 * 4]).unwrap();
        let pool = shm.create_pool(file.as_fd(), 4096 * 4, &qh, ());
        let repaint = || {
            for (surface, width, height) in [(&child, 4096, 1), (&first.root, 1, 4096)] {
                let buffer =
                    pool.create_buffer(0, width, height, width * 4, Format::Xrgb8888, &qh, ());
                surface.attach(Some(&buffer), 0, 0);
                surface.damage_buffer(0, 0, width, height);
                surface.commit();
            }
            first.conn.flush().unwrap();
        };
        repaint();
        settle(session).await;
        session.state.shortcut(Action::NextWorkspace, None);
        settle(session).await;
        let _second = Tile::map(session, 145).await;
        animate(session).await;
        session
            .state
            .navigation_gesture(1, Gesture::Swipe, Phase::Begin);
        session.state.navigation_gesture(
            1,
            Gesture::Swipe,
            Phase::Update {
                delta: (0., 804. / 1.7),
                scale: 1.,
                rotation: 0.,
            },
        );
        // The page is clipped by twelve rows. A re-based f32 source can
        // select the neighboring texel even well inside the visible area.
        let stripes = |s: &Session| {
            let pixels = s.resolved(0, Kind::Sdr).unwrap().1.as_chunks::<4>().0;
            std::array::from_fn::<_, 804, _>(|y| {
                [pixels[y * 1088 + 136][0], pixels[y * 1088 + 408][0]]
            })
        };
        let cached = wait(session, 0).await;
        let before = stripes(session);
        for column in 0..2 {
            assert!(before[0][column].abs_diff(32) <= 1);
            assert!(before[803][column].abs_diff(219) <= 1);
        }
        assert!(session.flip(cached, session.state.started.elapsed(), cached.frame));
        assert_eq!(page(session, &first).unwrap().1, 2);
        repaint();
        let live = wait(session, 0).await;
        for (y, (a, b)) in before.into_iter().zip(stripes(session)).enumerate() {
            assert!(
                a[0].abs_diff(b[0]) <= 1 && a[1].abs_diff(b[1]) <= 1,
                "row {y}: {a:?} vs {b:?}"
            );
        }
        assert!(session.flip(live, session.state.started.elapsed(), live.frame));
        assert_eq!(page(session, &first), None);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn fractional_swipe_and_release_share_the_confirmed_seam() {
    run(0, State::enable_desktop, async |session| {
        let output = session.state.output(0, (0, 0).into(), 1.7, (1088, 816));
        session
            .state
            .connect_workspace(0, &output, &output.name())
            .unwrap();
        session.add_gpu_output(0, output).unwrap();
        desktop(session);
        let (first, _a) = half_width(session, FIRST).await;
        settle(session).await;
        session.state.shortcut(Action::NextWorkspace, None);
        settle(session).await;
        let (second, _b) = half_width(session, SECOND).await;
        settle(session).await;
        animate(session).await;

        let swipe = |session: &mut Session, phase| {
            session.state.navigation_gesture(1, Gesture::Swipe, phase)
        };
        let bands = |session: &Session, seam: usize| {
            let pixels = session.resolved(0, Kind::Sdr).unwrap().1.as_chunks::<4>().0;
            for y in 0..816 {
                let (colors, row) = if y < seam {
                    (FIRST, 816 - seam + y)
                } else {
                    (SECOND, y - seam)
                };
                let [b, g, r, a] = pixels[y * 1088 + 272];
                assert_eq!([g, r, a], [b, b, 255]);
                assert!(
                    b.abs_diff(colors[row / 408]) <= 1,
                    "seam {seam}, row {y}: {b}"
                );
            }
        };
        // Travel by a fraction of a logical unit while keeping both peers
        // exposed. The first two updates have the same rounded intent.
        swipe(session, Phase::Begin);
        let mut images = None;
        for (delta, seam) in [(142., 241), (0.4, 242), (123., 451), (-123., 242)] {
            swipe(
                session,
                Phase::Update {
                    delta: (0., delta),
                    scale: 1.,
                    rotation: 0.,
                },
            );
            let frame = wait(session, 0).await;
            bands(session, seam);
            assert!(session.flip(frame, session.state.started.elapsed(), frame.frame));
            let pair = (
                page(session, &first).unwrap(),
                page(session, &second).unwrap(),
            );
            assert_eq!(pair, *images.get_or_insert(pair));
        }
        swipe(session, Phase::End { cancelled: false });
        let release = wait(session, 0).await;
        bands(session, 242);
        assert!(session.flip(release, session.state.started.elapsed(), release.frame));
        let at = |session: &Session, row: usize| {
            session
                .state
                .workspace_target_at((160., (row as f64 + 0.5) / 1.7).into())
        };
        assert_eq!(at(session, 241), Some(first.owner));
        assert_eq!(at(session, 242), None);
        session.workspace_time(PERIOD / 5).unwrap();
        let rejected = wait(session, 0).await;
        assert_eq!(at(session, 242), None);
        session.state.shortcut(Action::NextWorkspace, None);
        assert!(session.fail(rejected));
        let reversed = wait(session, 0).await;
        bands(session, 242);
        assert!(session.flip(reversed, session.state.started.elapsed(), reversed.frame));
        assert_eq!(at(session, 241), None);
        assert_eq!(at(session, 242), Some(second.owner));
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn strip_reversal_keeps_the_last_presented_crop() {
    render_desktop(async |session| {
        desktop(session);
        let (first, _a) = half_width(session, [55; 2]).await;
        settle(session).await;
        let (_second, _b) = half_width(session, [95; 2]).await;
        settle(session).await;
        let (_third, _c) = half_width(session, [155; 2]).await;
        settle(session).await;
        let (last, _d) = half_width(session, [215; 2]).await;
        settle(session).await;
        session.state.shortcut(Action::FocusLeft, None);
        settle(session).await;
        animate(session).await;

        let at = |s: &Session, x: usize| s.state.workspace_target_at((x as f64, 120.).into());
        assert_eq!(at(session, 639), Some(last.owner));
        session.state.shortcut(Action::FocusLeft, None);
        settle(session).await;
        session.workspace_time(PERIOD / 4).unwrap();
        let frame = wait(session, 0).await;
        let pixels = session.resolved(0, Kind::Sdr).unwrap().1.as_chunks::<4>().0;
        let seam = (0..640).find(|&x| pixels[120 * 640 + x][0] > 180).unwrap();
        assert!((481..640).contains(&seam));
        check(pixels, seam - 1, 120, 155);
        check(pixels, seam, 120, 215);
        assert!(session.flip(frame, session.state.started.elapsed(), frame.frame));
        settle(session).await;
        assert_eq!(at(session, seam), None, "departing tile took input");
        let public = super::super::cast::capture(session).await;
        check(public.as_chunks::<4>().0, seam, 120, 0);

        session.workspace_time(PERIOD * 3 / 4).unwrap();
        let rejected = wait(session, 0).await;
        let pixels = session.resolved(0, Kind::Sdr).unwrap().1.as_chunks::<4>().0;
        check(pixels, 0, 120, 55);
        check(pixels, 159, 120, 95);
        assert_ne!(at(session, 0), Some(first.owner));
        session.state.shortcut(Action::FocusRight, None);
        assert!(session.fail(rejected));
        let reversed = wait(session, 0).await;
        let pixels = session.resolved(0, Kind::Sdr).unwrap().1.as_chunks::<4>().0;
        check(pixels, seam - 1, 120, 155);
        check(pixels, seam, 120, 215);
        assert_eq!(at(session, seam), None);
        assert!(session.flip(reversed, session.state.started.elapsed(), reversed.frame));
        settle(session).await;
        assert_eq!(at(session, seam), Some(last.owner));
        session.workspace_time(PERIOD * 2).unwrap();
        settle(session).await;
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
    // The source quad ends at r. A partially covered last column can
    // contribute only if its center is inside the half-open source.
    assert_eq!(lit, (r - 0.5).ceil() as usize, "{r} vs {solid}..{lit}");
    assert!(solid as f64 <= r + 0.02);
    r
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn growing_to_the_work_area_keeps_both_horizontal_edges() {
    for action in [Action::ToggleFit, Action::ToggleMaximized] {
        render_desktop(async |session| {
            desktop(session);
            let (mut tile, shm) = half_width(session, [73; 2]).await;
            assert_eq!(width(session, &tile, 73).await, 320.);
            animate(session).await;

            session.state.shortcut(action.clone(), None);
            tile.focus(session, true);
            commit(&tile, &shm, 640, [185; 2], 0);
            assert_eq!(width(session, &tile, 185).await, 320.);
            session.workspace_time(PERIOD / 5).unwrap();
            let first = wait(session, 0).await;
            arm(session);
            session.workspace_time(PERIOD / 3).unwrap();
            let next = successor(session, first);
            assert!(session.flip(first, session.state.started.elapsed(), first.frame));
            assert_eq!(wait(session, 0).await, next);
            let edge = width(session, &tile, 185).await;
            assert!(320. < edge && edge < 640.);
            let hit = |x: f64, y: f64| session.state.workspace_target_at((x, y).into());
            assert_eq!(hit(edge - 1., 1.), Some(tile.owner));
            assert_eq!(hit(edge - 1., 479.), Some(tile.owner));
            assert_eq!(hit(edge, 240.), None);
            session.workspace_time(PERIOD).unwrap();
            assert_eq!(width(session, &tile, 185).await, 640.);

            session.state.shortcut(action, None);
            tile.focus(session, true);
            commit(&tile, &shm, 320, [73; 2], 0);
            assert_eq!(width(session, &tile, 73).await, 640.);
            session.workspace_time(PERIOD + PERIOD / 3).unwrap();
            let edge = width(session, &tile, 73).await;
            assert!(320. < edge && edge < 640.);
            session.workspace_time(PERIOD * 2).unwrap();
            assert_eq!(width(session, &tile, 73).await, 320.);
        });
    }
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_late_square_reply_after_a_rejected_landing_uses_its_real_fit() {
    render_desktop(async |session| {
        desktop(session);
        let (mut tile, shm) = half_width(session, [73; 2]).await;
        assert_eq!(width(session, &tile, 73).await, 320.);
        animate(session).await;
        session.state.shortcut(Action::ToggleFit, None);
        tile.focus(session, true);
        settle(session).await;
        session.workspace_time(PERIOD / 2).unwrap();
        let edge = width(session, &tile, 73).await;
        assert!(320. < edge && edge < 640.);
        // An ack with the old aspect changes the landing fit, not the
        // image edges at the already confirmed instant.
        commit(&tile, &shm, 320, [165; 2], 0);
        assert_eq!(width(session, &tile, 165).await, edge);
        session.workspace_time(PERIOD).unwrap();
        let rejected = wait(session, 0).await;
        assert!(session.fail(rejected));
        let hit = |s: &Session, x: f64| s.state.workspace_target_at((x, 240.).into());
        assert_eq!(hit(session, 0.), Some(tile.owner));
        assert_eq!(hit(session, edge), None);

        commit(&tile, &shm, 480, [185; 2], 0);
        let landing = wait(session, 0).await;
        let pixels = session.resolved(0, Kind::Sdr).unwrap().1.as_chunks::<4>().0;
        let edges = [(79, 0), (80, 185), (559, 185), (560, 0)];
        for (x, shade) in edges {
            check(pixels, x, 240, shade);
        }
        assert!(session.flip(landing, session.state.started.elapsed(), landing.frame));
        assert_eq!(session.workspace_scene_active(0), Some(false));
        for (x, shade) in edges {
            assert_eq!(hit(session, x as f64), (shade != 0).then_some(tile.owner));
        }
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn interrupting_an_unanswered_resize_with_a_move_restores_the_letterbox() {
    render_desktop(async |session| {
        desktop(session);
        let tile = Tile::map(session, 73).await;
        animate(session).await;
        for (x, w) in [(0, 640), (100, 320)] {
            let rect = Rect {
                origin: Point { x, y: 0 },
                size: Size::new(w, 480).unwrap(),
            };
            session
                .workspace_float(tile.owner.placement, Some(rect))
                .unwrap();
            settle(session).await;
        }
        for at in [PERIOD / 2, PERIOD] {
            session.workspace_time(at).unwrap();
            let frame = wait(session, 0).await;
            let pixels = session.resolved(0, Kind::Sdr).unwrap().1.as_chunks::<4>().0;
            check(pixels, 200, 79, 0);
            check(pixels, 200, 80, 73);
            assert!(session.flip(frame, session.state.started.elapsed(), frame.frame));
            assert_eq!(session.workspace_scene_active(0), Some(at < PERIOD));
            assert_eq!(session.state.workspace_target_at((200., 79.).into()), None);
            assert_eq!(
                session.state.workspace_target_at((200., 80.).into()),
                Some(tile.owner)
            );
        }
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn fullscreen_never_squeezes_a_fixed_width_stripe() {
    render_desktop(async |session| {
        desktop(session);
        let (mut tile, shm) = half_width(session, [73; 2]).await;
        assert_eq!(width(session, &tile, 73).await, 320.);
        // A fixed-width landmark stands in for terminal columns. Solid
        // fills alone miss a full buffer squeezed into a half-width tile.
        let check_stripe = |s: &Session, width: usize| {
            let pixels = s.resolved(0, Kind::Sdr).unwrap().1.as_chunks::<4>().0;
            for y in [0, 240, 479] {
                for x in 0..640 {
                    let shade = if x < 80 {
                        224
                    } else if x < width {
                        73
                    } else {
                        0
                    };
                    check(pixels, x, y, shade);
                }
            }
        };
        commit(&tile, &shm, 320, [73; 2], 80);
        let frame = wait(session, 0).await;
        check_stripe(session, 320);
        assert!(session.flip(frame, session.state.started.elapsed(), frame.frame));
        settle(session).await;
        animate(session).await;
        for (code, pressed, t) in [
            (125, true, 2),
            (33, true, 3),
            (33, false, 4),
            (125, false, 5),
        ] {
            session.input(TestInput::Key(code, pressed, t));
        }
        tile.focus(session, true);
        assert_eq!(tile.app.fullscreen, Some(true));
        commit(&tile, &shm, 640, [73; 2], 80);
        let rejected = wait(session, 0).await;
        check_stripe(session, 640);
        assert!(session.fail(rejected));
        assert_eq!(
            session.state.workspace_target_at((319., 8.).into()),
            Some(tile.owner)
        );
        assert_eq!(session.state.workspace_target_at((320., 8.).into()), None);
        let frame = wait(session, 0).await;
        check_stripe(session, 640);
        assert!(session.flip(frame, session.state.started.elapsed(), frame.frame));
        settle(session).await;
        assert_eq!(
            session.state.workspace_target_at((639., 8.).into()),
            Some(tile.owner)
        );
        assert_eq!(session.workspace_scene_active(0), Some(false));

        tile.app.toplevel.as_ref().unwrap().unset_fullscreen();
        tile.focus(session, true);
        assert_eq!(tile.app.fullscreen, Some(false));
        commit(&tile, &shm, 320, [185; 2], 0);
        assert_eq!(width(session, &tile, 185).await, 640.);
        let mut edge = 640.;
        for at in [PERIOD / 5, PERIOD / 2] {
            session.workspace_time(at).unwrap();
            let next = width(session, &tile, 185).await;
            assert!(320. < next && next < edge, "{at:?}: {edge} -> {next}");
            edge = next;
            let hit = |x: f64| session.state.workspace_target_at((x, 8.).into());
            assert_eq!(hit(edge - 0.01), Some(tile.owner));
            assert_eq!(hit(edge), None);
        }
        session.workspace_time(PERIOD).unwrap();
        assert_eq!(width(session, &tile, 185).await, 320.);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn returning_from_a_hidden_windowed_commit_waits_for_fullscreen() {
    render_desktop(async |session| {
        desktop(session);
        let (_first, _first_shm) = half_width(session, FIRST).await;
        settle(session).await;
        session.state.shortcut(Action::NextWorkspace, None);
        settle(session).await;
        let (mut tile, shm) = half_width(session, [73; 2]).await;
        settle(session).await;
        tile.app.toplevel.as_ref().unwrap().set_fullscreen(None);
        tile.focus(session, true);
        assert_eq!(tile.app.fullscreen, Some(true));
        commit(&tile, &shm, 640, [73; 2], 0);
        assert_eq!(width(session, &tile, 73).await, 640.);

        session.state.shortcut(Action::PreviousWorkspace, None);
        settle(session).await;
        tile.focus(session, false);
        assert_eq!(tile.app.fullscreen, Some(false));
        commit(&tile, &shm, 320, [185; 2], 0);
        settle(session).await;

        session.state.shortcut(Action::NextWorkspace, None);
        tile.focus(session, false);
        assert_eq!(tile.app.fullscreen, Some(true));
        let surface = session
            .workspace_surface(tile.owner.placement.window)
            .unwrap();
        assert_eq!(surface.committed().unwrap().geometry.size.width(), 320);
        assert!(surface.awaiting_size(tile.owner));
        assert!(session.state.workspace_barrier_for(0).is_some());
        commit(&tile, &shm, 640, [99; 2], 0);
        assert_eq!(width(session, &tile, 99).await, 640.);
        tile.focus(session, true);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn fullscreen_reply_on_a_departing_page_survives_reversal() {
    render_desktop(async |session| {
        desktop(session);
        let (_first, _first_shm) = half_width(session, FIRST).await;
        settle(session).await;
        session.state.shortcut(Action::NextWorkspace, None);
        settle(session).await;
        let (mut tile, shm) = half_width(session, [73; 2]).await;
        settle(session).await;
        animate(session).await;
        // Ack the original request, but don't attach its buffer yet. The
        // next workspace change withdraws size feedback for this window.
        tile.app.toplevel.as_ref().unwrap().set_fullscreen(None);
        tile.focus(session, true);
        assert_eq!(tile.app.fullscreen, Some(true));
        session.state.shortcut(Action::PreviousWorkspace, None);
        settle(session).await;
        // Do not dispatch the client queue for the replacement configure.
        commit(&tile, &shm, 640, [73; 2], 80);
        session.workspace_time(PERIOD / 5).unwrap();
        for returning in [false, true] {
            if returning {
                session.state.shortcut(Action::NextWorkspace, None);
            }
            let frame = wait(session, 0).await;
            let surface = session
                .workspace_surface(tile.owner.placement.window)
                .unwrap();
            assert_eq!(surface.committed().unwrap().geometry.size.width(), 640);
            assert_eq!(surface.awaiting_size(tile.owner), returning);
            let pixels = session.resolved(0, Kind::Sdr).unwrap().1.as_chunks::<4>().0;
            check(pixels, 160, 0, FIRST[1]);
            for (x, shade) in [(0, 224), (79, 224), (80, 73), (639, 73)] {
                check(pixels, x, 460, shade);
            }
            assert!(session.flip(frame, session.state.started.elapsed(), frame.frame));
            settle(session).await;
            assert_eq!(
                session.state.workspace_target_at((639., 460.).into()),
                returning.then_some(tile.owner)
            );
        }
    });
}

#[test]
#[ignore = "requires isolated Lavapipe, KVM timeline device and /dev/udmabuf"]
fn fullscreen_waits_for_the_acquire_fence_after_the_layout_deadline() {
    render_desktop(async |session| {
        desktop(session);
        let (mut tile, shm) = half_width(session, [73; 2]).await;
        assert_eq!(width(session, &tile, 73).await, 320.);
        animate(session).await;
        let release = crate::session::buffer::hold_acquire(session, &tile.conn, &tile.root);
        tile.app.toplevel.as_ref().unwrap().set_fullscreen(None);
        tile.focus(session, true);
        assert_eq!(tile.app.fullscreen, Some(true));
        commit(&tile, &shm, 640, [73; 2], 80);
        // The layout deadline can release the old frame, but the pending
        // reply cannot recenter its image or move the input region.
        let old = wait(session, 0).await;
        let surface = session
            .workspace_surface(tile.owner.placement.window)
            .unwrap();
        assert!(surface.awaiting_size(tile.owner));
        assert_eq!(surface.committed().unwrap().geometry.size.width(), 320);
        let pixels = session.resolved(0, Kind::Sdr).unwrap().1.as_chunks::<4>().0;
        check(pixels, 0, 240, 73);
        check(pixels, 320, 240, 0);
        assert!(session.flip(old, session.state.started.elapsed(), old.frame));
        assert_eq!(
            session.state.workspace_target_at((0., 240.).into()),
            Some(tile.owner)
        );
        assert_eq!(session.state.workspace_target_at((320., 240.).into()), None);
        release();
        let frame = wait(session, 0).await;
        let pixels = session.resolved(0, Kind::Sdr).unwrap().1.as_chunks::<4>().0;
        check(pixels, 79, 240, 224);
        check(pixels, 80, 240, 73);
        check(pixels, 639, 240, 73);
        assert!(session.flip(frame, session.state.started.elapsed(), frame.frame));
        assert_eq!(
            session.state.workspace_target_at((639., 240.).into()),
            Some(tile.owner)
        );
    });
}
