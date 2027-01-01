//! Guest only. Keep the lessee's file and framebuffer alive independently of
//! every Wayland object, including the connection that received the file.

use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Instant;

use drm::buffer::DrmFourcc;
use drm::control::dumbbuffer::DumbBuffer;
use drm::control::{self, Device as _, PlaneType, connector, crtc};
use drm::{ClientCapability, Device as _};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{fstat, major, minor};
use wayland_client::backend::WaylandError;
use wayland_client::protocol::{wl_callback, wl_registry};
use wayland_client::{
    Connection, Dispatch, DispatchError, EventQueue, Proxy, QueueHandle, delegate_noop,
    event_created_child,
};
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1 as LockManager;
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::{
    self as lock, ExtSessionLockV1 as Lock,
};
use wayland_protocols::wp::drm_lease::v1::client::wp_drm_lease_connector_v1::{
    self as offer, WpDrmLeaseConnectorV1 as Connector,
};
use wayland_protocols::wp::drm_lease::v1::client::wp_drm_lease_device_v1::{
    self as device, WpDrmLeaseDeviceV1 as Device,
};
use wayland_protocols::wp::drm_lease::v1::client::wp_drm_lease_request_v1::{
    Error, WpDrmLeaseRequestV1 as Request,
};
use wayland_protocols::wp::drm_lease::v1::client::wp_drm_lease_v1::{
    self as lease, WpDrmLeaseV1 as Lease,
};
use yambaru_wayland::SignalPolicy;

use super::client::TIMEOUT;
use super::host::display_config;
use super::{
    BLUE, Event, GREEN, Host, Output, View, Window, YELLOW, checkpoint, lease_desktop, outputs,
};

