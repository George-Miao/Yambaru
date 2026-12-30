use std::io;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Instant;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use wayland_client::backend::WaylandError;
use wayland_client::globals::{GlobalList, registry_queue_init};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_output::WlOutput;
use wayland_client::protocol::wl_shm::{Format, WlShm};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy};
pub(super) use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1 as Handle;
pub(super) use wayland_protocols::ext::foreign_toplevel_list::v1::client::ext_foreign_toplevel_list_v1::ExtForeignToplevelListV1 as List;
pub(super) use wayland_protocols::ext::image_capture_source::v1::client::ext_foreign_toplevel_image_capture_source_manager_v1::ExtForeignToplevelImageCaptureSourceManagerV1 as WindowSources;
pub(super) use wayland_protocols::ext::image_capture_source::v1::client::ext_image_capture_source_v1::ExtImageCaptureSourceV1 as Source;
pub(super) use wayland_protocols::ext::image_capture_source::v1::client::ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1 as Sources;
pub(super) use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_frame_v1::{ExtImageCopyCaptureFrameV1 as Frame, FailureReason};
pub(super) use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_manager_v1::{ExtImageCopyCaptureManagerV1 as Manager, Options};
pub(super) use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1 as Capture;
pub(super) use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1 as LockManager;
pub(super) use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::ZwlrLayerShellV1 as Layers;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::Anchor;
use yambaru_wayland::Session;

use super::Server;
use super::buffer::{Buffer, Image};
use super::common::{DISPLAY, TIMEOUT};
use super::events::{Events, Window};

pub(super) struct Wire {
    pub(super) connection: Connection,
    globals: GlobalList,
    queue: EventQueue<Events>,
    events: Events,
}

impl Wire {
    pub(super) fn observer(connection: Connection) -> Self {
        Self::new(connection, false)
    }

    fn private(
        server: &Server,
        admit: fn(&mut Session, UnixStream) -> io::Result<()>,
        portal: bool,
    ) -> Self {
        let (socket, peer) = UnixStream::pair().unwrap();
        server.call(move |s| admit(s, socket)).unwrap();
        Self::new(Connection::from_socket(peer).unwrap(), portal)
    }

    fn new(connection: Connection, portal: bool) -> Self {
        let (globals, queue) = registry_queue_init(&connection).unwrap();
        globals.contents().with_list(|list| {
            assert!(list.iter().any(|g| g.interface == "wl_output"));
            for global in list {
                match global.interface.as_str() {
                    "ext_output_image_capture_source_manager_v1"
                    | "ext_foreign_toplevel_list_v1"
                    | "ext_foreign_toplevel_image_capture_source_manager_v1"
                    | "ext_image_copy_capture_manager_v1" => {
                        assert!(portal, "unexpected {}", global.interface);
                        assert_eq!(global.version, 1);
                    }
                    "zwlr_layer_shell_v1" | "ext_session_lock_manager_v1" => assert!(!portal),
                    "zwlr_screencopy_manager_v1"
                    | "zwlr_export_dmabuf_manager_v1"
                    | "zwp_input_method_manager_v2"
                    | "ext_data_control_manager_v1"
                    | "zwlr_data_control_manager_v1"
                    | "zwlr_virtual_pointer_manager_v1"
                    | "zwp_virtual_keyboard_manager_v1" => {
                        panic!("unexpected {}", global.interface)
                    }
                    _ => {}
                }
            }
        });
        Self {
            connection,
            globals,
            queue,
            events: Events::default(),
        }
    }

    pub(super) fn sync(&mut self) {
        self.queue.roundtrip(&mut self.events).unwrap();
    }

