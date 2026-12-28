use std::io;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;

use rustix::net::sockopt::socket_cookie;
use wayland_sys::client::*;
use wayland_sys::common::{wl_fixed_t, wl_fixed_to_double};
use wayland_sys::ffi_dispatch;
use wlcs::ffi_display_server_api::{WlcsExtensionDescriptor, WlcsIntegrationDescriptor};
use wlcs::{Wlcs, extension_list};
use yambaru_wayland::TestInput;

use crate::session::{Command, Control, Headless};

static EXTENSIONS: &[WlcsExtensionDescriptor] = extension_list!(
    ("wl_compositor", 6),
    ("wl_subcompositor", 1),
    ("wl_shm", 2),
    ("wl_data_device_manager", 3),
    ("wl_output", 4),
    ("wl_seat", 9),
    ("xdg_wm_base", 6),
    ("zwp_relative_pointer_manager_v1", 1),
    ("zwp_pointer_constraints_v1", 1),
    ("wp_viewporter", 1),
    ("wp_fractional_scale_manager_v1", 1),
    ("zxdg_output_manager_v1", 3),
);

static DESCRIPTOR: WlcsIntegrationDescriptor = WlcsIntegrationDescriptor {
    version: 1,
    num_extensions: EXTENSIONS.len(),
    supported_extensions: EXTENSIONS.as_ptr(),
};

pub(super) struct Server(Option<Headless>);

impl Server {
    fn control(&self) -> &Control {
        &self.0.as_ref().expect("WLCS server not started").control
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Wlcs for Server {
    type Pointer = Pointer;
    type Touch = NoTouch;

    fn new() -> Self {
        Self(None)
    }

    fn get_descriptor(&self) -> &WlcsIntegrationDescriptor {
        &DESCRIPTOR
    }

    fn start(&mut self) {
        assert!(self.0.is_none(), "WLCS server already started");
        self.0 = Some(Headless::start());
    }

    fn stop(&mut self) {
        if let Some(session) = self.0.take() {
            session.stop();
        }
    }

    fn create_client_socket(&self) -> io::Result<OwnedFd> {
        let (client, server) = UnixStream::pair()?;
        // A socket cookie survives dup and cannot alias a reused FD number.
        let id = socket_cookie(&client)?;
        self.control().apply(Command::Connect(id, server));
        Ok(client.into())
    }

    fn position_window_absolute(
        &self,
        display: *mut wl_display,
        surface: *mut wl_proxy,
        x: i32,
        y: i32,
    ) {
        // SAFETY: WLCS borrows a live display and its wl_surface proxy for this
        // callback. The borrowed socket and both pointers stay on its thread.
        let (client, surface) = unsafe {
            let fd = ffi_dispatch!(wayland_client_handle(), wl_display_get_fd, display);
            let id = ffi_dispatch!(wayland_client_handle(), wl_proxy_get_id, surface);
            (
                socket_cookie(BorrowedFd::borrow_raw(fd)).expect("WLCS client socket"),
                id,
            )
        };
        self.control().apply(Command::Input(TestInput::Position {
            client,
            surface,
            x,
            y,
        }));
    }

    fn create_pointer(&mut self) -> Option<Pointer> {
        Some(Pointer(self.control().clone()))
    }

    fn create_touch(&mut self) -> Option<NoTouch> {
        None
    }
}

pub(super) struct Pointer(Control);

impl Pointer {
    fn ms(&self) -> u32 {
        self.0.start.elapsed().as_millis() as u32
    }

    fn button(&self, code: i32, pressed: bool) {
        self.0.apply(Command::Input(TestInput::Button(
            code as u32,
            pressed,
            self.ms(),
        )));
    }
}

impl wlcs::Pointer for Pointer {
    fn move_absolute(&mut self, x: wl_fixed_t, y: wl_fixed_t) {
        self.0.apply(Command::Input(TestInput::Motion(
            wl_fixed_to_double(x),
            wl_fixed_to_double(y),
            self.ms(),
        )));
    }

    fn move_relative(&mut self, dx: wl_fixed_t, dy: wl_fixed_t) {
        self.0.apply(Command::Input(TestInput::Relative(
            wl_fixed_to_double(dx),
            wl_fixed_to_double(dy),
            self.0.start.elapsed().as_micros() as u64,
        )));
    }

    fn button_up(&mut self, button: i32) {
        self.button(button, false);
    }

    fn button_down(&mut self, button: i32) {
        self.button(button, true);
    }
}

// The WLCS trait requires a type even when the seat has no touch capability.
pub(super) enum NoTouch {}

impl wlcs::Touch for NoTouch {
    fn touch_down(&mut self, _: wl_fixed_t, _: wl_fixed_t) {
        match *self {}
    }

    fn touch_move(&mut self, _: wl_fixed_t, _: wl_fixed_t) {
        match *self {}
    }

    fn touch_up(&mut self) {
        match *self {}
    }
}
