use std::io::Write;
use std::time::{Duration, Instant};

use wayland_client::protocol::wl_surface::WlSurface;
use yambaru_render::Target;

use super::flight::{arm, successor};
use super::{Session, State, TestInput, Tile, columns, gray, pixel, run, settle, wait};
use crate::keyboard::Action;
use crate::native::{Gesture, Phase};

fn present(session: &mut Session, target: Target) {
    assert!(session.flip(target, session.state.started.elapsed(), target.frame));
}

fn paint(tile: &Tile, surface: &WlSurface, shade: u8) {
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&[shade; 16384]).unwrap();
    tile.app.attach_buffer(&tile.queue.handle(), surface, &file);
    tile.conn.flush().unwrap();
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn moving_away_preserves_the_prepared_cursor_erase_on_the_old_output() {
    run(2, State::enable_desktop, async |session| {
        let _clients = columns(session).await;
        super::plain_tiles(session);
        settle(session).await;
        let white = |pixel: [u8; 4]| pixel.into_iter().all(|c| c >= 254);
        session.input(TestInput::Motion(638., 240., 2));
        let left = wait(session, 0).await;
        let right = wait(session, 1).await;
        gray(session, 639, 240, 255);
        assert!(white(pixel(session, 1, 0, 360)));

        arm(session);
        session.input(TestInput::Motion(800., 240., 3));
        let erase = successor(session, left);
        // The first display still *shows* a cursor. Its next image does not.
        session.input(TestInput::Motion(820., 240., 4));
        session.dispatch().unwrap();
        present(session, left);
        assert_eq!(wait(session, 0).await, erase);
        gray(session, 639, 240, 185);
        present(session, erase);
        present(session, right);
        let moved = wait(session, 1).await;
        assert!(white(pixel(session, 1, 270, 360)));
        assert!(!white(pixel(session, 1, 0, 360)));
        assert!(session.gpu.as_ref().unwrap().heads[0].queue.is_idle());
        present(session, moved);
        settle(session).await;
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_cursor_child_can_enter_and_leave_a_peer_without_its_hotspot() {
    run(2, State::enable_desktop, async |session| {
        let [_left, mut tile] = columns(session).await;
        let qh = tile.queue.handle();
        let pointer = tile.app.seat.as_ref().unwrap().get_pointer(&qh, ());
        tile.conn.flush().unwrap();
        settle(session).await;
        session.input(TestInput::Motion(430., 240., 2));
        tile.focus(session, true);
        let compositor = tile.app.compositor.as_ref().unwrap();
        let root = compositor.create_surface(&qh, ());
        let child = compositor.create_surface(&qh, ());
        pointer.set_cursor(tile.app.pointer_enter.unwrap(), Some(&root), 0, 0);
        let role = tile
            .app
            .subcompositor
            .as_ref()
            .unwrap()
            .get_subsurface(&child, &root, &qh, ());
        role.set_position(128, 0);
        paint(&tile, &child, 210);
        paint(&tile, &root, 32);
        settle(session).await;

        session.input(TestInput::Motion(520., 240., 3));
        let entered = wait(session, 1).await;
        assert!(pixel(session, 1, 27, 375)[0].abs_diff(210) <= 1);
        present(session, entered);
        let left = wait(session, 0).await;
        gray(session, 530, 250, 32);
        present(session, left);
        paint(&tile, &child, 120);
        root.commit();
        tile.conn.flush().unwrap();
        let changed = wait(session, 1).await;
        assert!(pixel(session, 1, 27, 375)[0].abs_diff(120) <= 1);
        // Start clearing the right head behind the changed cursor image.
        let gpu = session.gpu.as_mut().unwrap();
        gpu.heads[1]
            .arm(
                &session.state,
                None,
                gpu.epoch,
                &mut gpu.revision,
                Instant::now(),
            )
            .unwrap();
        session.input(TestInput::Motion(430., 240., 4));
        session.dispatch().unwrap();
        let erase = session.state.head(1).following.rendering.unwrap();
        // The root is on the left, the child below the right display. A
        // bounding box over both would incorrectly supersede the erase.
        role.set_position(260, 250);
        root.commit();
        tile.conn.flush().unwrap();
        session.input(TestInput::Motion(440., 240., 5));
        session.dispatch().unwrap();
        present(session, changed);
        let cleared = wait(session, 1).await;
        assert_eq!(cleared, erase);
        assert!(pixel(session, 1, 27, 375)[0].abs_diff(120) > 1);
        present(session, cleared);
        settle(session).await;
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn local_root_and_child_updates_preserve_poses_but_new_size_limits_replace_them() {
    run(2, State::enable_desktop, async |session| {
        let [tile, other] = columns(session).await;
        let qh = other.queue.handle();
        let child = other
            .app
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&qh, ());
        let role =
            other
                .app
                .subcompositor
                .as_ref()
                .unwrap()
                .get_subsurface(&child, &other.root, &qh, ());
        role.set_desync();
        paint(&other, &child, 82);
        other.root.commit();
        other.conn.flush().unwrap();
        // The focus change in columns acknowledged a new XDG configure.
        // Publish that role change before testing steady-state updates.
        tile.root.commit();
        tile.conn.flush().unwrap();
        session.input(TestInput::Motion(800., 240., 2));
        settle(session).await;
        // Hold an accepted image on the peer. A spurious request cannot
        // disappear into a no-damage comparison before we observe it.
        session.input(TestInput::Motion(840., 240., 3));
        let peer = wait(session, 1).await;
        paint(&tile, &tile.root, 91);
        let first = wait(session, 0).await;
        gray(session, 160, 240, 91);
        assert!(!session.gpu.as_ref().unwrap().heads[1].queue.has_plan());
        arm(session);
        paint(&other, &child, 120);
        let second = successor(session, first);
        paint(&tile, &tile.root, 146);
        session.dispatch().unwrap();
        assert!(!session.gpu.as_ref().unwrap().heads[1].queue.has_plan());
        present(session, first);
        assert_eq!(wait(session, 0).await, second);
        gray(session, 160, 240, 91);
        gray(session, 480, 240, 120);
        present(session, second);
        let third = wait(session, 0).await;
        gray(session, 160, 240, 146);
        present(session, peer);

        arm(session);
        paint(&tile, &tile.root, 166);
        let stale = successor(session, third);
        tile.app.toplevel.as_ref().unwrap().set_min_size(400, 0);
        paint(&tile, &tile.root, 206);
        session.dispatch().unwrap();
        present(session, third);
        let resized = wait(session, 0).await;
        assert!(resized.revision > stale.revision);
        let slot = session
            .workspace_scene()
            .unwrap()
            .views(tile.owner.output)
            .find(|v| v.target == tile.owner)
            .unwrap()
            .slot;
        assert!(slot.size.width() >= 400);
        let center = ((slot.origin.x.max(0) as i64 + slot.right().min(640)) / 2) as u32;
        gray(session, center, 240, 206);
        present(session, resized);
        settle(session).await;
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn repeated_swipe_offsets_leave_a_slow_peer_asleep() {
    run(2, State::enable_desktop, async |session| {
        let _first = columns(session).await;
        session.state.shortcut(Action::NextWorkspace, None);
        settle(session).await;
        let _second = Tile::map(session, 210).await;
        let swipe = |s: &mut Session, phase| s.state.navigation_gesture(1, Gesture::Swipe, phase);
        let move_by = |dy| Phase::Update {
            delta: (0., dy),
            scale: 1.,
            rotation: 0.,
        };
        swipe(session, Phase::Begin);
        swipe(session, move_by(130.));
        settle(session).await;
        // Give the idle output a later slot. A needless plan would wake it
        // even if it ultimately discarded the unchanged image.
        session.gpu.as_mut().unwrap().heads[1].next = Instant::now() + Duration::from_secs(2);
        swipe(session, move_by(120.));
        let frame = wait(session, 0).await;
        gray(session, 160, 125, 73);
        gray(session, 160, 430, 210);
        assert!(session.gpu.as_ref().unwrap().heads[1].queue.is_idle());
        present(session, frame);
        session.gpu.as_mut().unwrap().heads[1].next = Instant::now();
        swipe(session, Phase::End { cancelled: true });
        settle(session).await;
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_live_effect_tick_is_not_an_idle_measurement_boundary() {
    use yambaru_render::effects::Program;

    use crate::GraphicsConfig;

    super::render(2, async |session| {
        settle(session).await;
        session
            .configure_graphics(GraphicsConfig {
                effect: Some(Program::bundled().unwrap()),
                ..Default::default()
            })
            .unwrap();
        let left = wait(session, 0).await;
        let right = wait(session, 1).await;
        present(session, left);
        let next = wait(session, 0).await;
        assert!(!session.gpu.as_ref().unwrap().heads[1].queue.has_plan());
        present(session, next);
        present(session, right);
        assert!(!session.reset_metrics());
        session.fixture_time(0);
        settle(session).await;
        assert!(session.metrics_ready());
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_bufferless_size_limit_updates_the_provisional_configure() {
    use crate::session::tests::configure_window;

    run(1, State::enable_desktop, async |session| {
        let mut tile = Tile::map(session, 73).await;
        let root = configure_window(session, &tile.conn, &mut tile.queue, &mut tile.app);
        let id = session
            .workspace_scene()
            .unwrap()
            .desktop()
            .windows()
            .find(|&id| id != tile.owner.placement.window)
            .unwrap();
        let width = |s: &Session| {
            s.workspace_scene()
                .unwrap()
                .control()
                .feedback(id)
                .unwrap()
                .size
                .width()
        };
        assert!(width(session) < 500);
        tile.app.toplevel.as_ref().unwrap().set_min_size(500, 0);
        root.commit();
        tile.conn.flush().unwrap();
        settle(session).await;
        assert_eq!(width(session), 500);
        assert!(session.workspace_surface(id).unwrap().committed().is_none());
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_stationary_share_ghost_tracks_new_pixels_on_its_destination() {
    run(2, State::enable_desktop, async |session| {
        let [tile, _other] = columns(session).await;
        tile.root.commit();
        tile.conn.flush().unwrap();
        session.input(TestInput::Motion(160., 240., 2));
        settle(session).await;
        session.input(TestInput::Key(125, true, 3));
        session.input(TestInput::Key(42, true, 4));
        session.input(TestInput::Button(0x110, true, 5));
        session.input(TestInput::Motion(800., 240., 6));
        let first = wait(session, 1).await;
        assert!(session.state.drag_preview().unwrap().ghost.is_some());
        let before = pixel(session, 1, 300, 390)[0];
        present(session, first);
        settle(session).await;
        paint(&tile, &tile.root, 220);
        let changed = wait(session, 1).await;
        let after = pixel(session, 1, 300, 390)[0];
        assert!(
            after > before,
            "ghost stayed at {before} or darkened to {after}"
        );
        present(session, changed);
        session.input(TestInput::Button(0x110, false, 7));
        session.input(TestInput::Key(42, false, 8));
        session.input(TestInput::Key(125, false, 9));
        settle(session).await;
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn an_accepted_child_can_pace_a_frame_while_the_other_display_swipes() {
    use super::{Client, sync};

    run(2, State::enable_desktop, async |session| {
        let [left, peer] = columns(session).await;
        let output = session.workspace_output(1).unwrap();
        let workspace = session
            .workspace_scene()
            .unwrap()
            .desktop()
            .active(output)
            .unwrap();
        session
            .workspace_move_home(peer.owner.placement.window, workspace)
            .unwrap();
        settle(session).await;
        session.workspace_focus(left.owner).unwrap();
        let mut events = peer.conn.new_event_queue();
        let mut client = Client::default();
        let qh = events.handle();
        peer.conn.display().get_registry(&qh, ());
        sync(session, &peer.conn, &mut events, &mut client);
        let child = client.compositor.as_ref().unwrap().create_surface(&qh, ());
        let role = client
            .sub
            .as_ref()
            .unwrap()
            .get_subsurface(&child, &peer.root, &qh, ());
        role.set_desync();
        paint(&peer, &child, 120);
        peer.root.commit();
        peer.conn.flush().unwrap();
        settle(session).await;
        child.frame(&qh, 1);
        paint(&peer, &child, 180);
        let accepted = wait(session, 1).await;
        assert!(pixel(session, 1, 240, 360)[0].abs_diff(180) <= 1);
        session
            .state
            .navigation_gesture(1, Gesture::Swipe, Phase::Begin);
        session.state.navigation_gesture(
            1,
            Gesture::Swipe,
            Phase::Update {
                delta: (0., -120.),
                scale: 1.,
                rotation: 0.,
            },
        );
        assert!(session.state.navigation_blocked());
        child.frame(&qh, 2);
        child.commit();
        assert!(sync(session, &peer.conn, &mut events, &mut client).is_empty());
        assert!(session.flip(accepted, Duration::from_millis(44), 44));
        assert_eq!(
            sync(session, &peer.conn, &mut events, &mut client),
            [(1, 44), (2, 44)]
        );
        session
            .state
            .navigation_gesture(1, Gesture::Swipe, Phase::End { cancelled: true });
        settle(session).await;
    });
}
