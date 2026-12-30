use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;

use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_data_device, wl_data_device_manager, wl_pointer,
    wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_subcompositor, wl_subsurface, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};
use wayland_server::ListeningSocket;

use crate::session::TestInput::*;
use crate::session::{GrabOwner, Session, Target};

const LEFT: u32 = 0x110;

#[derive(Default)]
struct Events {
    compositor: Option<wl_compositor::WlCompositor>,
    subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    manager: Option<wl_data_device_manager::WlDataDeviceManager>,
    seat: Option<wl_seat::WlSeat>,
    shell: Option<xdg_wm_base::XdgWmBase>,
    shm: Option<wl_shm::WlShm>,
    presses: Vec<u32>,
    releases: usize,
    enters: Vec<(f64, f64)>,
    configured: Option<(i32, i32, bool)>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Events {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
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
                "wl_seat" => {
                    let seat: wl_seat::WlSeat = registry.bind(name, 5, qh, ());
                    seat.get_pointer(qh, ());
                    state.seat = Some(seat);
                }
                "wl_compositor" => state.compositor = Some(registry.bind(name, 1, qh, ())),
                "wl_subcompositor" => state.subcompositor = Some(registry.bind(name, 1, qh, ())),
                "wl_data_device_manager" => state.manager = Some(registry.bind(name, 3, qh, ())),
                "wl_shm" => state.shm = Some(registry.bind(name, 1, qh, ())),
                "xdg_wm_base" => state.shell = Some(registry.bind(name, 1, qh, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for Events {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Button {
                serial,
                state: WEnum::Value(wl_pointer::ButtonState::Pressed),
                ..
            } => state.presses.push(serial),
            wl_pointer::Event::Button { .. } => state.releases += 1,
            wl_pointer::Event::Enter {
                surface_x,
                surface_y,
                ..
            } => state.enters.push((surface_x, surface_y)),
            _ => {}
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for Events {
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

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Events {
    fn event(
        state: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure {
            width,
            height,
            states,
        } = event
        {
            let resizing = states
                .as_chunks::<4>()
                .0
                .contains(&(xdg_toplevel::State::Resizing as u32).to_ne_bytes());
            state.configured = Some((width, height, resizing));
        }
    }
}

delegate_noop!(Events: ignore wl_data_device_manager::WlDataDeviceManager);
delegate_noop!(Events: ignore wl_data_device::WlDataDevice);
delegate_noop!(Events: ignore wl_seat::WlSeat);
delegate_noop!(Events: ignore wl_callback::WlCallback);
delegate_noop!(Events: ignore wl_compositor::WlCompositor);
delegate_noop!(Events: ignore wl_subcompositor::WlSubcompositor);
delegate_noop!(Events: ignore wl_subsurface::WlSubsurface);
delegate_noop!(Events: ignore wl_surface::WlSurface);
delegate_noop!(Events: ignore wl_buffer::WlBuffer);
delegate_noop!(Events: ignore wl_shm::WlShm);
delegate_noop!(Events: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Events: ignore xdg_wm_base::XdgWmBase);

struct Client {
    conn: Connection,
    queue: EventQueue<Events>,
    events: Events,
}

impl Client {
    fn sync(&mut self, session: &mut Session) {
        self.conn.display().sync(&self.queue.handle(), ());
        self.conn.flush().unwrap();
        session.dispatch().unwrap();
        self.queue.prepare_read().unwrap().read().unwrap();
        self.queue.dispatch_pending(&mut self.events).unwrap();
    }

    fn window(
        &mut self,
        session: &mut Session,
    ) -> (wl_surface::WlSurface, xdg_toplevel::XdgToplevel) {
        let qh = self.queue.handle();
        let surface = self
            .events
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&qh, ());
        let xdg = self
            .events
            .shell
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, &qh, ());
        let top = xdg.get_toplevel(&qh, ());
        surface.commit();
        self.sync(session);
        self.attach(session, &surface, 64);
        (surface, top)
    }

    fn attach(&mut self, session: &mut Session, surface: &wl_surface::WlSurface, width: i32) {
        let qh = self.queue.handle();
        let bytes = 64 * width * 4;
        let file = tempfile::tempfile().unwrap();
        file.set_len(bytes as u64).unwrap();
        let pool = self
            .events
            .shm
            .as_ref()
            .unwrap()
            .create_pool(file.as_fd(), bytes, &qh, ());
        let buffer = pool.create_buffer(0, width, 64, width * 4, wl_shm::Format::Xrgb8888, &qh, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        self.sync(session);
    }
}

fn fixture(test: impl FnOnce(&mut Session, &mut Client)) {
    let dir = tempfile::tempdir().unwrap();
    let socket = ListeningSocket::bind_absolute(dir.path().join("transfers")).unwrap();
    let mut session = Session::new(
        socket,
        Target::Virtual {
            width: 800,
            height: 600,
        },
        || {},
    )
    .unwrap();
    session.state.native = true;
    let (server, peer) = UnixStream::pair().unwrap();
    session.connect_test(1, server).unwrap();
    let conn = Connection::from_socket(peer).unwrap();
    let queue = conn.new_event_queue();
    conn.display().get_registry(&queue.handle(), ());
    let mut client = Client {
        conn,
        queue,
        events: Events::default(),
    };
    client.sync(&mut session);
    test(&mut session, &mut client);
}

#[test]
fn same_client_cannot_redirect_or_reuse_a_press_during_a_chord() {
    fixture(|session, client| {
        let (a, top) = client.window(session);
        let (b, _) = client.window(session);
        let seat = client.events.seat.clone().unwrap();
        let device = client.events.manager.as_ref().unwrap().get_data_device(
            &seat,
            &client.queue.handle(),
            (),
        );
        session.input(Motion(10., 12., 1));
        session.input(Button(LEFT, true, 2));
        client.sync(session);
        let press = client.events.presses[0];
        device.start_drag(None, &b, None, press);
        client.sync(session);
        assert!(!session.state.dragging());
        session.input(Button(0x111, true, 3));
        session.input(Button(LEFT, false, 4));
        session.input(Button(LEFT, true, 5));
        device.start_drag(None, &a, None, press);
        top.resize(&seat, press, xdg_toplevel::ResizeEdge::Left);
        client.sync(session);
        assert!(!session.state.transfer_active());
        session.input(Motion(90., 12., 6));
        session.input(CancelButton(LEFT, 7));
        session.input(CancelButton(0x111, 8));
        client.sync(session);
        assert_eq!(client.events.releases, 3);
        assert_eq!(client.events.enters.last(), Some(&(26., 12.)));
        assert!(!session.state.grabbed());
    });
}

#[test]
fn destroying_the_origin_during_a_drag_does_not_release_into_the_destination() {
    fixture(|session, client| {
        let (a, top) = client.window(session);
        let _b = client.window(session);
        let seat = client.events.seat.clone().unwrap();
        let device = client.events.manager.as_ref().unwrap().get_data_device(
            &seat,
            &client.queue.handle(),
            (),
        );
        session.input(Motion(10., 12., 1));
        session.input(Button(LEFT, true, 2));
        client.sync(session);
        assert_eq!(session.state.grab_owner(), Some(GrabOwner::Implicit));
        device.start_drag(None, &a, None, client.events.presses[0]);
        client.sync(session);
        assert!(session.state.dragging());
        assert_eq!(session.state.grab_owner(), Some(GrabOwner::DataDevice));
        session.input(Motion(90., 12., 3));
        top.destroy();
        client.sync(session);
        assert!(!session.state.dragging());
        assert_eq!(session.state.grab_owner(), Some(GrabOwner::Draining));
        session.input(Button(LEFT, false, 4));
        client.sync(session);
        assert_eq!(session.state.grab_owner(), None);
        assert_eq!(client.events.releases, 0);
        assert_eq!(client.events.enters.last(), Some(&(26., 12.)));
        assert!(!session.state.grabbed());
    });
}

#[test]
fn child_drag_ends_when_the_null_buffer_becomes_current() {
    for synchronized in [false, true] {
        fixture(|session, client| {
            let (root, _) = client.window(session);
            let _destination = client.window(session);
            let qh = client.queue.handle();
            let child = client
                .events
                .compositor
                .as_ref()
                .unwrap()
                .create_surface(&qh, ());
            let role = client
                .events
                .subcompositor
                .as_ref()
                .unwrap()
                .get_subsurface(&child, &root, &qh, ());
            if !synchronized {
                role.set_desync();
            }
            client.attach(session, &child, 64);
            root.commit();
            client.sync(session);
            let seat = client.events.seat.as_ref().unwrap();
            let device = client
                .events
                .manager
                .as_ref()
                .unwrap()
                .get_data_device(seat, &qh, ());
            session.input(Motion(10., 12., 1));
            session.input(Button(LEFT, true, 2));
            client.sync(session);
            device.start_drag(None, &child, None, client.events.presses[0]);
            client.sync(session);
            assert!(session.state.dragging());
            session.input(Motion(90., 12., 3));
            child.attach(None, 0, 0);
            child.commit();
            client.sync(session);
            if synchronized {
                assert!(session.state.dragging());
                root.commit();
                client.sync(session);
            }
            assert!(!session.state.dragging());
            session.input(Button(LEFT, false, 4));
            client.sync(session);
            assert_eq!(client.events.releases, 0);
            assert_eq!(client.events.enters.last(), Some(&(26., 12.)));
        });
    }
}

#[test]
fn plain_move_survives_a_peer_failure_but_drains_when_its_origin_is_withdrawn() {
    fixture(|session, client| {
        let _window = client.window(session);
        let right = session.state.virtual_output(1, 800, 1.0, 800, 600).unwrap();
        session.outputs.push(right);
        session.input(Motion(10., 12., 1));
        session.input(Key(125, true, 2));
        session.input(Button(LEFT, true, 3));
        assert_eq!(session.state.grab_owner(), Some(GrabOwner::Window));
        session.state.withdraw_scanout(1);
        assert_eq!(session.state.grab_owner(), Some(GrabOwner::Window));
        session.input(Motion(850., 12., 4));
        let window = session.state.space.elements().next().unwrap().clone();
        let before = session.state.space.element_location(&window).unwrap();
        assert!(before.x >= 800);
        session.state.withdraw_scanout(0);
        assert_eq!(session.state.grab_owner(), Some(GrabOwner::Draining));
        session.input(Motion(900., 12., 5));
        assert_eq!(session.state.space.element_location(&window), Some(before));
        session.input(Button(LEFT, false, 6));
        session.input(Key(125, false, 7));
        client.sync(session);
        assert!(!session.state.grabbed());
        assert!(client.events.presses.is_empty());
        assert_eq!(client.events.releases, 0);
    });
}

#[test]
fn mod_move_ends_on_the_initiating_release_and_drains_the_chord() {
    for release in [Button(LEFT, false, 6), CancelButton(LEFT, 6)] {
        fixture(|session, client| {
            let _window = client.window(session);
            session.input(Motion(10., 12., 1));
            session.input(Key(125, true, 2));
            session.input(Button(LEFT, true, 3));
            session.input(Motion(35., 12., 4));
            session.input(Button(0x111, true, 5));
            client.sync(session);
            assert_eq!(session.state.grab_owner(), Some(GrabOwner::Window));
            session.input(release);
            assert_eq!(session.state.grab_owner(), Some(GrabOwner::Draining));
            session.input(Motion(80., 12., 7));
            client.sync(session);
            assert!(session.state.grabbed());
            session.input(Button(0x111, false, 8));
            session.input(Key(125, false, 9));
            client.sync(session);
            assert_eq!(client.events.enters.last(), Some(&(55., 12.)));
            assert!(client.events.presses.is_empty());
            assert_eq!(client.events.releases, 0);
            assert!(!session.state.grabbed());
            session.input(Button(LEFT, true, 10));
            session.input(Button(LEFT, false, 11));
            client.sync(session);
            assert_eq!(client.events.presses.len(), 1);
            assert_eq!(client.events.releases, 1);
        });
    }
}

#[test]
fn resize_anchors_committed_geometry_and_mod_move_consumes_the_click() {
    fixture(|session, client| {
        let (surface, top) = client.window(session);
        let seat = client.events.seat.clone().unwrap();
        top.set_min_size(32, 32);
        surface.commit();
        session.input(Motion(5., 10., 1));
        session.input(Button(LEFT, true, 2));
        session.input(Motion(55., 10., 3));
        client.sync(session);
        top.resize(
            &seat,
            client.events.presses[0],
            xdg_toplevel::ResizeEdge::Left,
        );
        client.sync(session);
        assert_eq!(client.events.configured, Some((32, 64, true)));
        assert_eq!(session.state.grab_owner(), Some(GrabOwner::Window));
        session.input(Button(LEFT, false, 4));
        assert_eq!(session.state.grab_owner(), None);
        client.sync(session);
        assert_eq!(client.events.configured, Some((32, 64, false)));
        client.attach(session, &surface, 40);
        session.input(Key(125, true, 5));
        session.input(Button(LEFT, true, 6));
        session.input(Motion(255., 110., 7));
        client.sync(session);
        session.input(Button(LEFT, false, 8));
        session.input(Key(125, false, 9));
        client.sync(session);
        assert_eq!(client.events.presses.len(), 1);
        assert_eq!(client.events.releases, 0);
        assert_eq!(client.events.enters.last(), Some(&(31., 10.)));
    });
}