pub(super) fn exercise(socket: &Path, host: &Host) {
    let [desktop] = outputs(host);
    let config = display_config(false).unwrap();
    let (name, _) = config
        .outputs
        .iter()
        .find(|(_, out)| out.mode == SignalPolicy::Hdr)
        .unwrap();
    assert_ne!(&desktop.connector, name);
    assert_eq!(desktop.policy, SignalPolicy::Auto);
    let mut client = Client::open(socket);
    let id = client.offered(name, &desktop);
    malformed(socket, Error::EmptyLease);
    malformed(socket, Error::DuplicateConnector);
    malformed(socket, Error::WrongDevice);

    // Submit and cancel in the same client batch. Other clients must not
    // lose their offer or receive a replacement for a cancelled lease.
    let saved = client.connector().clone();
    let mut cancelled = Client::open(socket);
    cancelled.submit(cancelled.request(cancelled.connector()));
    cancelled.destroy();
    cancelled.sync().unwrap();
    client.sync().unwrap();
    assert_eq!(client.connector(), &saved);
    drop(cancelled);

    // A request and its connector outlive release. Once added to a request,
    // the connector itself need not survive until submit.
    let mut owner = Client::open(socket);
    assert_eq!(owner.offered(name, &desktop), id);
    client
        .card()
        .set_client_capability(ClientCapability::UniversalPlanes, true)
        .unwrap();
    owner
        .card()
        .set_client_capability(ClientCapability::UniversalPlanes, false)
        .unwrap();
    assert_eq!(client.card().plane_handles().unwrap().len(), 2);
    assert!(
        owner.card().plane_handles().unwrap().is_empty(),
        "shared discovery file"
    );
    let request = owner.create();
    let connector = owner.connector().clone();
    owner.release();
    request.request_connector(&connector);
    connector.destroy();
    let first = Scanout::start(owner.grant(request), client.card(), id);
    let stale = client.connector().clone();
    client.withdrawn();
    assert!(
        Client::open(socket).events.offer.is_none(),
        "busy offer on a new bind"
    );
    client.reject(client.request(&stale));
    owner.destroy();
    owner.sync().unwrap();
    assert_eq!(client.offered(name, &desktop), id);
    first.revoked(client.card());
    assert_ne!(client.connector(), &stale);
    client.reject(client.request(&stale));
    stale.destroy();
    drop(first);
    drop(owner);

    // Releasing the device and destroying a withdrawn connector must not
    // revoke a grant. Disconnect without sending lease.destroy instead.
    let mut owner = Client::open(socket);
    assert_eq!(owner.offered(name, &desktop), id);
    let file = owner.acquire();
    client.withdrawn();
    owner.release();
    let abandoned = Scanout::start(file, client.card(), id);
    drop(owner);
    assert_eq!(client.offered(name, &desktop), id);
    abandoned.revoked(client.card());
    drop(abandoned);

    // Keep the Wayland lease, connection and device alive. Now only the
    // kernel LEASE notification can tell the desktop to retire the grant.
    let closed = Scanout::start(client.acquire(), client.card(), id);
    let crtc = closed.crtc;
    drop(closed);
    client.wait("kernel lease close", |e| e.finished);
    client.destroy();
    assert_eq!(client.offered(name, &desktop), id);
    Scanout::disabled(client.card(), crtc);

    // Keep requests across each loss, even when the kernel reuses every
    // numeric object ID. Only the new connector can authorize a fresh grant.
    let stale = client.request(client.connector());
    let unplugged = Scanout::start(client.acquire(), client.card(), id);
    let (mut view, before) = lease_desktop(socket, host, &desktop);
    checkpoint("lease-unplug");
    client.revoked(&unplugged);
    if client.events.global.is_none() {
        client.release();
    }
    checkpoint("lease-replug");
    let id = client.offered(name, &desktop);
    client.reject(stale);
    drop(unplugged);

    let repaint = |view: &mut View, output: &Output, commit, color| {
        view.client.sync();
        view.client.window.ack_configure();
        view.present(host, output, commit, color)
    };
    let [survivor] = outputs(host);
    assert_eq!(survivor.connector, desktop.connector);
    assert_eq!(survivor.id, desktop.id);
    let after = repaint(&mut view, &survivor, 2, GREEN);
    after.follows(&before);

    let previous = client.events.global.unwrap();
    let stale = client.request(client.connector());
    let suspended = Scanout::start(client.acquire(), client.card(), id);
    checkpoint("lease-switch-away");
    host.inactive();
    client.wait("lease revoked by seat loss", |e| e.finished);
    suspended.inactive(client.card());
    client.destroy();
    client.wait("lease global removal", |e| e.global.is_none());
    client.release();
    view.client
        .expect(Event::Window(Window::GlobalRemoved(view.global)));
    checkpoint("lease-return");

    // Keep the original surface and SHM allocation. Bind the replacement
    // wl_output and acknowledge the latest XDG configure before repainting.
    let Event::Window(Window::OutputScale(global, 1)) = view
        .client
        .take(|e| matches!(e, Event::Window(Window::OutputScale(id, _)) if id != view.global))
    else {
        panic!("expected the replacement VKMS output at scale 1");
    };
    view.global = global;
    let [resumed] = outputs(host);
    assert_eq!(resumed.connector, desktop.connector);
    assert_ne!(resumed.id, desktop.id);
    let id = client.offered(name, &resumed);
    // The first reoffer must already be safe, even if cleanup had to wait
    // until the seat returned. Check before submitting a new frame or lease.
    suspended.revoked(client.card());
    let returned = repaint(&mut view, &resumed, 3, BLUE);
    assert_ne!(returned.target.generation, after.target.generation);
    assert!(returned.time > after.time);
    assert_ne!(client.events.global, Some(previous));
    client.reject(stale);
    drop(suspended);

    lock_and_wake(socket, host, &mut client, name, &resumed, id);
    let [awake] = outputs(host);
    assert_eq!(awake.id, resumed.id);
    let restored = repaint(&mut view, &awake, 4, YELLOW);
    assert_eq!(restored.target.generation, returned.target.generation);
    assert!(restored.time > returned.time);
    view.close();
    println!("VKMS lease: destruction, disconnect, unplug, VT recovery and lock revoked scanout");
}

