use std::fs::File;
use std::io::Write;
use std::time::Duration;

use wayland_server::ListeningSocket;

use crate::native::{Gesture, Phase};
use crate::session::tests::attach;
use crate::session::{Session, Target, TestInput};

fn buffer(gray: u8) -> File {
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&[gray; 16384]).unwrap();
    file
}

fn fixture() -> Session {
    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("swipe")).unwrap();
    let mut session = Session::new(
        listener,
        Target::Virtual {
            width: 256,
            height: 192,
        },
        || {},
    )
    .unwrap();
    session.state.enable_workspaces().unwrap();
    session
        .state
        .connect_workspace(0, &session.outputs[0].head, "test")
        .unwrap();
    session.workspace_time(Duration::ZERO).unwrap();
    session.input(TestInput::Motion(239., 172., 1));
    session
}

fn swipe(session: &mut Session, phase: Phase) {
    session.state.navigation_gesture(1, Gesture::Swipe, phase);
}

fn shift(y: f64) -> Phase {
    Phase::Update {
        delta: (0., y),
        scale: 1.,
        rotation: 0.,
    }
}

#[test]
fn released_swipe_restores_a_static_tile_without_another_client_reply() {
    let mut session = fixture();
    let _client = attach(&mut session, &buffer(73));
    let output = session.workspace_output(0).unwrap();
    let target = session
        .workspace_scene()
        .unwrap()
        .views(output)
        .next()
        .unwrap()
        .target;
    let window = target.placement.window;
    let request = session
        .workspace_surface(window)
        .unwrap()
        .requested()
        .unwrap();
    assert_eq!(session.workspace_pixel(0, 64, 96), Some([73; 3]));

    // Never dispatch the client queue again, including activation serials.
    for direction in [-1., 1.] {
        swipe(&mut session, Phase::Begin);
        swipe(&mut session, shift(direction * 60.));
        session.dispatch().unwrap();
        assert_eq!(
            session.workspace_status(0).unwrap().offset,
            direction as i32 * 60
        );
        swipe(&mut session, shift(direction * 60.));
        swipe(&mut session, Phase::End { cancelled: false });
        session.dispatch().unwrap();
        assert_eq!(session.state.workspace_barrier_for(0), None);
        assert_eq!(session.workspace_status(0).unwrap().offset, 0);
        assert_eq!(
            session.workspace_pixel(0, 64, 96) == Some([73; 3]),
            direction > 0.
        );
    }
    let surface = session.workspace_surface(window).unwrap();
    assert_eq!(surface.requested(), Some(request));
    assert!(!surface.awaiting_size(target));
}

#[test]
fn a_client_commit_during_a_swipe_updates_the_page_and_resize_barrier() {
    let mut session = fixture();
    let (conn, queue, client, surface) = attach(&mut session, &buffer(73));
    let output = session.workspace_output(0).unwrap();
    let target = session
        .workspace_scene()
        .unwrap()
        .views(output)
        .next()
        .unwrap()
        .target;
    swipe(&mut session, Phase::Begin);
    swipe(&mut session, shift(-36.));
    session.dispatch().unwrap();
    swipe(&mut session, shift(-8.));
    session.dispatch().unwrap();
    assert_eq!(session.workspace_status(0).unwrap().offset, -44);
    assert_eq!(session.workspace_pixel(0, 24, 52), Some([73; 3]));

    // New content and placement constraints coincide with a pure offset.
    // The resize still requires an answer. The old page cannot be reused.
    client.toplevel.as_ref().unwrap().set_min_size(256, 192);
    client.attach_buffer(&queue.handle(), &surface, &buffer(163));
    conn.flush().unwrap();
    swipe(&mut session, shift(-8.));
    session.dispatch().unwrap();
    let tile = session.workspace_surface(target.placement.window).unwrap();
    assert!(tile.awaiting_size(target));
    assert_eq!(tile.requested().unwrap().feedback.size.width(), 256);
    // Draw the timed-out configuration with the actual committed buffer,
    // without depending on the test runner's wall clock.
    session
        .dispatch_virtual(session.state.started + Duration::from_secs(10))
        .unwrap();
    assert_eq!(session.workspace_status(0).unwrap().offset, -52);
    assert_eq!(session.workspace_pixel(0, 180, 44), Some([163; 3]));
    assert_ne!(session.workspace_pixel(0, 24, 44), Some([163; 3]));
}
