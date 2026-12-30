use std::fs::File;

use wayland_client::protocol::wl_subsurface::WlSubsurface;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, EventQueue, Proxy};

use super::{
    Session, TestInput, assert_green, attach, green_window, pixel, ready, sample, wait, workspace,
};
use crate::ExportPermit;
use crate::session::tests::{Client, configure_window, receive};

struct App {
    conn: Connection,
    queue: EventQueue<Client>,
    client: Client,
    black: File,
    green: File,
}

struct Cursor {
    pointer: wayland_client::protocol::wl_pointer::WlPointer,
    root: WlSurface,
    child: WlSurface,
    role: WlSubsurface,
    permit: ExportPermit,
}

impl App {
    fn new(session: &mut Session) -> Self {
        let green = green_window(session);
        let black = tempfile::tempfile().unwrap();
        black.set_len(64 * 64 * 4).unwrap();
        workspace::unshaded(session);
        session.input(TestInput::Motion(540., 410., 1));
        let (conn, queue, client, window) = attach(session, &black);
        client
            .toplevel
            .as_ref()
            .unwrap()
            .set_app_id("Public".into());
        window.commit();
        Self {
            conn,
            queue,
            client,
            black,
            green,
        }
    }

    fn sync(&mut self, session: &mut Session) {
        self.conn.display().sync(&self.queue.handle(), ());
        self.conn.flush().unwrap();
        session.dispatch().unwrap();
        receive(&mut self.queue, &mut self.client);
    }

    async fn capture_cursor(&mut self, session: &mut Session) -> Cursor {
        let qh = self.queue.handle();
        let pointer = self.client.seat.as_ref().unwrap().get_pointer(&qh, ());
        self.conn.flush().unwrap();
        workspace::settle(session).await;
        session.input(TestInput::Motion(160., 240., 2));
        self.sync(session);

        // The 64px black root stays entirely left of the output, even after
        // motion. Only its synchronized green child contributes cursor pixels.
        let compositor = self.client.compositor.as_ref().unwrap();
        let root = compositor.create_surface(&qh, ());
        let child = compositor.create_surface(&qh, ());
        pointer.set_cursor(self.client.pointer_enter.unwrap(), Some(&root), 256, 0);
        let role =
            self.client
                .subcompositor
                .as_ref()
                .unwrap()
                .get_subsurface(&child, &root, &qh, ());
        role.set_position(256, 0);
        self.client.attach_buffer(&qh, &child, &self.green);
        self.client.attach_buffer(&qh, &root, &self.black);
        self.conn.flush().unwrap();
        workspace::settle(session).await;

        let permit = take_cursor(session).await;
        session.input(TestInput::Motion(176., 240., 3));
        let moved = wait(session, 0).await;
        assert_green(pixel(session, 0, 232, 256));
        assert!(session.flip(moved, session.state.started.elapsed(), moved.frame));
        assert!(permit.current(session));
        Cursor {
            pointer,
            root,
            child,
            role,
            permit,
        }
    }
}

