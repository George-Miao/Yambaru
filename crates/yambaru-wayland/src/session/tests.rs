use std::cell::Cell;
use std::fs::File;
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::rc::Rc;
use std::time::{Duration, Instant};

use compio::runtime::Runtime;
use compio::time::timeout;
use smithay::reexports::wayland_server::ListeningSocket;
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

use super::{Session, Target, TestInput};

#[test]
fn quiet_readiness_is_cancellable_and_the_socket_can_be_rebound() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("yambaru");
    Runtime::new().unwrap().block_on(async {
        let listener = ListeningSocket::bind_absolute(path.clone()).unwrap();
        let mut session = Session::new(listener, Target::Headless, || {}).unwrap();
        session.dispatch().unwrap();
        assert_eq!(session.deadline(), None);
        assert!(
            timeout(Duration::from_millis(2), session.ready())
                .await
                .is_err()
        );
        let connection = Connection::from_socket(UnixStream::connect(&path).unwrap()).unwrap();
        timeout(Duration::from_secs(1), session.ready())
            .await
            .unwrap()
            .unwrap();
        session.dispatch().unwrap();
        let mut queue = connection.new_event_queue();
        connection.display().get_registry(&queue.handle(), ());
        connection.flush().unwrap();
        timeout(Duration::from_secs(1), session.ready())
            .await
            .unwrap()
            .unwrap();
        session.dispatch().unwrap();
        let mut client = Client::default();
        receive(&mut queue, &mut client);
        assert!(client.shell.is_some());
        drop(session);
        assert!(!path.exists());
        ListeningSocket::bind_absolute(path).unwrap();
    });
}

#[test]
fn binding_consumes_repeat_and_removal_cancels_deadlines() {
    let calls = Rc::new(Cell::new(0));
    let counter = calls.clone();
    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("yambaru")).unwrap();
    let mut session = Session::new(listener, Target::Headless, move || {
        counter.set(counter.get() + 1)
    })
    .unwrap();
    for pressed in [true, true, false, true, false] {
        session.input(TestInput::Key(88, pressed, 1));
    }
    assert_eq!(calls.get(), 2);
    session.input(TestInput::Motion(960.0, 100.0, 2));
    session.input(TestInput::RemoveOutput(1));
    assert!(session.state.pointer.current_location().x < 640.0);
    session.input(TestInput::RemoveOutput(0));
    session.dispatch().unwrap();
    assert_eq!(session.deadline(), None);
}