    fn wait(&mut self, label: &str, ready: impl Fn(&Events) -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            self.queue.dispatch_pending(&mut self.events).unwrap();
            self.queue.flush().unwrap();
            if ready(&self.events) {
                return;
            }
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .unwrap_or_else(|| panic!("timed out waiting for {label}"));
            let Some(guard) = self.queue.prepare_read() else {
                continue;
            };
            let mut fds = [PollFd::from_borrowed_fd(
                guard.connection_fd(),
                PollFlags::IN,
            )];
            match poll(&mut fds, Some(&Timespec::try_from(remaining).unwrap())) {
                Ok(0) => panic!("timed out waiting for {label}"),
                Err(rustix::io::Errno::INTR) => continue,
                Err(error) => panic!("{label}: {error}"),
                Ok(_) => {}
            }
            match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => panic!("{label}: {error}"),
            }
        }
    }

    fn global(&self, name: &str) -> u32 {
        self.globals.contents().with_list(|list| {
            list.iter()
                .find(|g| g.interface == name)
                .expect("missing global")
                .name
        })
    }

    // Registry numbers are local to a display. Only the advertised output
    // names identify the same monitors on the desktop and broker connections.
    pub(super) fn discover_outputs(&mut self) {
        let qh = self.queue.handle();
        let count = self.globals.contents().with_list(|list| {
            let mut count = 0;
            for global in list.iter().filter(|g| g.interface == "wl_output") {
                assert!(global.version >= 4);
                let _: WlOutput = self
                    .globals
                    .registry()
                    .bind(global.name, 4, &qh, global.name);
                count += 1;
            }
            count
        });
        self.sync();
        assert_eq!(self.events.outputs.len(), count);
    }

    fn output(&self, name: &str) -> &WlOutput {
        &self
            .events
            .outputs
            .iter()
            .find(|(n, _)| n == name)
            .expect("missing named output")
            .1
    }

    pub(super) fn output_global(&self, name: &str) -> u32 {
        *self.output(name).data::<u32>().unwrap()
    }

    fn rejected(mut self) -> (String, u32) {
        self.queue.roundtrip(&mut self.events).unwrap_err();
        let error = self
            .connection
            .protocol_error()
            .expect("protocol error, not EOF");
        (error.object_interface, error.code)
    }

    pub(super) fn notification(server: &Server, output: u32) -> Self {
        let mut wire = Self::private(server, Session::admit_shell, false);
        let qh = wire.queue.handle();
        let shell: Layers = wire.globals.bind(&qh, 4..=4, ()).unwrap();
        let compositor: WlCompositor = wire.globals.bind(&qh, 1..=3, ()).unwrap();
        let shm = wire.globals.bind(&qh, 1..=1, ()).unwrap();
        let head = wire.globals.registry().bind(output, 1, &qh, ());
        let surface = compositor.create_surface(&qh, ());
        let role = shell.get_layer_surface(
            &surface,
            Some(&head),
            Layer::Overlay,
            "notice".into(),
            &qh,
            (),
        );
        role.set_anchor(Anchor::Top | Anchor::Left);
        role.set_size(96, 96);
        surface.commit();
        wire.wait("notification configure", |e| e.configured);
        let buffer = Buffer::new(&shm, &qh, [96, 96], 0, Format::Xrgb8888);
        surface.attach(Some(&buffer.proxy), 0, 0);
        surface.damage(0, 0, 96, 96);
        surface.frame(&qh, ());
        surface.commit();
        wire.wait("notification presentation", |e| e.shown);
        wire
    }

    pub(super) fn unlock(server: &Server) {
        let mut wire = Self::private(server, Session::admit_locker, false);
        let qh = wire.queue.handle();
        let manager: LockManager = wire.globals.bind(&qh, 1..=1, ()).unwrap();
        let lock = manager.lock(&qh, ());
        wire.wait("opaque cover", |e| e.locked);
        let connection = wire.connection.clone();
        server.frames(
            move |_| {
                lock.unlock_and_destroy();
                connection.flush().unwrap();
            },
            |s| !s.locked(),
        );
        wire.sync();
    }
}

pub(super) struct Portal {
    pub(super) wire: Wire,
    sources: Sources,
    window_sources: WindowSources,
    manager: Manager,
    shm: WlShm,
}

