use std::io::ErrorKind;
use std::time::{Duration, Instant};

use wayland_client::delegate_noop;
use wayland_client::protocol::wl_callback;
use wayland_server::ListeningSocket;

use super::VirtualDisplay;
use crate::session::tests::{attach, receive};
use crate::session::{GraphicsConfig, Session, Target, TestInput};

#[test]
fn mode_bounds_include_the_full_image_budget() {
    for (width, height, rate, nanos) in [
        (64, 64, 1_000, 1_000_000_000),
        (8192, 2048, 59_940, 16_683_350),
        (2048, 8192, 240_000, 4_166_666),
    ] {
        let display = VirtualDisplay::new(width, height, rate).unwrap();
        assert_eq!(display.interval(), Duration::from_nanos(nanos));
    }
    for (width, height, rate) in [
        (63, 64, 60_000),
        (64, 63, 60_000),
        (8193, 64, 60_000),
        (64, 8193, 60_000),
        (4096, 4097, 60_000),
        (i32::MAX, i32::MAX, 60_000),
        (64, 64, 999),
        (64, 64, 240_001),
        (64, 64, u32::MAX),
    ] {
        assert_eq!(
            VirtualDisplay::new(width, height, rate).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
    }
}

fn desktop() -> (tempfile::TempDir, Session) {
    let dir = tempfile::tempdir().unwrap();
    let socket = ListeningSocket::bind_absolute(dir.path().join("private")).unwrap();
    let display = VirtualDisplay::new(96, 64, 59_940).unwrap();
    let session = Session::new(socket, Target::Private(display), || {}).unwrap();
    (dir, session)
}

#[test]
fn private_desktop_rejects_drm_leasing_before_first_dispatch() {
    let (_dir, mut session) = desktop();
    let error = session
        .configure_graphics(GraphicsConfig {
            drm_lease: true,
            ..Default::default()
        })
        .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Unsupported);
    assert!(!session.state.graphics.drm_lease);
}

#[test]
fn fixture_controls_cannot_change_the_private_desktop() {
    let (_dir, mut session) = desktop();
    session.dispatch().unwrap();
    let original = session.workspace_output(0).unwrap();
    session.input(TestInput::RemoveOutput(0));
    assert!(session.workspace_replug(1).is_err());
    #[cfg(feature = "test-input")]
    {
        assert!(session.mirror(1, yambaru_color::Target::SDR).is_err());
        assert!(session.workspace_time(Duration::ZERO).is_err());
        assert_eq!(session.workspace_pixel(0, 0, 0), None);
    }
    assert_eq!(session.workspace_output(0), Some(original));
    assert!(session.workspace_status(0).is_some());
    let [head] = session.state.heads.as_slice() else {
        panic!("expected exactly one private output");
    };
    assert_eq!(head.output.name(), "Yambaru-0");
    assert_eq!(head.output.current_scale().fractional_scale(), 1.0);
    let mode = head.output.current_mode().unwrap();
    assert_eq!(head.output.preferred_mode(), Some(mode));
    assert_eq!((mode.size.w, mode.size.h, mode.refresh), (96, 64, 59_940));
    assert_eq!(session.deadline(), None);
}

struct Frames;
delegate_noop!(Frames: ignore wl_callback::WlCallback);

#[test]
fn client_callbacks_wait_for_each_fractional_refresh() {
    let (_dir, mut session) = desktop();
    let file = tempfile::tempfile().unwrap();
    file.set_len(16384).unwrap();
    let (conn, mut queue, mut client, surface) = attach(&mut session, &file);
    let mut frames = conn.new_event_queue::<Frames>();

    // Simulate a draw that started more than a period ago. The second
    // request must still wait a full interval after the late presentation.
    let interval = Duration::from_nanos(16_683_350);
    let started = Instant::now() - 2 * interval;
    session.next_frame = started;
    session.state.dirty = true;
    let before = Instant::now();
    session.dispatch_virtual(started).unwrap();
    assert!(session.next_frame >= before + interval);

    // Keep ordinary request dispatch well before the first slot. Drive only
    // the presentation clock across each deadline, without sleeping.
    let first = Instant::now() + Duration::from_secs(60);
    session.next_frame = first;
    for due in [first, first + Duration::from_nanos(16_683_350)] {
        surface.frame(&frames.handle(), ());
        surface.commit();
        conn.display().sync(&queue.handle(), ());
        conn.flush().unwrap();
        session.dispatch().unwrap();
        assert_eq!(session.deadline(), Some(due));
        session
            .dispatch_virtual(due - Duration::from_nanos(1))
            .unwrap();
        receive(&mut queue, &mut client);
        assert_eq!(frames.dispatch_pending(&mut Frames).unwrap(), 0);

        session.dispatch_virtual(due).unwrap();
        receive(&mut queue, &mut client);
        assert_eq!(frames.dispatch_pending(&mut Frames).unwrap(), 1);
    }
}
