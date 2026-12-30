use std::fs::File;
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Instant;

use events::Events;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::backend::WaylandError;
use wayland_client::globals::{GlobalList, registry_queue_init};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::protocol::wl_shm::{Format, WlShm};
use wayland_client::protocol::wl_subcompositor::WlSubcompositor;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::protocol::wl_touch;
use wayland_client::{Connection, EventQueue, Proxy};
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_manager_v1::ExtSessionLockManagerV1;
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1::ExtSessionLockV1;
use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_confined_pointer_v1::ZwpConfinedPointerV1;
use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_pointer_constraints_v1::{
    Lifetime, ZwpPointerConstraintsV1,
};
use wayland_protocols::xdg::shell::client::xdg_popup::XdgPopup;
use wayland_protocols::xdg::shell::client::xdg_positioner;
use wayland_protocols::xdg::shell::client::xdg_surface::XdgSurface;
use wayland_protocols::xdg::shell::client::xdg_wm_base::XdgWmBase;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::{
    Layer, ZwlrLayerShellV1,
};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    Error, ZwlrLayerSurfaceV1,
};
use yambaru_wayland::Session;

use super::common::{DISPLAY, TIMEOUT};
use super::{Client, Server};

mod events;
mod workspaces;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Authority {
    Public,
    Shell,
    Lock,
}

impl Authority {
    fn check(self, interface: &str) {
        match interface {
            "zwlr_layer_shell_v1" | "ext_workspace_manager_v1" => assert_eq!(self, Self::Shell),
            "ext_session_lock_manager_v1" => assert_eq!(self, Self::Lock),
            "zwp_input_method_manager_v2"
            | "zwlr_data_control_manager_v1"
            | "ext_data_control_manager_v1"
            | "zwlr_virtual_pointer_manager_v1"
            | "zwp_virtual_keyboard_manager_v1"
            | "zwlr_screencopy_manager_v1"
            | "ext_image_copy_capture_manager_v1"
            | "zwlr_export_dmabuf_manager_v1" => {
                panic!("unexpected {interface} for {self:?}")
            }
            _ => {}
        }
    }
}

fn private(server: &Server, admit: fn(&mut Session, UnixStream) -> io::Result<()>) -> Connection {
    let (stream, peer) = UnixStream::pair().unwrap();
    server.call(move |s| admit(s, stream)).unwrap();
    Connection::from_socket(peer).unwrap()
}

struct Wire {
    connection: Connection,
    globals: GlobalList,
    queue: EventQueue<Events>,
    events: Events,
}

impl Wire {
    fn new(connection: Connection, authority: Authority) -> Self {
        let (globals, queue) = registry_queue_init(&connection).unwrap();
        globals.contents().with_list(|list| {
            assert!(list.iter().any(|g| g.interface == "xdg_wm_base"));
            for global in list {
                authority.check(&global.interface);
            }
        });
        Self {
            connection,
            globals,
            queue,
            events: Events::default(),
        }
    }

    fn sync(&mut self) {
        self.queue.roundtrip(&mut self.events).unwrap();
    }

    fn rejected(mut self) -> (String, u32) {
        self.queue.roundtrip(&mut self.events).unwrap_err();
        let error = self
            .connection
            .protocol_error()
            .expect("expected protocol rejection, not EOF");
        (error.object_interface, error.code)
    }

    // A sync reply only orders requests. Wait for configure, coverage or an
    // actual frame independently of the display thread's refresh schedule.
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
            let mut socket = [PollFd::from_borrowed_fd(
                guard.connection_fd(),
                PollFlags::IN,
            )];
            match poll(&mut socket, Some(&Timespec::try_from(remaining).unwrap())) {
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
}

pub(super) fn check_public(runtime: &Path, app: &Client, server: &Server, output: u32) {
    let mut observer = Wire::new(app.client.connection().clone(), Authority::Public);
    let shell = Shell::new(server, Some(output), Layer::Top);
    observer.sync();
    let global = shell.wire.globals.contents().with_list(|list| {
        list.iter()
            .find(|g| g.interface == ZwlrLayerShellV1::interface().name)
            .unwrap()
            .name
    });
    // The global name is not a capability. Issue a real bind from a second
    // ordinary connection even though the compositor omitted the announcement.
    let socket = UnixStream::connect(runtime.join(DISPLAY)).unwrap();
    let public = Wire::new(Connection::from_socket(socket).unwrap(), Authority::Public);
    public
        .globals
        .registry()
        .bind::<ZwlrLayerShellV1, _, _>(global, 1, &public.queue.handle(), ());
    let (interface, _) = public.rejected();
    assert!(
        matches!(interface.as_str(), "wl_display" | "wl_registry"),
        "{interface}"
    );
    drop(shell);
    observer.sync();
}

// Use the compositor's opaque fallback, not a custom surface that could hide
// an accidentally composed panel. Only the confirmed owner sends unlock.
pub(super) struct Cover(Wire, ExtSessionLockV1);

pub(super) struct Popup {
    pub(super) surface: WlSurface,
    xdg: XdgSurface,
    role: XdgPopup,
}

impl Cover {
    pub(super) fn confirmed(server: &Server) -> Self {
        let mut wire = Wire::new(private(server, Session::admit_locker), Authority::Lock);
        let qh = wire.queue.handle();
        let manager: ExtSessionLockManagerV1 = wire.globals.bind(&qh, 1..=1, ()).unwrap();
        let lock = manager.lock(&qh, ());
        wire.wait("opaque cover", |events| events.locked);
        Self(wire, lock)
    }

