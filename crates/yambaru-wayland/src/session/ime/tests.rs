use std::io::ErrorKind;
use std::os::unix::net::{UnixListener, UnixStream};

use wayland_client::protocol::wl_registry::{Event, WlRegistry};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_server::ListeningSocket;

use crate::session::Session;

#[derive(Default)]
struct Registry {
    editor: bool,
    method: bool,
}

impl Dispatch<WlRegistry, ()> for Registry {
    fn event(
        globals: &mut Self,
        _: &WlRegistry,
        event: Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Event::Global { interface, .. } = event {
            globals.editor |= interface == "zwp_text_input_manager_v3";
            globals.method |= interface == "zwp_input_method_manager_v2";
        }
    }
}

fn registry(session: &mut Session, stream: UnixStream) -> Registry {
    let conn = Connection::from_socket(stream).unwrap();
    let mut queue = conn.new_event_queue();
    conn.display().get_registry(&queue.handle(), ());
    conn.flush().unwrap();
    session.dispatch().unwrap();
    queue.prepare_read().unwrap().read().unwrap();
    let mut globals = Registry::default();
    queue.dispatch_pending(&mut globals).unwrap();
    globals
}

#[test]
fn admission_rejects_an_ordinary_listener_without_spending_the_private_grant() {
    let dir = tempfile::tempdir().unwrap();
    let display = dir.path().join("display");
    let listener = ListeningSocket::bind_absolute(display.clone()).unwrap();
    let mut session = Session::create(listener, "seat0", || {}).unwrap();
    let (socket, _peer) = UnixStream::pair().unwrap();
    assert_eq!(
        session.admit_input_method(socket).unwrap_err().kind(),
        ErrorKind::Unsupported
    );
    session.state.enable_workspaces().unwrap();

    let named = dir.path().join("named");
    let listener = UnixListener::bind(&named).unwrap();
    let client = UnixStream::connect(named).unwrap();
    let (server, _) = listener.accept().unwrap();
    for socket in [server, client] {
        assert_eq!(
            session.admit_input_method(socket).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
    }

    let (server, peer) = UnixStream::pair().unwrap();
    session.admit_input_method(server).unwrap();
    let ordinary = registry(&mut session, UnixStream::connect(display).unwrap());
    assert!(ordinary.editor && !ordinary.method);
    assert!(registry(&mut session, peer).method);
}