#[derive(Default)]
pub(super) struct Client {
    compositor: Option<wl_compositor::WlCompositor>,
    shell: Option<xdg_wm_base::XdgWmBase>,
    shm: Option<wl_shm::WlShm>,
    releases: usize,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Client {
    fn event(
        state: &mut Self,
        reg: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => state.compositor = Some(reg.bind(name, 1, qh, ())),
                "xdg_wm_base" => state.shell = Some(reg.bind(name, 1, qh, ())),
                "wl_shm" => state.shm = Some(reg.bind(name, 1, qh, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for Client {
    fn event(
        _: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for Client {
    fn event(
        state: &mut Self,
        _: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            state.releases += 1;
        }
    }
}

delegate_noop!(Client: ignore wayland_client::protocol::wl_callback::WlCallback);
delegate_noop!(Client: ignore wl_compositor::WlCompositor);
delegate_noop!(Client: ignore wl_surface::WlSurface);
delegate_noop!(Client: ignore wl_shm::WlShm);
delegate_noop!(Client: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Client: ignore xdg_wm_base::XdgWmBase);
delegate_noop!(Client: ignore xdg_toplevel::XdgToplevel);

fn receive(queue: &mut EventQueue<Client>, client: &mut Client) {
    queue.prepare_read().unwrap().read().unwrap();
    queue.dispatch_pending(client).unwrap();
}

pub(super) fn attach(
    session: &mut Session,
    file: &File,
) -> (
    Connection,
    EventQueue<Client>,
    Client,
    wl_surface::WlSurface,
) {
    let (server, peer) = UnixStream::pair().unwrap();
    session.connect_test(1, server).unwrap();
    let conn = Connection::from_socket(peer).unwrap();
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    let mut client = Client::default();
    conn.display().get_registry(&qh, ());
    conn.flush().unwrap();
    session.dispatch().unwrap();
    receive(&mut queue, &mut client);
    let surface = client.compositor.as_ref().unwrap().create_surface(&qh, ());
    let xdg = client
        .shell
        .as_ref()
        .unwrap()
        .get_xdg_surface(&surface, &qh, ());
    xdg.get_toplevel(&qh, ());
    surface.commit();
    conn.flush().unwrap();
    session.dispatch().unwrap();
    receive(&mut queue, &mut client);
    let pool = client
        .shm
        .as_ref()
        .unwrap()
        .create_pool(file.as_fd(), 16384, &qh, ());
    let buffer = pool.create_buffer(0, 64, 64, 256, wl_shm::Format::Xrgb8888, &qh, ());
    surface.attach(Some(&buffer), 0, 0);
    surface.damage(0, 0, 64, 64);
    surface.commit();
    conn.flush().unwrap();
    session.next_frame = Instant::now();
    session.dispatch().unwrap();
    (conn, queue, client, surface)
}

#[test]
fn committed_pixels_survive_until_detach_and_release_once() {
    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("yambaru")).unwrap();
    let mut session = Session::new(listener, Target::Headless, || {}).unwrap();
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&[0x5a; 16384]).unwrap();
    let (conn, mut queue, mut client, surface) = attach(&mut session, &file);
    receive(&mut queue, &mut client);
    let image = &session.outputs[0].image;
    // SAFETY: This is the first pixel of the live, finished XRGB8888 image.
    let pixel = unsafe { *image.data() };
    assert_eq!(pixel & 0xffffff, 0x5a5a5a);
    assert_eq!(client.releases, 0);
    surface.attach(None, 0, 0);
    surface.commit();
    conn.flush().unwrap();
    session.dispatch().unwrap();
    receive(&mut queue, &mut client);
    assert_eq!(client.releases, 1);
    assert!(session.state.keyboard.current_focus().is_none());
}

#[test]
fn pointer_tracks_presented_bounds_not_a_queued_shrink() {
    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("yambaru")).unwrap();
    let mut session = Session::new(listener, Target::Headless, || {}).unwrap();
    let file = tempfile::tempfile().unwrap();
    file.set_len(16384).unwrap();
    let (conn, queue, client, surface) = attach(&mut session, &file);
    session.input(TestInput::Motion(40.0, 4.0, 1));
    let qh = queue.handle();
    let smaller = tempfile::tempfile().unwrap();
    smaller.set_len(4096).unwrap();
    let pool = client
        .shm
        .as_ref()
        .unwrap()
        .create_pool(smaller.as_fd(), 4096, &qh, ());
    let buffer = pool.create_buffer(0, 16, 64, 64, wl_shm::Format::Xrgb8888, &qh, ());
    surface.attach(Some(&buffer), 0, 0);
    surface.commit();
    conn.flush().unwrap();
    session.next_frame = Instant::now() + Duration::from_secs(1);
    session.dispatch().unwrap();
    session.input(TestInput::Motion(41.0, 4.0, 2));
    assert!(session.state.pointer.current_focus().is_some());
    session.next_frame = Instant::now();
    session.dispatch().unwrap();
    assert!(session.state.pointer.current_focus().is_none());
}

#[test]
fn early_attach_targets_the_recreated_xdg_object_not_an_unassigned_sibling() {
    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("yambaru")).unwrap();
    let mut session = Session::new(listener, Target::Headless, || {}).unwrap();
    let file = tempfile::tempfile().unwrap();
    file.set_len(16384).unwrap();
    let (conn, mut queue, mut client, _) = attach(&mut session, &file);
    receive(&mut queue, &mut client);
    let qh = queue.handle();
    let compositor = client.compositor.as_ref().unwrap();
    let shell = client.shell.as_ref().unwrap();
    let a = compositor.create_surface(&qh, ());
    let b = compositor.create_surface(&qh, ());
    let old = shell.get_xdg_surface(&a, &qh, ());
    let _other = shell.get_xdg_surface(&b, &qh, ());
    old.destroy();
    conn.display().sync(&qh, ());
    conn.flush().unwrap();
    session.dispatch().unwrap();
    receive(&mut queue, &mut client);
    let replacement = client.shell.as_ref().unwrap().get_xdg_surface(&a, &qh, ());
    assert_eq!(replacement.id().protocol_id(), old.id().protocol_id());
    let pool = client
        .shm
        .as_ref()
        .unwrap()
        .create_pool(file.as_fd(), 16384, &qh, ());
    let buffer = pool.create_buffer(0, 64, 64, 256, wl_shm::Format::Xrgb8888, &qh, ());
    a.attach(Some(&buffer), 0, 0);
    conn.flush().unwrap();
    session.dispatch().unwrap();
    let _ = queue.prepare_read().unwrap().read();
    let error = conn.protocol_error().unwrap();
    assert_eq!(error.object_id, replacement.id().protocol_id());
    assert_eq!(error.code, xdg_surface::Error::UnconfiguredBuffer as u32);
}

#[test]
fn truncated_shm_disconnects_only_the_offending_client() {
    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("yambaru")).unwrap();
    let mut session = Session::new(listener, Target::Headless, || {}).unwrap();
    let file = tempfile::tempfile().unwrap();
    file.set_len(12).unwrap();
    let (conn, queue, _, _) = attach(&mut session, &file);
    let _ = queue.prepare_read().unwrap().read();
    assert_eq!(
        conn.protocol_error().unwrap().code,
        wl_shm::Error::InvalidFd as u32
    );
    file.set_len(16384).unwrap();
    let (_, mut queue, mut client, _) = attach(&mut session, &file);
    receive(&mut queue, &mut client);
    assert!(session.state.keyboard.current_focus().is_some());
}
