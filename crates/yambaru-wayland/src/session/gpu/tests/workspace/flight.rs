use std::time::{Duration, Instant};

use wayland_client::protocol::wl_pointer;
use wayland_client::{Connection, Dispatch, QueueHandle};
use yambaru_render::Target;

use super::{
    Client, SceneProfile, Session, TestInput, Timing, columns, render_desktop, settle, sync, wait,
};
use crate::keyboard::Action;

// Supply just the controller's permission to run ahead. The fixture clock
// and the two independent KMS decisions remain under the test's control.
pub(super) fn arm(session: &mut Session) {
    let gpu = session.gpu.as_mut().unwrap();
    gpu.heads[0]
        .arm(
            &session.state,
            None,
            gpu.epoch,
            &mut gpu.revision,
            Instant::now(),
        )
        .unwrap();
}

pub(super) fn successor(session: &mut Session, accepted: Target) -> Target {
    session.dispatch().unwrap();
    let rendered = session
        .state
        .head(0)
        .following
        .rendering
        .expect("second image");
    let gpu = session.gpu.as_ref().unwrap();
    let queue = &gpu.heads[0].queue;
    assert_eq!(queue.speculative(), Some(rendered));
    assert_eq!(queue.submitted(), Some(accepted));
    assert_eq!(queue.deadline(), None, "a blocked fence must not spin");
    assert!(!session.flip(rendered, Duration::ZERO, 99));
    assert_eq!(session.pending_target(0), Some(accepted));
    rendered
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_keyboard_move_arms_the_next_pose_without_an_unrelated_commit() {
    render_desktop(async |session| {
        let [_left, right] = columns(session).await;
        session
            .set_workspace_scene(SceneProfile {
                timing: Timing::new(0, 200, 200, 0, 0).unwrap(),
                ..Default::default()
            })
            .unwrap();
        settle(session).await;
        session.state.shortcut(Action::MoveColumnLeft, None);
        settle(session).await;
        assert_eq!(session.workspace_scene_active(0), Some(true));
        let x = |visuals: &[crate::session::workspaces::Visual]| {
            visuals
                .iter()
                .find(|v| v.target == right.owner)
                .unwrap()
                .sample
                .slot
                .origin
                .x
        };
        let start = x(session.state.shown_visuals(0));
        let ms = Duration::from_millis;
        session.workspace_time(ms(40)).unwrap();
        let first = wait(session, 0).await;
        let a = x(session
            .state
            .head(0)
            .queued
            .workspace
            .as_ref()
            .unwrap()
            .visuals());
        assert!(a < start);
        assert_eq!(session.gpu.as_ref().unwrap().heads[0].deadline(), None);
        arm(session);
        // No dirty request and no flip: an ongoing animation itself must
        // make another composition due. Advance only its sampling clock.
        assert!(
            session.gpu.as_ref().unwrap().heads[0]
                .queue
                .due(Instant::now())
                .is_some()
        );
        session.workspace_time(ms(120)).unwrap();
        let next = successor(session, first);
        let b = x(session
            .state
            .head(0)
            .following
            .workspace
            .as_ref()
            .unwrap()
            .visuals());
        assert!(b < a);
        assert_eq!(x(session.state.shown_visuals(0)), start);
        assert!(session.flip(first, ms(50), 1));
        assert_eq!(x(session.state.shown_visuals(0)), a);
        assert_eq!(wait(session, 0).await, next);
        assert_eq!(x(session.state.shown_visuals(0)), a);
        assert!(session.flip(next, ms(130), 2));
        assert_eq!(x(session.state.shown_visuals(0)), b);
        assert_eq!(session.workspace_keyboard().unwrap().1, Some(right.owner));
        session.workspace_time(ms(200)).unwrap();
        settle(session).await;
        assert_eq!(session.workspace_scene_active(0), Some(false));
    });
}

#[derive(Default)]
struct Pointer(Vec<f64>);

impl Dispatch<wl_pointer::WlPointer, ()> for Pointer {
    fn event(
        pointer: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_pointer::Event::Motion { surface_x, .. } = event {
            pointer.0.push(surface_x);
        }
    }
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_moving_tile_remaps_the_stationary_pointer_without_replacing_its_successor() {
    render_desktop(async |session| {
        let [_left, mut right] = columns(session).await;
        let mut events = right.conn.new_event_queue();
        let mut pointer = Pointer::default();
        right
            .app
            .seat
            .as_ref()
            .unwrap()
            .get_pointer(&events.handle(), ());
        right.conn.flush().unwrap();
        session.input(TestInput::Motion(480., 240., 2));
        session
            .set_workspace_scene(SceneProfile {
                timing: Timing::new(0, 200, 200, 0, 0).unwrap(),
                ..Default::default()
            })
            .unwrap();
        settle(session).await;
        session.state.shortcut(Action::MoveColumnLeft, None);
        settle(session).await;
        right.focus(session, true);
        events.dispatch_pending(&mut pointer).unwrap();
        pointer.0.clear();

        // The client stays under the cursor for the first few flips. Only
        // the local coordinates change, and only on confirmed presentation.
        let ms = Duration::from_millis;
        session.workspace_time(ms(8)).unwrap();
        let mut first = wait(session, 0).await;
        let mut replaced = 0;
        for n in 1..=3 {
            arm(session);
            session.workspace_time(ms((n + 1) * 8)).unwrap();
            let next = successor(session, first);
            assert!(session.flip(first, ms(n * 8), n));
            first = wait(session, 0).await;
            replaced += usize::from(first != next);
            right.focus(session, true);
            events.dispatch_pending(&mut pointer).unwrap();
            assert_eq!(pointer.0.len(), n as usize);
        }
        assert!(pointer.0.windows(2).all(|x| x[0] < x[1]));
        assert_eq!(replaced, 0);

        // A real commit dispatched with the flip must still supersede the
        // queued sample. Its input mask only becomes effective on its flip.
        arm(session);
        session.workspace_time(ms(36)).unwrap();
        let stale = successor(session, first);
        let empty = right
            .app
            .compositor
            .as_ref()
            .unwrap()
            .create_region(&right.queue.handle(), ());
        right.root.set_input_region(Some(&empty));
        right.root.commit();
        right.conn.flush().unwrap();
        assert!(session.flip(first, ms(32), 4));
        let latest = wait(session, 0).await;
        assert!(latest.revision > stale.revision);
        let hit = |s: &Session| s.state.workspace_target_at((480., 240.).into());
        assert_eq!(hit(session), Some(right.owner));
        assert!(session.flip(latest, ms(40), 5));
        assert_eq!(hit(session), None);
        session.workspace_time(ms(200)).unwrap();
        settle(session).await;
    });
}
#[test]
#[ignore = "requires isolated Lavapipe"]
fn reversal_waits_for_the_preceding_pose_instead_of_jumping_back() {
    render_desktop(async |session| {
        let [_left, right] = columns(session).await;
        session
            .set_workspace_scene(SceneProfile {
                timing: Timing::new(0, 200, 200, 0, 0).unwrap(),
                ..Default::default()
            })
            .unwrap();
        settle(session).await;
        session.state.shortcut(Action::MoveColumnLeft, None);
        settle(session).await;
        let x = |s: &Session| {
            s.state
                .shown_visuals(0)
                .iter()
                .find(|v| v.target == right.owner)
                .unwrap()
                .sample
                .slot
                .origin
                .x
        };
        let start = x(session);
        let ms = Duration::from_millis;
        session.workspace_time(ms(80)).unwrap();
        let first = wait(session, 0).await;
        arm(session);
        session.state.shortcut(Action::MoveColumnRight, None);
        session.dispatch().unwrap();
        assert!(session.state.head(0).following.rendering.is_none());
        assert_eq!(x(session), start);
        assert!(session.flip(first, ms(85), 1));
        let intermediate = x(session);
        assert!(intermediate < start);
        let reversed = wait(session, 0).await;
        assert!(session.flip(reversed, ms(100), 2));
        assert_eq!(x(session), intermediate);
        session.workspace_time(ms(300)).unwrap();
        settle(session).await;
        assert_eq!(x(session), start);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn two_live_callback_prefixes_and_feedback_follow_their_own_flips() {
    render_desktop(async |session| {
        let [tile, _other] = columns(session).await;
        let mut events = tile.conn.new_event_queue();
        let mut client = Client::default();
        let qh = events.handle();
        tile.conn.display().get_registry(&qh, ());
        sync(session, &tile.conn, &mut events, &mut client);
        let request = |client: &Client, id| {
            tile.root.frame(&qh, id);
            client
                .presentation
                .as_ref()
                .unwrap()
                .feedback(&tile.root, &qh, id);
            tile.root.commit();
            tile.conn.flush().unwrap();
        };
        let hit = |s: &Session| s.state.workspace_target_at((160., 240.).into());
        assert_eq!(hit(session), Some(tile.owner));
        request(&client, 1);
        let first = wait(session, 0).await;
        arm(session);
        let empty = client.compositor.as_ref().unwrap().create_region(&qh, ());
        tile.root.set_input_region(Some(&empty));
        request(&client, 2);
        let next = successor(session, first);
        assert_eq!(hit(session), Some(tile.owner));
        assert!(sync(session, &tile.conn, &mut events, &mut client).is_empty());
        assert!(client.feedback.is_empty());
        assert!(session.flip(first, Duration::from_millis(21), 51));
        assert_eq!(
            sync(session, &tile.conn, &mut events, &mut client),
            [(1, 21)]
        );
        assert_eq!(client.feedback, [(1, Some(51))]);
        assert_eq!(wait(session, 0).await, next);
        assert_eq!(hit(session), Some(tile.owner));
        assert!(session.flip(next, Duration::from_millis(34), 52));
        assert_eq!(hit(session), None);
        assert_eq!(
            sync(session, &tile.conn, &mut events, &mut client),
            [(2, 34)]
        );
        assert_eq!(client.feedback, [(1, Some(51)), (2, Some(52))]);
        assert!(!session.flip(next, Duration::from_millis(42), 53));
        settle(session).await;
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_new_revision_cancels_only_the_successor_and_a_failed_flip_cancels_both() {
    render_desktop(async |session| {
        let _tiles = columns(session).await;
        let move_to = |session: &mut Session, x| session.input(TestInput::Motion(x, 240., 1));
        move_to(session, 60.);
        let first = wait(session, 0).await;
        arm(session);
        move_to(session, 170.);
        let old = successor(session, first);
        move_to(session, 260.);
        session.dispatch().unwrap();
        assert!(session.state.head(0).following.rendering.is_none());
        assert_eq!(session.pending_target(0), Some(first));
        assert!(session.flip(first, Duration::from_millis(10), 1));
        let current = wait(session, 0).await;
        assert!(current.revision > old.revision);
        assert_eq!(session.last_flip(0).unwrap().0, first);
        arm(session);
        move_to(session, 350.);
        let dependent = successor(session, current);
        assert!(session.fail(current));
        assert!(!session.flip(dependent, Duration::from_millis(30), 3));
        let retry = wait(session, 0).await;
        assert!(retry.revision > dependent.revision);
        assert_eq!(session.last_flip(0).unwrap().0, first);
        assert!(session.flip(retry, Duration::from_millis(40), 4));
        settle(session).await;
    });
}
