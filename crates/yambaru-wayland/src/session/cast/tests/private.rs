use std::io::ErrorKind;
use std::os::unix::fs::FileExt;
use std::os::unix::net::UnixStream;

use wayland_server::ListeningSocket;

use super::{Session, Target, desktop};
use crate::session::cast::Selection;
use crate::session::cast::paint::BACKGROUND;
use crate::{Export, GraphicsConfig, Screenshot, VirtualDisplay};

fn display() -> VirtualDisplay {
    VirtualDisplay::new(128, 96, 59_940).unwrap()
}

fn exercise(display: VirtualDisplay, test: impl FnOnce(&mut Session)) {
    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("private")).unwrap();
    let mut session = Session::new(listener, Target::Private(display), || {}).unwrap();
    test(&mut session);
}

fn render(session: &mut Session) -> (Screenshot, Export) {
    session.dispatch_cast().unwrap();
    assert!(session.take_screenshot().is_none());
    session.present_workspaces().unwrap();
    session.dispatch_cast().unwrap();
    let still = session.take_screenshot().unwrap();
    assert!(session.take_screenshot().is_none());
    assert!(session.take_export().is_none());
    still
}

#[test]
fn neither_policy_admits_a_broker_picker_or_seat_screenshot() {
    for display in [display(), display().allow_capture()] {
        exercise(display, |session| {
            session.dispatch().unwrap();
            // Denial must come from the target, not a missing keyboard.
            session.state.keyboard_active = true;
            assert!(!session.portal_ready());
            let (server, _peer) = UnixStream::pair().unwrap();
            let error = session.admit_portal(server).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::PermissionDenied);
            assert!(!session.portal_attached());
            assert!(!session.begin_color_pick());
            assert!(!session.begin_window_pick());
            let output = session.workspace_output(0).unwrap();
            session.state.start_picker(output);
            assert!(!session.state.picking());
            session.state.screenshot(Selection::Output(output), true);
            if !display.capture_enabled() {
                let error = session.request_virtual_screenshot().unwrap_err();
                assert_eq!(error.kind(), ErrorKind::PermissionDenied);
            }
            session.dispatch_cast().unwrap();
            session.present_workspaces().unwrap();
            session.dispatch_cast().unwrap();
            assert!(session.take_screenshot().is_none());
        });
    }
}

#[test]
fn an_ordinary_desktop_cannot_use_the_operator_route() {
    super::exercise(|session, mut portal| {
        portal.close(session);
        let error = session.request_virtual_screenshot().unwrap_err();
        assert_eq!(error.kind(), ErrorKind::PermissionDenied);
        assert!(session.portal_ready());
    });
}

#[test]
fn one_cursorless_still_without_a_keyboard_masks_protected_shm() {
    exercise(display().allow_capture(), |session| {
        let file = tempfile::tempfile().unwrap();
        file.write_all_at(&[94; 16384], 0).unwrap();
        let (conn, _queue, client, root) = desktop::attach(session, &file);
        let app = client.toplevel.as_ref().unwrap();
        app.set_app_id("Slides".into());
        root.commit();
        conn.flush().unwrap();
        session.server.dispatch(&mut session.state).unwrap();
        session.state.update_workspaces().unwrap();
        session.present_workspaces().unwrap();
        session.state.pointer.set_location((32., 48.).into());
        session.state.keyboard_active = false;

        session.request_virtual_screenshot().unwrap();
        let busy = session.request_virtual_screenshot().unwrap_err();
        assert_eq!(busy.kind(), ErrorKind::WouldBlock);
        let (receipt, image) = render(session);
        assert_eq!((image.width, image.height), (128, 96));
        assert_eq!(image.bgra.len(), 128 * 96 * 4);
        assert_eq!(
            image.bgra.as_chunks::<4>().0[48 * 128 + 32],
            [94, 94, 94, 255]
        );
        let busy = session.request_virtual_screenshot().unwrap_err();
        assert_eq!(busy.kind(), ErrorKind::WouldBlock);
        assert!(session.finish_screenshot(receipt));

        session
            .configure_graphics(GraphicsConfig {
                private_apps: vec!["Slides".into()],
                ..Default::default()
            })
            .unwrap();
        session.present_workspaces().unwrap();
        session.request_virtual_screenshot().unwrap();
        let (receipt, masked) = render(session);
        assert!(
            masked
                .bgra
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| *pixel == BACKGROUND.to_ne_bytes())
        );
        assert!(session.finish_screenshot(receipt));
    });
}

#[test]
fn a_brief_protected_role_revokes_the_encoder_and_lock_retires_a_pending_copy() {
    exercise(display().allow_capture(), |session| {
        session
            .configure_graphics(GraphicsConfig {
                private_apps: vec!["Vault".into()],
                ..Default::default()
            })
            .unwrap();
        let file = tempfile::tempfile().unwrap();
        file.write_all_at(&[72; 16384], 0).unwrap();
        let (conn, _queue, client, _root) = desktop::attach(session, &file);
        session.present_workspaces().unwrap();
        session.request_virtual_screenshot().unwrap();
        let (old, image) = render(session);
        assert_eq!(
            image.bgra.as_chunks::<4>().0[48 * 128 + 32],
            [72, 72, 72, 255]
        );

        let app = client.toplevel.as_ref().unwrap();
        app.set_app_id("Vault".into());
        app.set_app_id("Slides".into());
        conn.flush().unwrap();
        session.server.dispatch(&mut session.state).unwrap();
        session.request_virtual_screenshot().unwrap();
        let (new, replacement) = render(session);
        assert_eq!(image.bgra, replacement.bgra);
        assert!(!session.finish_screenshot(old));
        assert!(session.finish_screenshot(new));

        session.request_virtual_screenshot().unwrap();
        session.dispatch_cast().unwrap();
        session.present_workspaces().unwrap();
        assert!(session.request_lock());
        session.dispatch_cast().unwrap();
        assert!(session.take_screenshot().is_none());
        let error = session.request_virtual_screenshot().unwrap_err();
        assert_eq!(error.kind(), ErrorKind::PermissionDenied);
    });
}

#[test]
fn a_missing_confirmation_or_stale_mode_never_authorizes_a_file() {
    exercise(display().allow_capture(), |session| {
        let error = session.request_virtual_screenshot().unwrap_err();
        assert_eq!(error.kind(), ErrorKind::WouldBlock);
        session.dispatch().unwrap();
        session.request_virtual_screenshot().unwrap();
        let (receipt, _) = render(session);
        let output = &session.outputs[0].head;
        let mut mode = output.current_mode().unwrap();
        mode.refresh = 60_000;
        output.change_current_state(Some(mode), None, None, None);
        assert!(!session.finish_screenshot(receipt));
        assert!(session.request_virtual_screenshot().is_err());
    });
}