fn lock_and_wake(
    socket: &Path,
    host: &Host,
    client: &mut Client,
    name: &str,
    desktop: &Output,
    id: u32,
) {
    // No grant, standby or topology change: a new Wayland offer can
    // describe the exact same kernel resources after unlock. Combining
    // the two generations must deny the lease without killing the client.
    let previous = client.connector().clone();
    let pending = client.request(&previous);
    let mut mixed = Client::open(socket);
    let duplicate = mixed.request(mixed.connector());
    let (mut temporary, lock) = Client::locker(host);
    client.withdrawn();
    mixed.withdrawn();
    lock.unlock_and_destroy();
    temporary.sync().unwrap();
    assert_eq!(client.offered(name, desktop), id);
    assert_ne!(&previous, client.connector());
    pending.request_connector(client.connector());
    client.reject(pending);
    assert_eq!(mixed.offered(name, desktop), id);
    duplicate.request_connector(mixed.connector());
    duplicate.request_connector(mixed.connector());
    expect_error(
        mixed,
        duplicate.id().protocol_id(),
        Error::DuplicateConnector,
    );
    previous.destroy();
    drop(temporary);

    let stale = client.request(client.connector());
    let held = client.request(client.connector());
    let locked = Scanout::start(client.acquire(), client.card(), id);
    let (mut locker, lock) = Client::locker(host);
    client.revoked(&locked);
    client.reject(stale);
    assert!(client.events.offer.is_none());

    // A fresh bind still gets its own unauthenticated discovery file and
    // device.done while covered, but no connector authority.
    let fresh = Client::open(socket);
    assert!(fresh.events.offer.is_none(), "lease offer under lock");
    fresh.check_card(desktop);
    let card = fresh.card();
    card.set_client_capability(ClientCapability::Atomic, true)
        .unwrap();
    let desktop_crtc = card
        .resource_handles()
        .unwrap()
        .crtcs()
        .iter()
        .copied()
        .find(|crtc| *crtc != locked.crtc)
        .unwrap();
    assert_eq!(card.active(desktop_crtc), 1);

    host.arm_standby();
    client.wait("standby lease global removal", |e| e.global.is_none());
    assert!(client.events.offer.is_none());
    assert_eq!(card.active(desktop_crtc), 0);
    locked.revoked(card);
    client.release();

    // Only the acknowledged private locker can wake via unlock. Keep its
    // registry across publication of the new ordinary-client global.
    lock.unlock_and_destroy();
    locker.sync().unwrap();
    let id = client.offered(name, desktop);
    locker.deny_lease(client.events.global.unwrap());
    assert_eq!(card.active(desktop_crtc), 1);
    locked.revoked(card);
    client.reject(held);
    let renewed = Scanout::start(client.acquire(), client.card(), id);
    client.destroy();
    assert_eq!(client.offered(name, desktop), id);
    renewed.revoked(card);
}

#[derive(Debug)]
struct Card(OwnedFd);

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

impl drm::Device for Card {}
impl control::Device for Card {}

impl Card {
    fn active(&self, crtc: crtc::Handle) -> u64 {
        let properties = self.get_properties(crtc).unwrap();
        let (_, &active) = properties
            .iter()
            .find(|&(prop, _)| self.get_property(*prop).unwrap().name() == c"ACTIVE")
            .unwrap();
        active
    }
}

struct Scanout {
    file: Card,
    crtc: crtc::Handle,
    _buffer: DumbBuffer,
}

impl Scanout {
    fn start(file: Card, discovery: &Card, id: u32) -> Self {
        file.set_client_capability(ClientCapability::UniversalPlanes, true)
            .unwrap();
        let resources = control::get_lease(&file).unwrap();
        let (&[connector], &[crtc], &[plane]) = (
            resources.connectors.as_slice(),
            resources.crtcs.as_slice(),
            resources.planes.as_slice(),
        ) else {
            panic!("expected exactly one connector, CRTC and plane");
        };
        // get_lease classifies known IDs only. Also reject extra raw objects.
        assert_eq!(
            drm_ffi::mode::get_lease(file.as_fd(), None)
                .unwrap()
                .count_objects,
            3
        );
        assert_eq!(u32::from(connector), id);
        let properties = file.get_properties(plane).unwrap();
        let (_, &kind) = properties
            .iter()
            .find(|&(prop, _)| file.get_property(*prop).unwrap().name() == c"type")
            .unwrap();
        assert_eq!(kind, PlaneType::Primary as u64);
        Self::disabled(discovery, crtc);

        let sink = file.get_connector(connector, false).unwrap();
        assert_eq!(sink.state(), connector::State::Connected);
        let &mode = sink
            .modes()
            .iter()
            .min_by_key(|m| {
                let (w, h) = m.size();
                u32::from(w) * u32::from(h)
            })
            .expect("VKMS connector mode");
        let (w, h) = mode.size();
        let buffer = file
            .create_dumb_buffer((w.into(), h.into()), DrmFourcc::Xrgb8888, 32)
            .unwrap();
        let fb = file.add_framebuffer(&buffer, 24, 32).unwrap();
        file.set_crtc(crtc, Some(fb), (0, 0), &[connector], Some(mode))
            .unwrap();
        let active = discovery.get_crtc(crtc).unwrap();
        assert_eq!(active.mode().unwrap().size(), mode.size());
        assert_eq!(active.framebuffer(), Some(fb));
        println!("VKMS lease: {sink} id={id} {crtc:?} primary={plane:?} {w}x{h} fb={fb:?}");
        Self {
            file,
            crtc,
            _buffer: buffer,
        }
    }