async fn take_cursor(session: &mut Session) -> ExportPermit {
    let permit = session.fixture_export(0).unwrap();
    ready(session).await;
    let image = session.take_export().unwrap().unwrap();
    assert_green(sample(&image, 192, 256));
    assert!(permit.current(session));
    permit
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn destroying_a_cursor_subsurface_role_revokes_a_taken_export() {
    workspace::render_desktop(async |session| {
        let mut app = App::new(session);
        let cursor = app.capture_cursor(session).await;
        cursor.role.destroy();
        app.sync(session);
        assert!(cursor.child.is_alive());
        assert!(!cursor.permit.current(session));
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn destroying_a_clipped_cursor_root_revokes_a_taken_export() {
    workspace::render_desktop(async |session| {
        let mut app = App::new(session);
        let cursor = app.capture_cursor(session).await;
        cursor.root.destroy();
        app.sync(session);
        assert!(cursor.child.is_alive());
        assert!(!cursor.permit.current(session));
        masked_cursor(session).await;
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn unmapping_and_reattaching_a_cursor_in_one_turn_cannot_restore_permission() {
    workspace::render_desktop(async |session| {
        let mut app = App::new(session);
        let cursor = app.capture_cursor(session).await;
        cursor.root.attach(None, 0, 0);
        cursor.root.commit();
        app.client
            .attach_buffer(&app.queue.handle(), &cursor.root, &app.black);
        app.sync(session);
        assert!(!cursor.permit.current(session));
        // Do not flip the replacement yet. Even the same tree and storage
        // cannot revive the cursor in the previous display receipt.
        masked_cursor(session).await;
        session.input(TestInput::Motion(168., 240., 4));
        workspace::settle(session).await;
        take_cursor(session).await;
    });
}

async fn masked_cursor(session: &mut Session) {
    let permit = session.fixture_export(0).unwrap();
    ready(session).await;
    let image = session.take_export().unwrap().unwrap();
    assert_eq!(sample(&image, 192, 256), [0, 0, 0, 255]);
    assert!(permit.current(session));
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_solid_cursor_excludes_the_fully_covered_window_from_the_file() {
    use std::io::Write;

    use yambaru_core::geometry::{Point, Rect, Size};

    workspace::render_desktop(async |session| {
        let mut app = App::new(session);
        app.sync(session);
        workspace::settle(session).await;
        let mut white = tempfile::tempfile().unwrap();
        white.write_all(&[255; 16384]).unwrap();
        let (conn, _queue, client, _) = attach(session, &white);
        workspace::settle(session).await;
        let owner = session.state.focused_target().unwrap().placement;
        session
            .workspace_float(
                owner,
                Some(Rect {
                    origin: Point { x: 192, y: 256 },
                    size: Size::new(32, 32).unwrap(),
                }),
            )
            .unwrap();
        workspace::settle(session).await;
        let before = session.fixture_export(0).unwrap();
        ready(session).await;
        let image = session.take_export().unwrap().unwrap();
        assert!(sample(&image, 208, 272)[..3].iter().all(|&c| c > 220));
        assert!(before.current(session));
        let cursor = app.capture_cursor(session).await;
        client.toplevel.unwrap().destroy();
        conn.flush().unwrap();
        session.dispatch().unwrap();
        assert!(cursor.permit.current(session));
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_transient_private_toplevel_revokes_a_same_client_cursor_export() {
    workspace::render_desktop(async |session| {
        let mut app = App::new(session);
        let other = configure_window(session, &app.conn, &mut app.queue, &mut app.client);
        let top = app.client.toplevel.take().unwrap();
        top.set_app_id("Vault".into());
        let qh = app.queue.handle();
        app.client.attach_buffer(&qh, &other, &app.black);
        app.sync(session);
        top.destroy();
        app.sync(session);

        let cursor = app.capture_cursor(session).await;
        // The original wl_surface still carries the protected commit. The
        // role exists only between two requests in the same dispatch.
        let xdg = app.client.xdg.as_ref().unwrap();
        xdg.get_toplevel(&qh, ()).destroy();
        app.sync(session);
        assert!(!cursor.permit.current(session));
        take_cursor(session).await;
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn preview_drops_the_old_cursor_and_exit_restores_the_remapped_tree() {
    workspace::render_desktop(async |session| {
        session.install_keyboard(crate::keyboard::Profile::desktop().prepare().unwrap());
        let mut app = App::new(session);
        let cursor = app.capture_cursor(session).await;
        for (i, code) in [125, 24, 24, 125].into_iter().enumerate() {
            session.input(TestInput::Key(code, i < 2, 10 + i as u32));
        }
        workspace::settle(session).await;
        assert_eq!(
            session.workspace_status(0).unwrap().overview_number,
            Some(1)
        );
        cursor.root.attach(None, 0, 0);
        cursor.root.commit();
        app.client
            .attach_buffer(&app.queue.handle(), &cursor.root, &app.black);
        app.sync(session);
        assert!(!cursor.permit.current(session));
        assert_eq!(app.client.pointer_enter, None);
        session.input(TestInput::Motion(168., 240., 20));
        workspace::settle(session).await;
        let preview = session.fixture_export(0).unwrap();
        ready(session).await;
        let image = session.take_export().unwrap().unwrap();
        // The overview owns input. Export its white crosshair, not the old
        // green client pixels or a black mask from the previous receipt.
        assert!(sample(&image, 168, 240)[..3].iter().all(|&c| c > 220));
        assert!(preview.current(session));
        session.input(TestInput::Key(1, true, 21));
        session.input(TestInput::Key(1, false, 22));
        workspace::settle(session).await;
        app.sync(session);
        let serial = app
            .client
            .pointer_enter
            .expect("pointer re-entered after preview");
        cursor
            .pointer
            .set_cursor(serial, Some(&cursor.root), 256, 0);
        app.sync(session);
        let remapped = wait(session, 0).await;
        assert_green(pixel(session, 0, 192, 256));
        assert!(session.flip(remapped, session.state.started.elapsed(), remapped.frame));
        workspace::settle(session).await;
        assert!(preview.current(session));
        let permit = take_cursor(session).await;
        cursor.role.destroy();
        app.sync(session);
        assert!(!permit.current(session));
    });
}
