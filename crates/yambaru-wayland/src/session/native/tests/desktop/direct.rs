use std::os::unix::net::UnixStream;

use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, EventQueue};

use super::Session;
use crate::session::tests::{Client, configure_window, receive};

pub(super) struct Direct {
    pub(super) conn: Connection,
    pub(super) queue: EventQueue<Client>,
    pub(super) client: Client,
    pub(super) root: WlSurface,
    pub(super) program: Option<Box<dyn Send>>,
}

impl Direct {
    pub(super) fn configure(s: &mut Session, socket: UnixStream, app_id: &str) -> Self {
        let conn = Connection::from_socket(socket).unwrap();
        let mut queue = conn.new_event_queue();
        let mut client = Client::default();
        conn.display().get_registry(&queue.handle(), ());
        conn.flush().unwrap();
        s.dispatch().unwrap();
        receive(&mut queue, &mut client);
        let root = configure_window(s, &conn, &mut queue, &mut client);
        let seat = client.seat.as_ref().unwrap();
        seat.get_keyboard(&queue.handle(), ());
        seat.get_pointer(&queue.handle(), ());
        client.toplevel.as_ref().unwrap().set_app_id(app_id.into());
        Self {
            conn,
            queue,
            client,
            root,
            program: None,
        }
    }

    // Map and disconnect without dispatching a due virtual frame. The test
    // controls when a submitted image can change keyboard ownership.
    pub(super) fn map(&self, s: &mut Session) {
        let file = tempfile::tempfile().unwrap();
        file.set_len(16384).unwrap();
        self.client
            .attach_buffer(&self.queue.handle(), &self.root, &file);
        self.conn.flush().unwrap();
        s.server.dispatch(&mut s.state).unwrap();
        s.state.prepare_workspaces().unwrap();
    }

    pub(super) fn map_pair(&mut self, s: &mut Session, reverse: bool, retire: bool) -> WlSurface {
        let second = configure_window(s, &self.conn, &mut self.queue, &mut self.client);
        self.client
            .toplevel
            .as_ref()
            .unwrap()
            .set_app_id("sibling".into());
        let mut roots = [self.root.clone(), second];
        if reverse {
            roots.reverse();
        }
        let file = tempfile::tempfile().unwrap();
        file.set_len(16384).unwrap();
        for root in &roots {
            self.client.attach_buffer(&self.queue.handle(), root, &file);
        }
        if retire {
            roots[0].attach(None, 0, 0);
            roots[0].commit();
        }
        self.conn.flush().unwrap();
        s.server.dispatch(&mut s.state).unwrap();
        present(s);
        let [first, _] = roots;
        first
    }

    pub(super) fn close(self, s: &mut Session) {
        drop(self);
        s.server.dispatch(&mut s.state).unwrap();
        s.state.prepare_workspaces().unwrap();
    }

    pub(super) fn focused(&mut self, s: &mut Session) -> bool {
        self.conn.display().sync(&self.queue.handle(), ());
        self.conn.flush().unwrap();
        s.server.dispatch(&mut s.state).unwrap();
        s.server.display.flush_clients().unwrap();
        receive(&mut self.queue, &mut self.client);
        self.client.focused.as_ref() == Some(&self.root)
    }
}

pub(super) fn present(s: &mut Session) {
    s.state.update_workspaces().unwrap();
    s.present_workspaces().unwrap();
}
