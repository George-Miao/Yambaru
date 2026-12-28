use std::collections::BTreeMap;
use std::fs::File;
use std::io::{ErrorKind, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::time::Instant;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::backend::WaylandError;
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_keyboard, wl_output, wl_registry, wl_seat, wl_shm,
    wl_shm_pool, wl_subcompositor, wl_subsurface, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1;
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_surface_v1::{
    self, ExtSessionLockSurfaceV1,
};
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::{
    self, ExtSessionLockV1,
};

use super::common::TIMEOUT;
use super::{Client, Server};

// Keep the ordinary client's registry alive to catch even a transient
// advertisement during private admission in the same process.
pub(super) struct Observer(EventQueue<Registry>);

impl Observer {
    pub(super) fn new(app: &Client) -> Self {
        let connection = app.client.connection();
        let mut queue = connection.new_event_queue::<Registry>();
        connection.display().get_registry(&queue.handle(), ());
        let mut registry = Registry::default();
        queue.roundtrip(&mut registry).unwrap();
        assert!(registry.shell);
        Self(queue)
    }

    pub(super) fn check(&mut self) {
        self.0.roundtrip(&mut Registry::default()).unwrap();
    }
}

#[derive(Default)]
struct Registry {
    shell: bool,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Registry {
    fn event(
        state: &mut Self,
        _: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global { interface, .. } = event {
            assert_ne!(interface, ExtSessionLockManagerV1::interface().name);
            state.shell |= interface == "xdg_wm_base";
        }
    }
}

pub(super) struct Locker {
    connection: Connection,
    queue: EventQueue<Events>,
    events: Events,
    lock: ExtSessionLockV1,
}

#[derive(Default)]
struct Events {
    manager: Option<ExtSessionLockManagerV1>,
    compositor: Option<wl_compositor::WlCompositor>,
    subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    shm: Option<wl_shm::WlShm>,
    outputs: BTreeMap<u32, wl_output::WlOutput>,
    configures: BTreeMap<u32, u32>,
    locked: bool,
    refused: bool,
    frame: bool,
    indicator: bool,
    focus: Option<wl_surface::WlSurface>,
    keys: Vec<(u32, bool, u32)>,
}

#[derive(Clone, Copy)]
enum Part {
    Root,
    Indicator,
}

enum Claim {
    First,
    Duplicate,
}

impl Locker {
    pub(super) fn request(server: &Server) -> Self {
        let (stream, peer) = UnixStream::pair().unwrap();
        server.call(move |s| s.admit_locker(stream)).unwrap();
        let connection = Connection::from_socket(peer).unwrap();
        let mut queue = connection.new_event_queue();
        let qh = queue.handle();
        connection.display().get_registry(&qh, ());
        let mut events = Events::default();
        queue.roundtrip(&mut events).unwrap();
        let manager = events.manager.as_ref().expect("private lock global");
        let lock = manager.lock(&qh, Claim::First);
        let mut locker = Self {
            connection,
            queue,
            events,
            lock,
        };
        locker.sync();
        locker
    }

    fn sync(&mut self) {
        self.queue.roundtrip(&mut self.events).unwrap();
    }

    pub(super) fn pending(&mut self) {
        self.sync();
        assert!(!self.events.locked, "locked without any presented output");
    }

    // A display sync orders requests, not presentation. Bound the wait for
    // a real lock event or frame callback independently of the child timeout.
    fn wait(&mut self, label: &str, ready: impl Fn(&Events) -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            self.queue.dispatch_pending(&mut self.events).unwrap();
            self.queue.flush().unwrap();
            if ready(&self.events) {
                return;
            }
            let Some(guard) = self.queue.prepare_read() else {
                continue;
            };
            let mut socket = [PollFd::from_borrowed_fd(
                guard.connection_fd(),
                PollFlags::IN,
            )];
            let timeout =
                Timespec::try_from(deadline.saturating_duration_since(Instant::now())).unwrap();
            match poll(&mut socket, Some(&timeout)) {
                Ok(0) => panic!("timed out waiting for {label}"),
                Err(rustix::io::Errno::INTR) => continue,
                Err(error) => panic!("{label}: {error}"),
                Ok(_) => {}
            }
            match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(error)) if error.kind() == ErrorKind::WouldBlock => {}
                Err(error) => panic!("{label}: {error}"),
            }
        }
    }

    pub(super) fn wait_locked(&mut self) {
        self.wait("locked", |events| events.locked);
    }

    pub(super) fn reject_competition(&mut self, server: &Server) {
        let (stream, _peer) = UnixStream::pair().unwrap();
        let error = server.call(move |s| s.admit_locker(stream)).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::AlreadyExists);
        let manager = self.events.manager.as_ref().unwrap();
        let duplicate = manager.lock(&self.queue.handle(), Claim::Duplicate);
        self.sync();
        assert!(self.events.refused);
        duplicate.destroy();
        self.sync();
    }

    fn surface(&self) -> wl_surface::WlSurface {
        self.events
            .compositor
            .as_ref()
            .unwrap()
            .create_surface(&self.queue.handle(), ())
    }

    fn configure(
        &mut self,
        surface: &wl_surface::WlSurface,
        global: u32,
    ) -> (ExtSessionLockSurfaceV1, u32) {
        self.sync();
        let head = &self.events.outputs[&global];
        let role = self
            .lock
            .get_lock_surface(surface, head, &self.queue.handle(), global);
        self.sync();
        let serial = self
            .events
            .configures
            .remove(&global)
            .expect("lock configure");
        (role, serial)
    }

    fn attach(
        &self,
        surface: &wl_surface::WlSurface,
        part: Part,
        [r, g, b]: [u8; 3],
    ) -> wl_buffer::WlBuffer {
        let (w, h) = match part {
            Part::Root => (640, 480),
            Part::Indicator => (32, 24),
        };
        let mut file = File::from(memfd_create("cover", MemfdFlags::CLOEXEC).unwrap());
        let mut row = u32::from_be_bytes([255, r, g, b])
            .to_ne_bytes()
            .repeat(w as usize);
        if matches!(part, Part::Root) {
            // A transparent stripe must reveal the opaque fallback, not a
            // cached copy of the XDG surface.
            row[160 * 4..184 * 4].fill(0);
        }
        for _ in 0..h {
            file.write_all(&row).unwrap();
        }
        let qh = self.queue.handle();
        let shm = self.events.shm.as_ref().unwrap();
        let pool = shm.create_pool(file.as_fd(), w * h * 4, &qh, ());
        let buffer = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Argb8888, &qh, ());
        pool.destroy();
        surface.attach(Some(&buffer), 0, 0);
        surface.damage(0, 0, w, h);
        surface.frame(&qh, part);
        surface.commit();
        buffer
    }

    pub(super) fn paint(&mut self, global: u32, rgb: [u8; 3]) {
        let surface = self.surface();
        let (role, serial) = self.configure(&surface, global);
        role.ack_configure(serial);
        self.attach(&surface, Part::Root, rgb);
        self.wait("lock frame", |events| events.frame);
        self.events.frame = false;
    }

    pub(super) fn indicator(
        &mut self,
        global: u32,
        root: [u8; 3],
        first: [u8; 3],
        next: [u8; 3],
        inspect: impl Fn(),
    ) {
        let surface = self.surface();
        let child = self.surface();
        let sub = self.events.subcompositor.as_ref().unwrap();
        let indicator = sub.get_subsurface(&child, &surface, &self.queue.handle(), ());
        indicator.set_position(104, 140);
        let (role, serial) = self.configure(&surface, global);
        role.ack_configure(serial);
        self.attach(&child, Part::Indicator, first);
        // The real locker drops the one-shot root buffer in the same burst
        // as its first commit. Its contents remain current across child
        // updates.
        self.attach(&surface, Part::Root, root).destroy();
        self.wait("lock and indicator", |events| {
            events.frame && events.indicator
        });
        self.events.frame = false;
        self.events.indicator = false;
        inspect();

        self.attach(&child, Part::Indicator, next);
        self.sync();
        assert!(
            !self.events.indicator,
            "synchronized indicator presented before parent commit"
        );
        inspect();
        surface.commit();
        self.wait("updated indicator", |events| events.indicator);
        self.events.indicator = false;
    }

    pub(super) fn keys(&mut self, expected: &[(u32, bool, u32)]) {
        self.sync();
        assert_eq!(self.events.keys, expected);
        self.events.keys.clear();
    }

    pub(super) fn commit_before_ack(mut self, global: u32) {
        let surface = self.surface();
        self.configure(&surface, global);
        self.attach(&surface, Part::Root, [255; 3]);
        let (interface, code) = self.protocol_error();
        assert_eq!(interface, ExtSessionLockSurfaceV1::interface().name);
        assert_eq!(
            code,
            ext_session_lock_surface_v1::Error::CommitBeforeFirstAck as u32
        );
    }

    pub(super) fn early_unlock(mut self) {
        self.lock.unlock_and_destroy();
        // The request destroys its client-side proxy, so only the error
        // code is portable across Wayland backends.
        let (_, code) = self.protocol_error();
        assert_eq!(code, ext_session_lock_v1::Error::InvalidUnlock as u32);
    }

    fn protocol_error(&mut self) -> (String, u32) {
        self.queue.roundtrip(&mut self.events).unwrap_err();
        let error = self
            .connection
            .protocol_error()
            .expect("Wayland protocol error");
        (error.object_interface, error.code)
    }

    pub(super) fn revoked(mut self) {
        self.lock.unlock_and_destroy();
        self.queue.roundtrip(&mut self.events).unwrap_err();
        assert!(
            self.connection.protocol_error().is_none(),
            "expected socket revocation"
        );
    }

    pub(super) fn unlock_after_flip(mut self, server: &Server) {
        assert!(self.events.locked);
        let lock = self.lock.clone();
        let connection = self.connection.clone();
        // Arm the frame observer before sending the request, so even a
        // completed restore within the first dispatch cannot be missed.
        server.frames(
            move |_| {
                lock.unlock_and_destroy();
                connection.flush().unwrap();
            },
            |s| !s.locked(),
        );
        self.sync();
    }

    pub(super) fn unlock(mut self) {
        assert!(self.events.locked);
        self.lock.unlock_and_destroy();
        self.sync();
    }
}