    fn disabled(discovery: &Card, crtc: crtc::Handle) {
        let state = discovery.get_crtc(crtc).unwrap();
        assert_eq!(state.mode(), None, "{crtc:?} still enabled");
        assert_eq!(state.framebuffer(), None, "{crtc:?} still scanning out");
    }

    fn inactive(&self, discovery: &Card) {
        // Logind can drop master before sending Disable. The kernel then
        // rejects all modesets, but can retain the lessor and its object
        // list until the device release completes. Inspect that list and
        // verify blank scanout on the first reoffer, not mid-handoff.
        match drm_ffi::mode::get_lease(self.file.as_fd(), None) {
            Ok(lease) => assert_eq!(lease.count_objects, 0),
            Err(error) => assert_eq!(error.raw_os_error(), Some(libc::EACCES)),
        }
        let error = self
            .file
            .set_crtc(self.crtc, None, (0, 0), &[], None)
            .unwrap_err();
        assert!(
            matches!(error.raw_os_error(), Some(libc::EACCES | libc::ENOENT)),
            "{error}"
        );
        let old = discovery.get_crtc(self.crtc).unwrap();
        assert_eq!(old.mode().is_some(), old.framebuffer().is_some());
        println!(
            "VKMS lease: inactive modeset denied, cleanup pending={}",
            old.framebuffer().is_some()
        );
    }

    fn revoked(&self, discovery: &Card) {
        match drm_ffi::mode::get_lease(self.file.as_fd(), None) {
            Ok(lease) => assert_eq!(lease.count_objects, 0, "retained kernel lease"),
            // GETLEASE requires master. Loss of master alone does not prove
            // the lease is empty; check the filtered object lists as well.
            Err(e) if e.raw_os_error() == Some(libc::EACCES) => {
                let resources = self.file.resource_handles().unwrap();
                assert!(resources.connectors().is_empty());
                assert!(resources.crtcs().is_empty());
                assert!(self.file.plane_handles().unwrap().is_empty());
            }
            Err(e) => panic!("GETLEASE on retained fd: {e}"),
        }
        Self::disabled(discovery, self.crtc);
    }
}

fn malformed(socket: &Path, expected: Error) {
    let mut client = Client::open(socket);
    let request = if expected == Error::WrongDevice {
        let qh = &client.queue.handle();
        let other: Device = client
            .registry
            .bind(client.events.global.unwrap(), 1, qh, ());
        other.create_lease_request(qh, ())
    } else {
        client.create()
    };
    let id = request.id().protocol_id();
    match expected {
        Error::EmptyLease => client.submit(request),
        Error::WrongDevice => request.request_connector(client.connector()),
        Error::DuplicateConnector => {
            request.request_connector(client.connector());
            request.request_connector(client.connector());
        }
        _ => unreachable!(),
    }
    expect_error(client, id, expected);
}

fn expect_error(mut client: Client, id: u32, expected: Error) {
    client.sync().unwrap_err();
    let error = client
        .connection
        .protocol_error()
        .expect("protocol error, not EOF");
    assert_eq!(error.object_id, id);
    assert_eq!(error.code, expected as u32);
}

struct Client {
    connection: Connection,
    registry: wl_registry::WlRegistry,
    queue: EventQueue<Events>,
    events: Events,
}

impl Client {
    fn connect(stream: UnixStream) -> Self {
        let connection = Connection::from_socket(stream).unwrap();
        let queue = connection.new_event_queue();
        let registry = connection.display().get_registry(&queue.handle(), ());
        Self {
            connection,
            registry,
            queue,
            events: Events::default(),
        }
    }

    fn open(socket: &Path) -> Self {
        let mut client = Self::connect(UnixStream::connect(socket).unwrap());
        client.bind();
        client
    }

    fn locker(host: &Host) -> (Self, Lock) {
        let mut locker = Self::connect(host.locker());
        locker.sync().unwrap();
        assert!(locker.events.global.is_none());
        let qh = locker.queue.handle();
        let manager: LockManager =
            locker
                .registry
                .bind(locker.events.lock_manager.unwrap(), 1, &qh, ());
        let lock = manager.lock(&qh, ());
        locker.wait("private lock acknowledgement", |e| e.locked);
        (locker, lock)
    }

