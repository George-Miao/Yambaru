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

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_late_native_flip_replaces_only_the_elapsed_motion_sample() {
    use wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind;

    use crate::session::presentation::Stamp;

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
        let ms = Duration::from_millis;
        session.workspace_time(ms(40)).unwrap();
        let first = wait(session, 0).await;
        arm(session);
        session.workspace_time(ms(80)).unwrap();
        let expired = successor(session, first);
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
        let old = x(session
            .state
            .head(0)
            .following
            .workspace
            .as_ref()
            .unwrap()
            .visuals());
        let stamp = Stamp {
            time: ms(80),
            sequence: 10,
            flags: Kind::empty(),
            variable: false,
        };
        // Supply the native prediction for this manually sampled receipt.
        let output = session.state.head(0);
        output.clock.presented(ms(30));
        output.following.workspace.as_mut().unwrap().prediction = Some(ms(80));
        let now = Instant::now();
        let gpu = session.gpu.as_mut().unwrap();
        assert!(gpu.confirm(&mut session.state, first, stamp, Some((now, true))));
        assert!(gpu.heads[0].queue.speculative().is_none());
        assert!(gpu.heads[0].deadline().is_some_and(|due| due <= now));
        assert_eq!(session.last_flip(0).unwrap().0, first);
        assert!(x(session.state.shown_visuals(0)) > old);
        assert!(!session.flip(expired, ms(100), 11));
        session.workspace_time(ms(120)).unwrap();
        let fresh = wait(session, 0).await;
        assert_ne!(fresh, expired);
        assert!(session.flip(fresh, ms(125), 12));
        assert!(x(session.state.shown_visuals(0)) < old);
        assert_eq!(session.workspace_keyboard().unwrap().1, Some(right.owner));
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
fn streaming_child_paces_on_its_own_image_without_starving_the_next_flip() {
    use std::io::Write;

    render_desktop(async |session| {
        let [tile, _right] = columns(session).await;
        let mut events = tile.conn.new_event_queue();
        let mut client = Client::default();
        let qh = events.handle();
        tile.conn.display().get_registry(&qh, ());
        sync(session, &tile.conn, &mut events, &mut client);
        let child = client.compositor.as_ref().unwrap().create_surface(&qh, ());
        let role = client
            .sub
            .as_ref()
            .unwrap()
            .get_subsurface(&child, &tile.root, &qh, ());
        role.set_desync();
        let paint = |gray| {
            let mut file = tempfile::tempfile().unwrap();
            file.write_all(&[gray; 16384]).unwrap();
            tile.app.attach_buffer(&tile.queue.handle(), &child, &file);
            tile.conn.flush().unwrap();
        };
        let request = |id| {
            child.frame(&qh, id);
            child.commit();
            tile.conn.flush().unwrap();
        };
        let feedback = client.presentation.clone().unwrap();
        let done =
            |s: &mut Session, events: &mut _, client: &mut _| sync(s, &tile.conn, events, client);
        let ms = Duration::from_millis;
        paint(92);
        tile.root.commit();
        tile.conn.flush().unwrap();
        settle(session).await;

        // The next refresh request arrives separately from the pixels.
        // The second image is still rendering behind the first submission.
        request(1);
        let first = wait(session, 0).await;
        arm(session);
        feedback.feedback(&child, &qh, 2);
        paint(120);
        let second = successor(session, first);
        request(2);
        assert!(done(session, &mut events, &mut client).is_empty());
        feedback.feedback(&child, &qh, 3);
        paint(176);
        session.dispatch().unwrap();
        assert!(session.flip(first, ms(10), 1));
        assert_eq!(done(session, &mut events, &mut client), [(1, 10)]);
        assert!(client.feedback.is_empty());
        assert_eq!(wait(session, 0).await, second);
        super::gray(session, 160, 240, 120);

        arm(session);
        let third = successor(session, second);
        assert!(session.flip(second, ms(20), 2));
        assert_eq!(done(session, &mut events, &mut client), [(2, 20)]);
        assert_eq!(client.feedback, [(2, Some(2))]);
        assert_eq!(wait(session, 0).await, third);
        super::gray(session, 160, 240, 176);

        // A newer pointer position needs another render, but cannot
        // postpone a matching callback on the already accepted image.
        session.input(TestInput::Motion(110., 240., 29));
        request(3);
        assert!(done(session, &mut events, &mut client).is_empty());
        assert!(session.flip(third, ms(30), 3));
        assert_eq!(done(session, &mut events, &mut client), [(3, 30)]);
        assert_eq!(client.feedback, [(2, Some(2)), (3, Some(3))]);

        // A changed input mask and a feedback request each require their own
        // presentation. Neither may ride the preceding image's grant.
        request(4);
        let fourth = wait(session, 0).await;
        arm(session);
        paint(100);
        let stale = successor(session, fourth);
        let empty = client.compositor.as_ref().unwrap().create_region(&qh, ());
        child.set_input_region(Some(&empty));
        request(5);
        assert!(done(session, &mut events, &mut client).is_empty());
        assert!(session.flip(fourth, ms(40), 4));
        assert_eq!(done(session, &mut events, &mut client), [(4, 40)]);
        let fifth = wait(session, 0).await;
        assert!(fifth.revision > stale.revision);
        feedback.feedback(&child, &qh, 6);
        request(6);
        assert!(done(session, &mut events, &mut client).is_empty());
        assert!(session.flip(fifth, ms(50), 5));
        assert_eq!(done(session, &mut events, &mut client), [(5, 50)]);
        assert_eq!(client.feedback, [(2, Some(2)), (3, Some(3))]);
        let sixth = wait(session, 0).await;
        assert!(session.flip(sixth, ms(60), 6));
        assert_eq!(done(session, &mut events, &mut client), [(6, 60)]);
        assert_eq!(client.feedback.last(), Some(&(6, Some(6))));

        // Losing an already extended receipt must not lose its callback.
        request(7);
        let lost = wait(session, 0).await;
        request(8);
        assert!(done(session, &mut events, &mut client).is_empty());
        assert!(session.fail(lost));
        assert!(done(session, &mut events, &mut client).is_empty());
        let replacement = wait(session, 0).await;
        assert!(session.flip(replacement, ms(70), 7));
        assert_eq!(done(session, &mut events, &mut client), [(7, 70), (8, 70)]);

        // The parent's publication moves the child without a child
        // commit. Dispatch the move before asking for another callback.
        request(9);
        let old = wait(session, 0).await;
        role.set_position(4, 0);
        tile.root.commit();
        assert!(done(session, &mut events, &mut client).is_empty());
        request(10);
        assert!(done(session, &mut events, &mut client).is_empty());
        assert!(session.flip(old, ms(80), 8));
        assert_eq!(done(session, &mut events, &mut client), [(9, 80)]);
        let moved = wait(session, 0).await;
        assert!(session.flip(moved, ms(90), 9));
        assert_eq!(done(session, &mut events, &mut client), [(10, 90)]);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn scrolling_preserves_a_newly_visible_child_until_its_input_changes() {
    use std::io::Write;

    render_desktop(async |session| {
        let [left, mut wide] = columns(session).await;
        super::plain_tiles(session);
        let mut events = left.conn.new_event_queue();
        let mut client = Client::default();
        let qh = events.handle();
        left.conn.display().get_registry(&qh, ());
        sync(session, &left.conn, &mut events, &mut client);
        let compositor = client.compositor.as_ref().unwrap();
        let child = compositor.create_surface(&qh, ());
        let sub = client
            .sub
            .as_ref()
            .unwrap()
            .get_subsurface(&child, &left.root, &qh, ());
        sub.set_desync();
        sub.set_position(59, 0);
        let view = client
            .viewporter
            .as_ref()
            .unwrap()
            .get_viewport(&child, &qh, ());
        view.set_destination(2, 64);
        let paint = |value| {
            let mut file = tempfile::tempfile().unwrap();
            file.write_all(&[value; 16384]).unwrap();
            left.app.attach_buffer(&left.queue.handle(), &child, &file);
            left.conn.flush().unwrap();
        };
        paint(112);
        left.root.commit();
        left.conn.flush().unwrap();
        settle(session).await;

        // The left column starts off screen. Its child sits 15 pixels
        // inside the edge that enters as we scroll away from the wide tile.
        let mut other = wide.conn.new_event_queue();
        let mut browser = Client::default();
        wide.conn.display().get_registry(&other.handle(), ());
        sync(session, &wide.conn, &mut other, &mut browser);
        session.state.shortcut(Action::ToggleFit, None);
        wide.focus(session, true);
        let viewport = browser
            .viewporter
            .unwrap()
            .get_viewport(&wide.root, &other.handle(), ());
        viewport.set_destination(640, 480);
        wide.root.commit();
        wide.conn.flush().unwrap();
        settle(session).await;
        session
            .set_workspace_scene(SceneProfile {
                timing: Timing::new(200, 200, 200, 200, 200).unwrap(),
                ..session.state.scene_profile().unwrap()
            })
            .unwrap();
        settle(session).await;
        session.state.shortcut(Action::FocusLeft, None);
        let launch = wait(session, 0).await;
        let ms = Duration::from_millis;
        assert!(session.flip(launch, ms(0), 1));
        session.workspace_time(ms(8)).unwrap();
        let start = wait(session, 0).await;
        assert!(session.flip(start, ms(8), 2));
        session.workspace_time(ms(16)).unwrap();
        let first = wait(session, 0).await;
        arm(session);
        session.workspace_time(ms(24)).unwrap();
        let entering = successor(session, first);
        paint(188);
        session.dispatch().unwrap();
        super::gray(session, 1, 240, 73);
        assert!(session.flip(first, ms(16), 3));
        assert_eq!(wait(session, 0).await, entering);
        super::gray(session, 1, 240, 112);

        arm(session);
        session.workspace_time(ms(32)).unwrap();
        let stale = successor(session, entering);
        child.set_input_region(Some(&compositor.create_region(&qh, ())));
        child.commit();
        left.conn.flush().unwrap();
        session.dispatch().unwrap();
        assert!(session.flip(entering, ms(24), 4));
        let fresh = wait(session, 0).await;
        assert!(fresh.revision > stale.revision);
        super::gray(session, 12, 240, 188);
        assert!(session.flip(fresh, ms(32), 5));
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