delegate_noop!(Events: ExtSessionLockManagerV1);
delegate_noop!(Events: wl_compositor::WlCompositor);
delegate_noop!(Events: wl_subcompositor::WlSubcompositor);
delegate_noop!(Events: wl_subsurface::WlSubsurface);
delegate_noop!(Events: ignore wl_output::WlOutput);
delegate_noop!(Events: ignore wl_shm::WlShm);
delegate_noop!(Events: wl_shm_pool::WlShmPool);
delegate_noop!(Events: ignore wl_buffer::WlBuffer);
delegate_noop!(Events: ignore wl_surface::WlSurface);

impl Dispatch<wl_registry::WlRegistry, ()> for Events {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                interface, name, ..
            } => match interface.as_str() {
                "wl_compositor" => state.compositor = Some(registry.bind(name, 1, qh, ())),
                "wl_subcompositor" => state.subcompositor = Some(registry.bind(name, 1, qh, ())),
                "wl_shm" => state.shm = Some(registry.bind(name, 1, qh, ())),
                "wl_seat" => {
                    registry.bind::<wl_seat::WlSeat, _, _>(name, 1, qh, ());
                }
                "wl_output" => {
                    state.outputs.insert(name, registry.bind(name, 1, qh, ()));
                }
                "ext_session_lock_manager_v1" => {
                    state.manager = Some(registry.bind(name, 1, qh, ()))
                }
                _ => {}
            },
            wl_registry::Event::GlobalRemove { name } => {
                state.outputs.remove(&name);
                state.configures.remove(&name);
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtSessionLockV1, Claim> for Events {
    fn event(
        state: &mut Self,
        _: &ExtSessionLockV1,
        event: ext_session_lock_v1::Event,
        claim: &Claim,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match (claim, event) {
            (Claim::First, ext_session_lock_v1::Event::Locked) if !state.locked => {
                state.locked = true
            }
            (Claim::Duplicate, ext_session_lock_v1::Event::Finished) if !state.refused => {
                state.refused = true
            }
            (_, event) => panic!("unexpected lock outcome: {event:?}"),
        }
    }
}

impl Dispatch<ExtSessionLockSurfaceV1, u32> for Events {
    fn event(
        state: &mut Self,
        _: &ExtSessionLockSurfaceV1,
        event: ext_session_lock_surface_v1::Event,
        global: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_session_lock_surface_v1::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            // 640x480 at 1x and 960x720 at 1.5x have identical logical extents.
            assert_eq!((width, height), (640, 480));
            state.configures.insert(*global, serial);
        }
    }
}

impl Dispatch<wl_callback::WlCallback, Part> for Events {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        part: &Part,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let shown = match part {
            Part::Root => &mut state.frame,
            Part::Indicator => &mut state.indicator,
        };
        assert!(!*shown);
        *shown = true;
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for Events {
    fn event(
        _: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
            && caps.contains(wl_seat::Capability::Keyboard)
        {
            seat.get_keyboard(qh, ());
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Events {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Enter { surface, keys, .. } => {
                assert!(keys.is_empty(), "held keys crossed the lock boundary");
                state.focus = Some(surface);
            }
            wl_keyboard::Event::Leave { .. } => state.focus = None,
            wl_keyboard::Event::Key {
                key,
                time,
                state: WEnum::Value(edge),
                ..
            } => {
                assert!(state.focus.is_some(), "key without lock surface focus");
                state
                    .keys
                    .push((key, edge == wl_keyboard::KeyState::Pressed, time));
            }
            _ => {}
        }
    }
}