    pub(super) fn unlock(mut self) {
        self.1.unlock_and_destroy();
        self.0.sync();
    }
}

// One root per peer, like independent panel and notification processes.
pub(super) struct Shell {
    wire: Wire,
    seat: WlSeat,
    compositor: WlCompositor,
    shm: WlShm,
    pub(super) surface: WlSurface,
    pub(super) role: ZwlrLayerSurfaceV1,
}

impl Shell {
    pub(super) fn new(server: &Server, output: Option<u32>, layer: Layer) -> Self {
        let mut wire = Wire::new(private(server, Session::admit_shell), Authority::Shell);
        let qh = wire.queue.handle();
        let globals = &wire.globals;
        let shell: ZwlrLayerShellV1 = globals.bind(&qh, 4..=4, ()).unwrap();
        let compositor: WlCompositor = globals.bind(&qh, 1..=3, ()).unwrap();
        let shm = globals.bind(&qh, 1..=1, ()).unwrap();
        let seat = globals.bind(&qh, 1..=1, ()).unwrap();
        let head = output.map(|name| globals.registry().bind(name, 1, &qh, ()));
        let surface = compositor.create_surface(&qh, ());
        let role =
            shell.get_layer_surface(&surface, head.as_ref(), layer, "waybar".into(), &qh, ());
        wire.sync();
        assert!(
            wire.events.configure.is_none(),
            "configure before initial commit"
        );
        Self {
            wire,
            seat,
            compositor,
            shm,
            surface,
            role,
        }
    }

    pub(super) fn sync(&mut self) {
        self.wire.sync();
    }

    pub(super) fn configure(&mut self, size: (u32, u32)) -> u32 {
        assert!(self.wire.events.configure.is_none());
        self.surface.commit();
        self.acknowledge(size)
    }

    pub(super) fn acknowledge(&mut self, size: (u32, u32)) -> u32 {
        self.wire.wait("layer configure", |e| e.configure.is_some());
        let (serial, width, height) = self.wire.events.configure.take().unwrap();
        assert_eq!((width, height), size);
        self.role.ack_configure(serial);
        serial
    }

    pub(super) fn rejected(self, error: Error) {
        let (interface, code) = self.wire.rejected();
        assert_eq!(interface, ZwlrLayerSurfaceV1::interface().name);
        assert_eq!(code, error as u32);
    }

    pub(super) fn closed(&mut self) {
        self.wire.wait("layer close", |e| e.closed);
    }

    fn attach(&self, surface: &WlSurface, row: &[u8], height: i32) {
        let stride = i32::try_from(row.len()).unwrap();
        let width = stride / 4;
        let mut file = File::from(memfd_create("layer", MemfdFlags::CLOEXEC).unwrap());
        for _ in 0..height {
            file.write_all(row).unwrap();
        }
        let qh = self.wire.queue.handle();
        let pool = self.shm.create_pool(file.as_fd(), height * stride, &qh, ());
        let buffer = pool.create_buffer(0, width, height, stride, Format::Argb8888, &qh, ());
        pool.destroy();
        surface.attach(Some(&buffer), 0, 0);
        surface.damage(0, 0, width, height);
    }

    pub(super) fn solid(&self, width: usize, height: i32, argb: u32) {
        self.attach(&self.surface, &argb.to_ne_bytes().repeat(width), height);
    }

    pub(super) fn notification(&self) {
        // Transparent padding, an opaque red action, then premultiplied
        // half-green. Only the action accepts clicks.
        let mut row = [[0; 4]; 160];
        row[32..96].fill(0xffff0000u32.to_ne_bytes());
        row[96..].fill(0x80008000u32.to_ne_bytes());
        self.attach(&self.surface, row.as_flattened(), 96);
        let region = self.compositor.create_region(&self.wire.queue.handle(), ());
        region.add(32, 0, 64, 96);
        self.surface.set_input_region(Some(&region));
        region.destroy();
    }

    pub(super) fn child(&self) -> WlSurface {
        let qh = self.wire.queue.handle();
        let manager: WlSubcompositor = self.wire.globals.bind(&qh, 1..=1, ()).unwrap();
        let child = self.compositor.create_surface(&qh, ());
        let role = manager.get_subsurface(&child, &self.surface, &qh, ());
        role.set_position(240, 12);
        self.attach(&child, &0xffffff00u32.to_ne_bytes().repeat(48), 48);
        child.commit();
        child
    }