impl Portal {
    pub(super) fn new(server: &Server) -> Self {
        let mut wire = Wire::private(server, Session::admit_portal, true);
        wire.discover_outputs();
        let qh = wire.queue.handle();
        let sources = wire.globals.bind(&qh, 1..=1, ()).unwrap();
        let window_sources = wire.globals.bind(&qh, 1..=1, ()).unwrap();
        let manager = wire.globals.bind(&qh, 1..=1, ()).unwrap();
        let shm = wire.globals.bind(&qh, 1..=1, ()).unwrap();
        Self {
            wire,
            sources,
            window_sources,
            manager,
            shm,
        }
    }

    pub(super) fn check_roles(&self, ordinary: &Wire) {
        for interface in [
            "wl_compositor",
            "xdg_wm_base",
            "wl_seat",
            "wl_data_device_manager",
        ] {
            ordinary.global(interface);
        }
        // The broker must not acquire desktop or input authority.
        self.wire.globals.contents().with_list(|list| {
            let mut outputs = 0;
            for global in list {
                match global.interface.as_str() {
                    "wl_output" => {
                        assert!(global.version >= 4);
                        outputs += 1;
                    }
                    "wl_shm" => assert!(global.version >= 1),
                    "ext_output_image_capture_source_manager_v1"
                    | "ext_foreign_toplevel_list_v1"
                    | "ext_foreign_toplevel_image_capture_source_manager_v1"
                    | "ext_image_copy_capture_manager_v1" => {
                        assert_eq!(global.version, 1);
                    }
                    other => panic!("unexpected broker global: {other}"),
                }
            }
            assert_eq!(outputs, 2);
        });
    }

    // A private registry name is not a capability. Each protocol error
    // must kill only its sender, so attempt each bind on a fresh connection.
    pub(super) fn check_denied(&self, runtime: &Path, server: &Server) {
        let ordinary = || {
            let stream = UnixStream::connect(runtime.join(DISPLAY)).unwrap();
            Wire::observer(Connection::from_socket(stream).unwrap())
        };
        let shell = || {
            let wire = Wire::private(server, Session::admit_shell, false);
            wire.global(Layers::interface().name);
            wire
        };
        for connect in [&ordinary as &dyn Fn() -> Wire, &shell] {
            self.reject_bind::<Manager>(connect());
            self.reject_bind::<Sources>(connect());
            self.reject_bind::<List>(connect());
            self.reject_bind::<WindowSources>(connect());
        }
    }

    fn reject_bind<T: Proxy + 'static>(&self, denied: Wire)
    where
        Events: Dispatch<T, ()>,
    {
        let name = self.wire.global(T::interface().name);
        denied
            .globals
            .registry()
            .bind::<T, _, _>(name, 1, &denied.queue.handle(), ());
        let (interface, _) = denied.rejected();
        assert!(
            matches!(interface.as_str(), "wl_display" | "wl_registry"),
            "{interface}"
        );
    }

    pub(super) fn disconnected(self) {
        // A non-reading peer must lose its socket, irrespective of whether
        // the final stopped/failed messages fit in the send buffer.
        let mut fds = [PollFd::new(&self.wire.connection, PollFlags::HUP)];
        assert_eq!(
            poll(&mut fds, Some(&Timespec::try_from(TIMEOUT).unwrap())).unwrap(),
            1
        );
        assert!(fds[0].revents().contains(PollFlags::HUP));
    }

    pub(super) fn source(&self, name: &str) -> Source {
        self.sources
            .create_source(self.wire.output(name), &self.wire.queue.handle(), ())
    }

    pub(super) fn watch_windows(&self) {
        let _: List = self
            .wire
            .globals
            .bind(&self.wire.queue.handle(), 1..=1, ())
            .unwrap();
    }

    pub(super) fn windows(&mut self) -> &[Window] {
        self.wire.sync();
        let windows = &self.wire.events.windows;
        assert!(windows.iter().all(|window| window.done));
        windows
    }

