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
    wl_buffer, wl_compositor, wl_keyboard, wl_pointer, wl_registry, wl_seat, wl_shm, wl_shm_pool,
    wl_subcompositor, wl_subsurface, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_locked_pointer_v1::{
    self as locked, ZwpLockedPointerV1,
};
use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_pointer_constraints_v1::{
    Lifetime, ZwpPointerConstraintsV1,
};
use wayland_protocols::xdg::dialog::v1::client::{xdg_dialog_v1, xdg_wm_dialog_v1};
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
    let earliest = Instant::now() + Duration::from_secs(5);
    session.input(TestInput::RemoveOutput(1));
    let first = Instant::now() + Duration::from_secs(5);
    assert!(session.state.pointer.current_location().x < 640.0);
    session.input(TestInput::RemoveOutput(0));
    let last = Instant::now() + Duration::from_secs(5);
    session.dispatch().unwrap();
    // No repeat or repaint wakes a headless seat. The two registry names
    // remain bindable until their individual withdrawal deadlines.
    assert!((earliest..=first).contains(&session.deadline().unwrap()));
    session.state.retired.expire(&session.state.display, last);
    assert_eq!(session.deadline(), None);
}

#[derive(Default)]
pub(super) struct Client {
    pub(super) compositor: Option<wl_compositor::WlCompositor>,
    shell: Option<xdg_wm_base::XdgWmBase>,
    pub(super) toplevel: Option<xdg_toplevel::XdgToplevel>,
    dialogs: Option<xdg_wm_dialog_v1::XdgWmDialogV1>,
    pub(super) seat: Option<wl_seat::WlSeat>,
    pub(super) pointer_enter: Option<u32>,
    pub(super) focused: Option<wl_surface::WlSurface>,
    pub(super) focus_edges: usize,
    pub(super) fullscreen: Option<bool>,
    proposed_fullscreen: Option<bool>,
    pub(super) xdg: Option<xdg_surface::XdgSurface>,
    pub(super) subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    pub(super) keys: Vec<(u32, wl_keyboard::KeyState)>,
    constraints: Option<ZwpPointerConstraintsV1>,
    locks: Vec<bool>,
    buttons: Vec<(u32, wl_pointer::ButtonState)>,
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
                "wl_compositor" => state.compositor = Some(reg.bind(name, 4, qh, ())),
                "wl_subcompositor" => state.subcompositor = Some(reg.bind(name, 1, qh, ())),
                "wl_seat" => state.seat = Some(reg.bind(name, 1, qh, ())),
                "zwp_pointer_constraints_v1" => state.constraints = Some(reg.bind(name, 1, qh, ())),
                "xdg_wm_base" => state.shell = Some(reg.bind(name, 1, qh, ())),
                "xdg_wm_dialog_v1" => state.dialogs = Some(reg.bind(name, 1, qh, ())),
                "wl_shm" => state.shm = Some(reg.bind(name, 1, qh, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Client {
    fn event(
        state: &mut Self,
        top: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.toplevel.as_ref() == Some(top)
            && let xdg_toplevel::Event::Configure { states, .. } = event
        {
            let (states, trailing) = states.as_chunks::<4>();
            assert!(trailing.is_empty(), "malformed xdg_toplevel state array");
            let fullscreen = (xdg_toplevel::State::Fullscreen as u32).to_ne_bytes();
            state.proposed_fullscreen = Some(states.contains(&fullscreen));
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for Client {
    fn event(
        state: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            if state.xdg.as_ref() == Some(surface) {
                state.fullscreen = state.proposed_fullscreen;
            }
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
delegate_noop!(Client: ignore wl_subcompositor::WlSubcompositor);
delegate_noop!(Client: ignore wl_subsurface::WlSubsurface);
delegate_noop!(Client: ignore xdg_wm_dialog_v1::XdgWmDialogV1);
delegate_noop!(Client: ignore xdg_dialog_v1::XdgDialogV1);
delegate_noop!(Client: ignore wl_seat::WlSeat);

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Client {
    fn event(
        client: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Enter { surface, .. } => {
                client.focus_edges += 1;
                client.focused = Some(surface);
            }
            wl_keyboard::Event::Leave { .. } => {
                client.focus_edges += 1;
                client.focused = None;
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(state),
                ..
            } => {
                client.keys.push((key, state));
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for Client {
    fn event(
        client: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter { serial, .. } => client.pointer_enter = Some(serial),
            wl_pointer::Event::Leave { .. } => client.pointer_enter = None,
            wl_pointer::Event::Button {
                button,
                state: WEnum::Value(state),
                ..
            } => client.buttons.push((button, state)),
            _ => {}
        }
    }
}

impl Client {
    pub(super) fn dialog(
        &self,
        qh: &QueueHandle<Self>,
    ) -> (wl_surface::WlSurface, xdg_dialog_v1::XdgDialogV1) {
        let surface = self.compositor.as_ref().unwrap().create_surface(qh, ());
        let xdg = self
            .shell
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, qh, ());
        let child = xdg.get_toplevel(qh, ());
        child.set_parent(Some(self.toplevel.as_ref().unwrap()));
        let hint = self
            .dialogs
            .as_ref()
            .unwrap()
            .get_xdg_dialog(&child, qh, ());
        surface.commit();
        (surface, hint)
    }

    // The synchronized child is 192px to the right. A 64px geometry can
    // expose it alone or just the empty gap between the two buffers.
    #[cfg(feature = "test-input")]
    pub(super) fn crop_tree(
        &self,
        qh: &QueueHandle<Self>,
        root: &wl_surface::WlSurface,
        file: &File,
        x: i32,
    ) {
        let child = self.compositor.as_ref().unwrap().create_surface(qh, ());
        let sub = self
            .subcompositor
            .as_ref()
            .unwrap()
            .get_subsurface(&child, root, qh, ());
        sub.set_position(192, 0);
        self.attach_buffer(qh, &child, file);
        self.xdg.as_ref().unwrap().set_window_geometry(x, 0, 64, 64);
        root.commit();
    }

    pub(super) fn buffer(&self, qh: &QueueHandle<Self>, file: &File) -> wl_buffer::WlBuffer {
        let pool = self
            .shm
            .as_ref()
            .unwrap()
            .create_pool(file.as_fd(), 16384, qh, ());
        pool.create_buffer(0, 64, 64, 256, wl_shm::Format::Xrgb8888, qh, ())
    }

    pub(super) fn attach_buffer(
        &self,
        qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        file: &File,
    ) {
        surface.attach(Some(&self.buffer(qh, file)), 0, 0);
        surface.damage(0, 0, 64, 64);
        surface.commit();
    }
}

pub(super) fn receive(queue: &mut EventQueue<Client>, client: &mut Client) {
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
    attach_peer(session, file, peer)
}

pub(super) fn attach_peer(
    session: &mut Session,
    file: &File,
    peer: UnixStream,
) -> (
    Connection,
    EventQueue<Client>,
    Client,
    wl_surface::WlSurface,
) {
    let conn = Connection::from_socket(peer).unwrap();
    let mut queue = conn.new_event_queue();
    let qh = queue.handle();
    let mut client = Client::default();
    conn.display().get_registry(&qh, ());
    conn.flush().unwrap();
    session.dispatch().unwrap();
    receive(&mut queue, &mut client);
    let surface = attach_window(session, file, &conn, &mut queue, &mut client);
    (conn, queue, client, surface)
}

pub(super) fn configure_window(
    session: &mut Session,
    conn: &Connection,
    queue: &mut EventQueue<Client>,
    client: &mut Client,
) -> wl_surface::WlSurface {
    let qh = queue.handle();
    let surface = client.compositor.as_ref().unwrap().create_surface(&qh, ());
    let xdg = client
        .shell
        .as_ref()
        .unwrap()
        .get_xdg_surface(&surface, &qh, ());
    client.toplevel = Some(xdg.get_toplevel(&qh, ()));
    client.xdg = Some(xdg);
    surface.commit();
    conn.flush().unwrap();
    session.dispatch().unwrap();
    receive(queue, client);
    surface
}

pub(super) fn attach_window(
    session: &mut Session,
    file: &File,
    conn: &Connection,
    queue: &mut EventQueue<Client>,
    client: &mut Client,
) -> wl_surface::WlSurface {
    let surface = configure_window(session, conn, queue, client);
    client.attach_buffer(&queue.handle(), &surface, file);
    conn.flush().unwrap();
    session.next_frame = Instant::now();
    session.dispatch().unwrap();
    surface
}

#[test]
fn abrupt_disconnect_restores_the_ordinary_seat_after_teardown() {
    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("ordinary")).unwrap();
    let mut session = Session::new(
        listener,
        Target::Virtual {
            width: 96,
            height: 64,
        },
        || {},
    )
    .unwrap();
    let file = tempfile::tempfile().unwrap();
    file.set_len(16384).unwrap();
    let (conn, mut queue, mut client, _) = attach(&mut session, &file);
    let survivor = session.state.focus_id().unwrap();
    let seat = client.seat.as_ref().unwrap();
    seat.get_keyboard(&queue.handle(), ());
    seat.get_pointer(&queue.handle(), ());
    conn.flush().unwrap();
    session.dispatch().unwrap();
    let departing = attach(&mut session, &file);
    let qh = departing.1.handle();
    let seat = departing.2.seat.as_ref().unwrap();
    seat.get_keyboard(&qh, ());
    seat.get_pointer(&qh, ());
    departing.0.flush().unwrap();
    session.dispatch().unwrap();
    assert_ne!(session.state.focus_id().unwrap(), survivor);
    drop(qh);
    drop(departing);
    session.dispatch().unwrap();
    assert_eq!(session.state.focus_id(), Some(survivor));
    for down in [true, false] {
        session.input(TestInput::Key(30, down, 1));
    }
    for down in [true, false] {
        session.input(TestInput::Button(0x110, down, 2));
    }
    conn.display().sync(&queue.handle(), ());
    conn.flush().unwrap();
    session.dispatch().unwrap();
    receive(&mut queue, &mut client);
    assert_eq!(
        client.keys,
        [
            (30, wl_keyboard::KeyState::Pressed),
            (30, wl_keyboard::KeyState::Released)
        ]
    );
    assert_eq!(
        client.buttons,
        [
            (0x110, wl_pointer::ButtonState::Pressed),
            (0x110, wl_pointer::ButtonState::Released)
        ]
    );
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
    let (conn, queue, ..) = attach(&mut session, &file);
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

impl Dispatch<ZwpLockedPointerV1, ()> for Client {
    fn event(
        client: &mut Self,
        _: &ZwpLockedPointerV1,
        event: locked::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            locked::Event::Locked => client.locks.push(true),
            locked::Event::Unlocked => client.locks.push(false),
            _ => {}
        }
    }
}

delegate_noop!(Client: ZwpPointerConstraintsV1);

#[test]
fn nested_escape_respects_host_masks_and_balances_the_consumed_key() {
    use smithay::input::keyboard::SerializedMods;
    use wl_keyboard::KeyState::{Pressed, Released};

    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("host")).unwrap();
    let mut session = Session::new(
        listener,
        Target::Virtual {
            width: 64,
            height: 64,
        },
        || {},
    )
    .unwrap();
    let file = tempfile::tempfile().unwrap();
    file.set_len(16384).unwrap();
    let (conn, mut queue, mut client, surface) = attach(&mut session, &file);
    let qh = queue.handle();
    let seat = client.seat.as_ref().unwrap();
    seat.get_keyboard(&qh, ());
    let pointer = seat.get_pointer(&qh, ());
    let _lock = client.constraints.as_ref().unwrap().lock_pointer(
        &surface,
        &pointer,
        None,
        Lifetime::Persistent,
        &qh,
        (),
    );
    conn.flush().unwrap();
    session.dispatch().unwrap();
    receive(&mut queue, &mut client);
    assert_eq!(client.locks, [true]);
    let state = &mut session.state;
    // Obtain the host keymap's mask instead of assuming a modifier index.
    state.key(125, true, 1);
    let logo = state.keyboard.modifier_state().serialized;
    state.key(42, true, 2);
    let both = state.keyboard.modifier_state().serialized;
    state.key(42, false, 3);
    state.key(125, false, 4);
    // The host, not the nested physical key set, has a latched modifier.
    state.host_modifiers = Some(both);
    state.key(1, true, 5);
    state.key(1, false, 6);
    session.dispatch().unwrap();
    receive(&mut queue, &mut client);
    assert_eq!(client.locks, [true]);
    assert_eq!(client.keys.last(), Some(&(1, Released)));
    let state = &mut session.state;
    state.host_modifiers = Some(SerializedMods {
        latched: logo.depressed,
        ..Default::default()
    });
    state.key(1, true, 7);
    state.host_modifiers = Some(SerializedMods::default());
    state.key(1, true, 8);
    state.key(1, false, 9);
    state.key(1, true, 10);
    state.key(1, false, 11);
    session.dispatch().unwrap();
    receive(&mut queue, &mut client);
    assert_eq!(client.locks, [true, false]);
    assert_eq!(
        client.keys,
        [
            (125, Pressed),
            (42, Pressed),
            (42, Released),
            (125, Released),
            (1, Pressed),
            (1, Released),
            (1, Pressed),
            (1, Released)
        ]
    );
}