    fn request_popup(&mut self) -> Popup {
        let qh = self.wire.queue.handle();
        let wm: XdgWmBase = self.wire.globals.bind(&qh, 1..=1, ()).unwrap();
        let surface = self.compositor.create_surface(&qh, ());
        let xdg = wm.get_xdg_surface(&surface, &qh, ());
        let positioner = wm.create_positioner(&qh, ());
        positioner.set_size(48, 32);
        positioner.set_anchor_rect(63, 94, 2, 2);
        positioner.set_anchor(xdg_positioner::Anchor::Bottom);
        positioner.set_gravity(xdg_positioner::Gravity::Bottom);
        let role = xdg.get_popup(None, &positioner, &qh, ());
        positioner.destroy();
        self.role.get_popup(&role);
        role.grab(&self.seat, self.wire.events.press.take().unwrap());
        surface.commit();
        Popup { surface, xdg, role }
    }

    pub(super) fn popup(&mut self) -> Popup {
        let popup = self.request_popup();
        self.wire.wait("popup configure", |e| e.popup_configured);
        assert!(self.wire.events.popup_geometry);
        self.attach(&popup.surface, &0xffffff00u32.to_ne_bytes().repeat(48), 32);
        popup.surface.frame(&self.wire.queue.handle(), ());
        popup.surface.commit();
        self.presented();
        popup
    }

    pub(super) fn denied_popup(&mut self) -> Popup {
        let popup = self.request_popup();
        // Drain through the queued initial commit, not just up to popup_done.
        self.sync();
        let events = &self.wire.events;
        assert!(events.popup_done, "missing popup_done for rejected grab");
        assert!(
            !events.popup_geometry,
            "denied popup received xdg_popup.configure"
        );
        assert!(
            !events.popup_configured,
            "denied popup received xdg_surface.configure"
        );
        popup
    }

    pub(super) fn popup_done(&mut self) {
        self.wire.wait("popup_done", |e| e.popup_done);
    }

    pub(super) fn dismiss(&mut self, popup: Popup) {
        self.popup_done();
        popup.role.destroy();
        popup.xdg.destroy();
        popup.surface.destroy();
        self.show();
        self.wire.events.popup_done = false;
        self.wire.events.popup_configured = false;
        self.wire.events.popup_geometry = false;
    }

    pub(super) fn submit(&self) {
        self.surface.frame(&self.wire.queue.handle(), ());
        self.surface.commit();
    }

    pub(super) fn presented(&mut self) {
        self.wire.wait("layer frame", |e| e.frame);
        self.wire.events.frame = false;
    }

    pub(super) fn show(&mut self) {
        self.submit();
        self.presented();
    }

    pub(super) fn listen_touch(&mut self) {
        self.seat.get_touch(&self.wire.queue.handle(), ());
        self.sync();
    }

    pub(super) fn touches(&mut self) -> Vec<wl_touch::Event> {
        self.sync();
        std::mem::take(&mut self.wire.events.touches)
    }

    pub(super) fn buttons(&mut self, expected: &[(u32, bool, u32)]) {
        self.sync();
        assert_eq!(self.wire.events.buttons, expected);
        self.wire.events.buttons.clear();
    }

    pub(super) fn confine(&self) -> ZwpConfinedPointerV1 {
        let qh = self.wire.queue.handle();
        let manager: ZwpPointerConstraintsV1 = self.wire.globals.bind(&qh, 1..=1, ()).unwrap();
        let pointer = self.wire.events.pointer_device.as_ref().unwrap();
        let constraint =
            manager.confine_pointer(&self.surface, pointer, None, Lifetime::Persistent, &qh, ());
        manager.destroy();
        constraint
    }

    pub(super) fn confinement(&mut self, expected: &[bool]) {
        self.sync();
        assert_eq!(self.wire.events.confinement, expected);
        self.wire.events.confinement.clear();
    }

    pub(super) fn keyboard(&self) -> Option<&WlSurface> {
        self.wire.events.keyboard.as_ref()
    }

    pub(super) fn pointer(&self) -> Option<(&WlSurface, f64, f64)> {
        self.wire
            .events
            .pointer
            .as_ref()
            .map(|(surface, x, y)| (surface, *x, *y))
    }

    pub(super) fn keys(&mut self, expected: &[(u32, bool, u32)]) {
        self.sync();
        let events = &mut self.wire.events;
        assert_eq!(
            events.keyboard.as_ref(),
            (!expected.is_empty()).then_some(&self.surface)
        );
        assert_eq!(events.keys, expected);
        events.keys.clear();
    }

    pub(super) fn reset_activity(&mut self) {
        self.sync();
        self.wire.events.activity = false;
    }

    pub(super) fn hidden(&mut self) {
        self.sync();
        let events = &self.wire.events;
        assert!(events.pointer.is_none() && events.keyboard.is_none());
        assert!(!events.activity, "input leaked under cover");
        assert!(!events.frame, "invisible shell received a callback");
    }
}