    pub(super) fn only_window(&mut self) -> &Window {
        let [window] = self.windows() else {
            panic!("expected one eligible window");
        };
        window
    }

    pub(super) fn window_source(&self, handle: &Handle) -> Source {
        self.window_sources
            .create_source(handle, &self.wire.queue.handle(), ())
    }

    pub(super) fn retired(mut self, server: &Server, session: &Capture, size: [i32; 2]) {
        if !server.call(|s| s.portal_attached()) {
            self.disconnected();
            return;
        }
        self.wire.sync();
        assert_eq!(self.wire.events.stopped.as_ref(), Some(session));
        let mut buffer = self.buffer(size, 12, Format::Xrgb8888);
        let frame = self.frame(session, size);
        frame.attach_buffer(&buffer.proxy);
        frame.damage_buffer(0, 0, size[0], size[1]);
        frame.capture();
        self.finish(frame, Err(FailureReason::Stopped));
        buffer.unchanged();
    }

    pub(super) fn request(&self, source: &Source, options: Options) -> Capture {
        self.manager
            .create_session(source, options, &self.wire.queue.handle(), ())
    }

    pub(super) fn grant(&mut self, source: &Source, size: [i32; 2], options: Options) -> Capture {
        let session = self.request(source, options);
        // The real backend has exactly one roundtrip to negotiate buffers.
        self.wire.sync();
        self.constraints(&session, size);
        session
    }

    pub(super) fn constraints(&mut self, session: &Capture, size: [i32; 2]) {
        let events = &mut self.wire.events;
        assert_eq!(events.done.take().as_ref(), Some(session));
        assert_eq!(events.offer.take(), Some(size.map(|v| v as u32)));
        assert!(events.stopped.is_none());
    }

    pub(super) fn denied(&mut self, source: &Source) {
        self.denied_with(source, Options::empty());
    }

    pub(super) fn denied_with(&mut self, source: &Source, options: Options) {
        let session = self.request(source, options);
        self.wire.sync();
        let events = &mut self.wire.events;
        assert_eq!(events.stopped.take(), Some(session.clone()));
        assert!(events.done.is_none() && events.offer.is_none());
        session.destroy();
    }

    pub(super) fn buffer(&self, size: [i32; 2], pad: i32, format: Format) -> Buffer {
        Buffer::new(&self.shm, &self.wire.queue.handle(), size, pad, format)
    }

    pub(super) fn frame(&self, session: &Capture, size: [i32; 2]) -> Frame {
        session.create_frame(&self.wire.queue.handle(), size)
    }

    pub(super) fn finish(&mut self, frame: Frame, expected: Result<(), FailureReason>) {
        self.wire
            .wait("frame completion", |e| e.frame.result.is_some());
        let receipt = std::mem::take(&mut self.wire.events.frame);
        let (finished, result) = receipt.result.unwrap();
        assert_eq!(finished, frame);
        assert_eq!(result, expected);
        frame.destroy();
    }

    pub(super) fn copy(&mut self, session: &Capture, size: [i32; 2]) -> Image {
        let buffer = self.buffer(size, 12, Format::Xrgb8888);
        let frame = self.frame(session, size);
        frame.attach_buffer(&buffer.proxy);
        frame.damage_buffer(0, 0, size[0], size[1]);
        frame.capture();
        self.finish(frame, Ok(()));
        buffer.proxy.destroy();
        buffer.read()
    }

    pub(super) fn invalid_damage(self, session: &Capture) {
        use wayland_protocols::ext::image_copy_capture::v1::client::ext_image_copy_capture_frame_v1::Error;

        let frame = self.frame(session, [640, 480]);
        frame.damage_buffer(-1, 0, 1, 1);
        let (interface, code) = self.wire.rejected();
        assert_eq!(interface, Frame::interface().name);
        assert_eq!(code, Error::InvalidBufferDamage as u32);
    }
}