    fn deny_lease(&mut self, global: u32) {
        self.sync().unwrap();
        // Even a client that learned the new name from a public peer must
        // not be able to bind a lease device on a private connection.
        self.events.device = Some(self.registry.bind(global, 1, &self.queue.handle(), ()));
        self.sync().unwrap_err();
        assert!(self.connection.protocol_error().is_some());
        assert!(self.events.card.is_none() && self.events.offer.is_none());
    }

    fn bind(&mut self) {
        self.wait("lease device global", |e| e.global.is_some());
        let global = self.events.global.unwrap();
        self.events.device = Some(self.registry.bind(global, 1, &self.queue.handle(), ()));
        self.wait("initial lease device done", |e| e.done);
    }

    fn offered(&mut self, name: &str, desktop: &Output) -> u32 {
        if self.events.device.is_none() {
            self.bind();
        }
        self.wait("desktop and non-desktop offer", |e| {
            e.output.is_some() && e.done && e.offer.is_some()
        });
        let offer = self.events.offer.as_ref().unwrap();
        assert_eq!(offer.name.as_deref(), Some(name));
        self.check_card(desktop);
        let id = offer.id.unwrap();
        let sink = self
            .card()
            .get_connector(control::from_u32(id).unwrap(), false)
            .unwrap();
        assert_eq!(sink.to_string(), name);
        assert_eq!(sink.state(), connector::State::Connected);
        id
    }

    fn check_card(&self, desktop: &Output) {
        let dev = fstat(self.card()).unwrap().st_rdev;
        assert_eq!((major(dev), minor(dev)), desktop.drm_primary);
    }

    fn card(&self) -> &Card {
        self.events.card.as_ref().unwrap()
    }

    fn connector(&self) -> &Connector {
        &self.events.offer.as_ref().unwrap().connector
    }

    fn create(&self) -> Request {
        self.events
            .device
            .as_ref()
            .unwrap()
            .create_lease_request(&self.queue.handle(), ())
    }

    fn request(&self, connector: &Connector) -> Request {
        let request = self.create();
        request.request_connector(connector);
        request
    }

    fn submit(&mut self, request: Request) {
        let lease = request.submit(&self.queue.handle(), ());
        assert!(self.events.lease.replace(lease).is_none());
    }

    fn grant(&mut self, request: Request) -> Card {
        self.submit(request);
        self.wait("grant", |e| e.granted.is_some() || e.finished);
        assert!(!self.events.finished, "lease refused");
        self.events.granted.take().unwrap()
    }

    fn acquire(&mut self) -> Card {
        let connector = self.connector().clone();
        let file = self.grant(self.request(&connector));
        self.withdrawn();
        connector.destroy();
        file
    }

    fn withdrawn(&mut self) {
        self.wait("withdrawn and device done", |e| e.done && e.offer.is_none());
    }

    fn reject(&mut self, request: Request) {
        self.submit(request);
        self.wait("stale request refused", |e| {
            e.granted.is_some() || e.finished
        });
        assert!(self.events.granted.is_none(), "stale request granted");
        self.destroy();
    }

    fn destroy(&mut self) {
        assert!(self.events.granted.is_none(), "unexpected extra lease fd");
        self.events.lease.take().unwrap().destroy();
        self.events.finished = false;
    }

    fn revoked(&mut self, scanout: &Scanout) {
        self.wait("lease finished", |e| e.finished);
        scanout.revoked(self.card());
        self.destroy();
        self.sync().unwrap();
        assert!(self.events.offer.is_none());
    }

    fn release(&mut self) {
        self.events.device.as_ref().unwrap().release();
        self.wait("device released", |e| e.device.is_none());
    }

    fn sync(&mut self) -> Result<(), DispatchError> {
        self.events.synced = false;
        self.connection.display().sync(&self.queue.handle(), ());
        self.until("display sync", |e| e.synced)
    }

    fn wait(&mut self, label: &str, ready: impl Fn(&Events) -> bool) {
        self.until(label, ready).unwrap();
    }

    fn until(&mut self, label: &str, ready: impl Fn(&Events) -> bool) -> Result<(), DispatchError> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            self.queue.dispatch_pending(&mut self.events)?;
            self.queue.flush()?;
            if ready(&self.events) {
                return Ok(());
            }
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .unwrap_or_else(|| panic!("timeout waiting for {label}: {:?}", self.events));
            let Some(guard) = self.queue.prepare_read() else {
                continue;
            };
            let mut fds = [PollFd::from_borrowed_fd(
                guard.connection_fd(),
                PollFlags::IN,
            )];
            match poll(&mut fds, Some(&Timespec::try_from(remaining).unwrap())) {
                Ok(0) => panic!("timeout waiting for {label}: {:?}", self.events),
                Err(rustix::io::Errno::INTR) => continue,
                Err(e) => panic!("{label}: {e}"),
                Ok(_) => {}
            }
            match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
}

