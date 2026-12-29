use std::io::Write;
use std::task::Poll;

use yambaru_core::control::Target;

use super::{STAMP, Session, TestInput, attach, capture, pixel, position, wait, workspace};
use crate::GraphicsConfig;

const APP: &str = "org.test.Pick";

fn desktop(test: impl AsyncFnOnce(&mut Session, Target)) {
    workspace::render_desktop(async |session| {
        session.install_keyboard(crate::keyboard::Profile::desktop().prepare().unwrap());
        session.input(TestInput::Motion(48., 48., 1));
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&[173; 16384]).unwrap();
        let (conn, _queue, client, surface) = attach(session, &file);
        client.toplevel.as_ref().unwrap().set_app_id(APP.into());
        surface.commit();
        conn.flush().unwrap();
        position(session).await;
        let selected = session.state.focused_target().unwrap();

        // Leave the pointer on the float while a new tile takes the keyboard.
        let _other = attach(session, &file);
        workspace::settle(session).await;
        assert_ne!(session.state.focused_target().unwrap(), selected);
        assert_eq!(
            session.state.workspace_target_at((48., 48.).into()),
            Some(selected)
        );
        test(session, selected).await;
    });
}

fn click(session: &mut Session, time: u32) {
    session.input(TestInput::Button(0x110, true, time));
    session.input(TestInput::Button(0x110, false, time + 1));
}

fn enter(session: &mut Session, time: u32) {
    session.input(TestInput::Key(28, true, time));
    session.input(TestInput::Key(28, false, time + 1));
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn window_pick_requires_both_prompt_flips_and_stays_out_of_exports() {
    desktop(async |session, selected| {
        let focus = session.workspace_keyboard();
        let before = capture(session).await;
        assert!(session.begin_window_pick());
        let rejected = wait(session, 0).await;
        assert!(session.fail(rejected));
        click(session, 2);
        let prompt = wait(session, 0).await;
        assert!(session.flip(prompt, STAMP, prompt.frame));
        enter(session, 4);
        assert_eq!(session.poll_window_pick(), Poll::Pending);

        click(session, 6);
        let consent = wait(session, 0).await;
        assert!(session.fail(consent));
        enter(session, 8);
        assert_eq!(session.poll_window_pick(), Poll::Pending);
        let retry = wait(session, 0).await;
        // The inner white edge must surround the float, not the focused tile.
        assert!(pixel(session, 0, 17, 48)[0] > 230);
        assert!(session.flip(retry, STAMP, retry.frame));
        assert!(capture(session).await == before);
        assert_eq!(session.poll_window_pick(), Poll::Pending);

        enter(session, 10);
        assert_eq!(session.poll_window_pick(), Poll::Ready(Some(selected)));
        assert_eq!(session.poll_window_pick(), Poll::Ready(None));
        workspace::settle(session).await;
        assert_eq!(session.workspace_keyboard(), focus);
        assert!(session.take_screenshot().is_none());
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn privacy_reload_revokes_a_queued_window_confirmation() {
    desktop(async |session, _| {
        assert!(session.begin_window_pick());
        workspace::settle(session).await;
        click(session, 2);
        let stale = wait(session, 0).await;
        assert!(pixel(session, 0, 17, 48)[0] > 230);
        session
            .configure_scene(
                GraphicsConfig {
                    private_apps: vec![APP.into()],
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        // Unlike a portal grant, the indicator is part of an ordinary
        // workspace flip. It can still appear, but has lost its authority.
        assert!(session.flip(stale, STAMP, stale.frame));
        assert_eq!(session.feedback(), crate::Feedback::Pending);
        assert!(!session.begin_window_pick());
        enter(session, 4);
        assert_eq!(session.poll_window_pick(), Poll::Ready(None));
        workspace::settle(session).await;
        assert!(session.begin_window_pick());
        workspace::settle(session).await;
        click(session, 6);
        workspace::settle(session).await;
        enter(session, 8);
        assert_eq!(session.poll_window_pick(), Poll::Pending);
        session.cancel_window_pick();
        assert!(session.take_screenshot().is_none());
    });
}
