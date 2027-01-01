use std::time::Duration;

use wayland_server::ListeningSocket;
use yambaru_color::Kind;

use super::super::cast;
use super::{
    SceneProfile, Session, TestInput, Timing, columns, render_desktop, settle, unshaded, wait,
};
use crate::keyboard::Action;
use crate::session::cast::tests::Portal;
use crate::session::{Target, native};

fn sample(session: &mut Session, head: usize, hz: u64) {
    let output = &session.state.head(head).output;
    for n in 0..=2 * hz {
        native::sample_fps(output, Duration::from_nanos(1_000_000_000 * n / hz));
    }
}

// Count bright ink per atlas cell. Both the app tiles and the backing are
// darker, so this distinguishes two or three digits, a space and the suffix.
fn ink(cell: usize, top: usize, bright: impl Fn(usize, usize) -> bool) -> [usize; 7] {
    std::array::from_fn(|i| {
        let left = 9 * cell / 4 + i * cell;
        (top..top + cell * 3)
            .map(|y| (left..left + cell).filter(|&x| bright(x, y)).count())
            .sum()
    })
}

#[test]
fn pixman_rates_are_output_local_idle_and_absent_from_the_stream() {
    let dir = tempfile::tempdir().unwrap();
    let socket = ListeningSocket::bind_absolute(dir.path().join("display")).unwrap();
    let mut session = Session::new(socket, Target::Headless, || {}).unwrap();
    session.state.enable_render_workspaces().unwrap();
    for output in &session.outputs {
        session
            .state
            .connect_workspace(output.id, &output.head, &output.head.name())
            .unwrap();
    }
    session.workspace_time(Duration::ZERO).unwrap();
    unshaded(&mut session);
    session.dispatch().unwrap();
    let read = |s: &Session, id, cell, top| {
        ink(cell, top, |x, y| {
            s.workspace_pixel(id, x, y)
                .unwrap()
                .into_iter()
                .all(|c| c > 180)
        })
    };
    let first = |s: &Session| read(s, 0, 8, 444);
    let second = |s: &Session| read(s, 1, 12, 666);
    assert_eq!(first(&session), [0; 7]);
    assert_eq!(second(&session), [0; 7]);
    sample(&mut session, 0, 120);
    sample(&mut session, 1, 60);
    session.set_show_fps(true);
    session.dispatch().unwrap();
    let lit = |counts: [usize; 7]| counts.map(|n| n > 0);
    assert_eq!(
        lit(first(&session)),
        [true, true, true, false, true, true, true]
    );
    assert_eq!(
        lit(second(&session)),
        [true, true, false, true, true, true, false]
    );
    let frame = session.workspace_frame();
    session.set_show_fps(true);
    session.dispatch().unwrap();
    assert_eq!(session.workspace_frame(), frame);

    let mut portal = Portal::new(&mut session);
    portal.start(&mut session, 0, false);
    portal.capture(&mut session);
    for _ in 0..3 {
        session.dispatch().unwrap();
        if portal.read(&mut session) {
            break;
        }
    }
    assert!(portal.presented().is_some());
    let mut stream = vec![0; 640 * 480 * 4];
    portal.read_pixels(&mut stream);
    assert!(first(&session)[0] > 0);
    assert_eq!(ink(8, 444, |x, y| stream[(y * 640 + x) * 4] > 180), [0; 7]);
    session.set_show_fps(false);
    session.dispatch().unwrap();
    assert_eq!(first(&session), [0; 7]);
    assert_eq!(second(&session), [0; 7]);
}

fn scanout(session: &Session) -> [usize; 7] {
    let (_, image) = session.resolved(0, Kind::Sdr).unwrap();
    ink(8, 444, |x, y| {
        let offset = (y * 640 + x) * 4;
        image[offset..offset + 3].iter().all(|&v| v > 180)
    })
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_profile_reload_cannot_reclassify_an_in_flight_motion_frame() {
    render_desktop(async |session| {
        let _tiles = columns(session).await;
        session
            .set_workspace_scene(SceneProfile {
                timing: Timing::new(0, 200, 200, 0, 0).unwrap(),
                ..Default::default()
            })
            .unwrap();
        settle(session).await;
        session.state.shortcut(Action::MoveColumnLeft, None);
        let frame = wait(session, 0).await;
        assert!(!session.state.shown_motion(0));
        session
            .state
            .install_workspace_scene(None, Default::default());
        assert!(session.flip(frame, session.state.started.elapsed(), frame.frame));
        assert!(session.state.shown_motion(0));
        assert!(!session.state.scene_active(0));
        settle(session).await;
        assert!(!session.state.shown_motion(0));
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn counter_changes_damage_only_scanout_and_restore_the_client_after_disable() {
    render_desktop(async |session| {
        let _tiles = columns(session).await;
        let mut portal = Portal::new(session);
        portal.start(session, 0, true);
        let indicator = wait(session, 0).await;
        let clean = session.resolved(0, Kind::Sdr).unwrap().1.to_vec();
        assert_eq!(scanout(session), [0; 7]);
        assert!(session.flip(indicator, session.state.started.elapsed(), indicator.frame));
        let public = cast::capture(session).await;

        session.set_show_fps(true);
        let opening = wait(session, 0).await;
        let unavailable = scanout(session);
        assert!(unavailable[0] > 0 && unavailable[0] == unavailable[1]);
        assert_eq!(unavailable[2], 0);
        assert!(unavailable[3..6].iter().all(|&n| n > 0));
        assert!(session.flip(opening, session.state.started.elapsed(), opening.frame));
        let [left, top, right, bottom] = session.workspace_gpu_damage(0).unwrap();
        assert!(left <= 12 && top <= 444 && right >= 72 && bottom >= 468);
        assert!(right < 120 && top > 400);

        sample(session, 0, 120);
        session.input(TestInput::Motion(480., 410., 2));
        let measured = wait(session, 0).await;
        let rate = scanout(session);
        assert!(rate[..3].iter().all(|&n| n > 0));
        assert_eq!(rate[3], 0);
        assert_eq!(rate[4..], unavailable[3..6]);
        assert!(session.flip(measured, session.state.started.elapsed(), measured.frame));
        session.input(TestInput::Motion(540., 410., 3));
        let cursor = wait(session, 0).await;
        assert_eq!(scanout(session), rate);
        assert!(session.flip(cursor, session.state.started.elapsed(), cursor.frame));
        assert!(session.workspace_gpu_damage(0).unwrap()[0] > 400);
        portal.capture(session);
        cast::receive(session, &mut portal).await;
        let mut stream = vec![0; public.len()];
        portal.read_pixels(&mut stream);
        assert!(stream == public);
        assert!(cast::capture(session).await == public);

        session.set_show_fps(false);
        let closing = wait(session, 0).await;
        assert!(session.resolved(0, Kind::Sdr).unwrap().1 == clean);
        assert!(session.flip(closing, session.state.started.elapsed(), closing.frame));
        let [left, top, right, bottom] = session.workspace_gpu_damage(0).unwrap();
        assert!(left <= 12 && top <= 444 && right >= 80 && bottom >= 468);
        assert!(right < 120 && top > 400);
    });
}