#[derive(Debug, Default)]
struct Events {
    output: Option<u32>,
    lock_manager: Option<u32>,
    locked: bool,
    global: Option<u32>,
    device: Option<Device>,
    card: Option<Card>,
    offer: Option<Offer>,
    done: bool,
    lease: Option<Lease>,
    granted: Option<Card>,
    finished: bool,
    synced: bool,
}

#[derive(Debug)]
struct Offer {
    connector: Connector,
    name: Option<String>,
    described: bool,
    id: Option<u32>,
    done: bool,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Events {
    fn event(
        state: &mut Self,
        _: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == LockManager::interface().name => {
                assert_eq!(version, 1);
                assert!(state.lock_manager.replace(name).is_none());
            }
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == Device::interface().name => {
                assert_eq!(version, 1);
                assert!(state.global.replace(name).is_none());
            }
            wl_registry::Event::Global {
                name, interface, ..
            } if interface == "wl_output" => {
                assert!(
                    state.output.replace(name).is_none(),
                    "non-desktop wl_output"
                );
            }
            wl_registry::Event::GlobalRemove { name } if state.global == Some(name) => {
                state.global = None
            }
            wl_registry::Event::GlobalRemove { name } if state.output == Some(name) => {
                state.output = None
            }
            _ => {}
        }
    }
}

impl Dispatch<Device, ()> for Events {
    event_created_child!(Events, Device, [device::EVT_CONNECTOR_OPCODE => (Connector, ())]);

    fn event(
        state: &mut Self,
        proxy: &Device,
        event: device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        assert_eq!(state.device.as_ref(), Some(proxy));
        match event {
            device::Event::DrmFd { fd } => {
                let card = Card(fd);
                assert!(!card.authenticated().unwrap());
                assert!(
                    matches!(drm_ffi::mode::list_lessees(card.as_fd(), None), Err(e) if e.kind() == io::ErrorKind::PermissionDenied)
                );
                assert!(state.card.replace(card).is_none());
            }
            device::Event::Connector { id } => {
                assert!(state.card.is_some());
                assert!(state.offer.is_none(), "more than one lease offer");
                state.done = false;
                state.offer = Some(Offer {
                    connector: id,
                    name: None,
                    described: false,
                    id: None,
                    done: false,
                });
            }
            device::Event::Done => {
                assert!(state.card.is_some());
                assert!(state.offer.as_ref().is_none_or(|offer| offer.done));
                state.done = true;
            }
            device::Event::Released => {
                state.device = None;
                state.card = None;
                state.offer = None;
                state.done = false;
            }
            _ => unreachable!(),
        }
    }
}

impl Dispatch<Connector, ()> for Events {
    fn event(
        state: &mut Self,
        proxy: &Connector,
        event: offer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let offer = state.offer.as_mut().unwrap();
        assert_eq!(proxy, &offer.connector);
        match event {
            offer::Event::Name { name } => assert!(offer.name.replace(name).is_none()),
            offer::Event::Description { description } => {
                assert!(!description.trim().is_empty());
                offer.described = true;
                offer.done = false;
            }
            offer::Event::ConnectorId { connector_id } => {
                assert!(offer.id.replace(connector_id).is_none())
            }
            offer::Event::Done => {
                assert!(offer.name.is_some() && offer.described && offer.id.is_some());
                offer.done = true;
            }
            offer::Event::Withdrawn => {
                assert!(offer.done && state.done);
                state.offer = None;
                state.done = false;
            }
            _ => unreachable!(),
        }
    }
}

impl Dispatch<Lease, ()> for Events {
    fn event(
        state: &mut Self,
        proxy: &Lease,
        event: lease::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        assert_eq!(state.lease.as_ref(), Some(proxy));
        assert!(!state.finished);
        match event {
            lease::Event::LeaseFd { leased_fd } => {
                assert!(state.granted.replace(Card(leased_fd)).is_none())
            }
            lease::Event::Finished => state.finished = true,
            _ => unreachable!(),
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for Events {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.synced = true;
    }
}

impl Dispatch<Lock, ()> for Events {
    fn event(
        state: &mut Self,
        _: &Lock,
        event: lock::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        assert!(matches!(event, lock::Event::Locked));
        state.locked = true;
    }
}

delegate_noop!(Events: LockManager);
delegate_noop!(Events: Request);
