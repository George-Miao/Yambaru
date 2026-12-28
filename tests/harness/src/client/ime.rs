//! The editor shares the XDG connection. The method has its own admitted
//! connection, no XDG role, and no ordinary keyboard or pointer.

use std::io;
use std::time::Instant;

use wayland_client::protocol::wl_subsurface::WlSubsurface;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, delegate_noop};
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_manager_v3::ZwpTextInputManagerV3;
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{self, ZwpTextInputV3};
use wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_keyboard_grab_v2::{
    self, ZwpInputMethodKeyboardGrabV2,
};
use wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_manager_v2::ZwpInputMethodManagerV2;
use wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_method_v2::{
    self, ZwpInputMethodV2,
};
use wayland_protocols_misc::zwp_input_method_v2::client::zwp_input_popup_surface_v2::{
    self, ZwpInputPopupSurfaceV2,
};

use super::{Buffer, ClientEvent, Surface, Window, XdgClient};

#[derive(Debug, Default)]
pub(super) struct State {
    pub(super) editor: Option<ZwpTextInputManagerV3>,
    pub(super) private: bool,
    pub(super) advertised: bool,
    pub(super) manager: Option<ZwpInputMethodManagerV2>,
    text: Vec<zwp_text_input_v3::Event>,
    method: Vec<(ZwpInputMethodV2, zwp_input_method_v2::Event)>,
    grab: Vec<zwp_input_method_keyboard_grab_v2::Event>,
    rectangles: Vec<(WlSurface, Rectangle)>,
    pub(super) membership: Vec<(WlSurface, ClientEvent)>,
}

impl XdgClient {
    pub fn input_method_advertised(&self) -> bool {
        self.window.ime.advertised
    }

    pub fn text_input(&self) -> io::Result<ZwpTextInputV3> {
        let (Some(manager), Some(seat)) = (&self.window.ime.editor, self.seat()) else {
            return Err(io::Error::other("missing text-input-v3 or seat"));
        };
        Ok(manager.get_text_input(seat, &self.queue.handle(), ()))
    }

    pub fn take_text(&mut self) -> Vec<zwp_text_input_v3::Event> {
        std::mem::take(&mut self.window.ime.text)
    }
}

#[derive(Debug)]
pub struct Provider {
    connection: Connection,
    queue: EventQueue<Window>,
    window: Window,
    method: ZwpInputMethodV2,
    buffer_id: u64,
}

pub type Rectangle = (i32, i32, i32, i32);

#[derive(Debug)]
pub struct Popup {
    role: ZwpInputPopupSurfaceV2,
    surface: WlSurface,
    marker: Option<(WlSubsurface, WlSurface)>,
}

impl Popup {
    pub fn surface(&self) -> &WlSurface {
        &self.surface
    }

    pub fn marker(&self) -> Option<&WlSurface> {
        self.marker.as_ref().map(|(_, surface)| surface)
    }

    pub fn destroy(self) {
        if let Some((role, surface)) = self.marker {
            role.destroy();
            surface.destroy();
        }
        self.role.destroy();
        self.surface.destroy();
    }
}

impl Provider {
    pub fn connect(connection: Connection) -> io::Result<Self> {
        let mut queue = connection.new_event_queue();
        let display = connection.display();
        display.get_registry(&queue.handle(), ());
        let mut window = Window::default();
        window.ime.private = true;
        window.sync(&display, &mut queue)?;
        let (Some(manager), Some(seat)) = (&window.ime.manager, &window.seat.proxy) else {
            return Err(io::Error::other("missing input-method-v2 or seat"));
        };
        let method = manager.get_input_method(seat, &queue.handle(), ());
        let mut provider = Self {
            connection,
            queue,
            window,
            method,
            buffer_id: 0,
        };
        provider.sync()?;
        Ok(provider)
    }

    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    pub fn method(&self) -> &ZwpInputMethodV2 {
        &self.method
    }

    pub fn duplicate(&self) -> ZwpInputMethodV2 {
        let seat = self.window.seat.proxy.as_ref().unwrap();
        self.window
            .ime
            .manager
            .as_ref()
            .unwrap()
            .get_input_method(seat, &self.queue.handle(), ())
    }

    pub fn grab(&self) -> ZwpInputMethodKeyboardGrabV2 {
        self.method.grab_keyboard(&self.queue.handle(), ())
    }

    pub fn create_popup(&self) -> io::Result<Popup> {
        let compositor = self
            .window
            .compositor
            .as_ref()
            .ok_or_else(|| io::Error::other("missing wl_compositor"))?;
        let qh = self.queue.handle();
        let surface = compositor.create_surface(&qh, Surface::Popup);
        if let Some(scale) = &self.window.scale {
            scale.get_fractional_scale(&surface, &qh, ());
        }
        let role = self
            .method
            .get_input_popup_surface(&surface, &qh, surface.clone());
        Ok(Popup {
            role,
            surface,
            marker: None,
        })
    }

    /// A synchronized marker eight pixels inside the candidate list.
    /// Its first frame must share the next parent commit.
    pub fn marker(&mut self, popup: &mut Popup, rgb: [u8; 3]) -> io::Result<u64> {
        let (Some(compositor), Some(sub), Some(shm)) = (
            &self.window.compositor,
            &self.window.children.subcompositor,
            &self.window.shm,
        ) else {
            return Err(io::Error::other("missing popup subsurface globals"));
        };
        let qh = self.queue.handle();
        let buffer = Buffer::solid(shm, &qh, &mut self.buffer_id, 8, 8, rgb)?;
        let (_, child) = popup.marker.get_or_insert_with(|| {
            let surface = compositor.create_surface(&qh, Surface::ChildA);
            let role = sub.get_subsurface(&surface, &popup.surface, &qh, ());
            role.set_position(8, 8);
            (role, surface)
        });
        buffer.commit(child, &qh);
        Ok(buffer.id)
    }

    pub fn paint(
        &mut self,
        popup: &Popup,
        width: i32,
        height: i32,
        rgb: [u8; 3],
    ) -> io::Result<u64> {
        let shm = self
            .window
            .shm
            .as_ref()
            .ok_or_else(|| io::Error::other("missing wl_shm"))?;
        let qh = self.queue.handle();
        let buffer = Buffer::solid(shm, &qh, &mut self.buffer_id, width, height, rgb)?;
        buffer.commit(&popup.surface, &qh);
        self.queue.flush().map_err(io::Error::other)?;
        Ok(buffer.id)
    }

    pub fn sync(&mut self) -> io::Result<&[ClientEvent]> {
        self.window
            .sync(&self.connection.display(), &mut self.queue)?;
        if self.window.ime.method.iter().any(|(method, event)| {
            method == &self.method && matches!(event, zwp_input_method_v2::Event::Unavailable)
        }) {
            return Err(io::Error::other("admitted input method unavailable"));
        }
        Ok(&self.window.events)
    }

    pub fn dispatch_until(&mut self, deadline: Instant) -> io::Result<&[ClientEvent]> {
        self.window.events.clear();
        self.window.dispatch(&mut self.queue, deadline, |window| {
            !window.events.is_empty()
        })?;
        Ok(&self.window.events)
    }

    pub fn take_method(&mut self) -> Vec<(ZwpInputMethodV2, zwp_input_method_v2::Event)> {
        std::mem::take(&mut self.window.ime.method)
    }

    pub fn take_grab(&mut self) -> Vec<zwp_input_method_keyboard_grab_v2::Event> {
        std::mem::take(&mut self.window.ime.grab)
    }

    pub fn take_membership(&mut self) -> Vec<(WlSurface, ClientEvent)> {
        std::mem::take(&mut self.window.ime.membership)
    }

    pub fn take_rectangles(&mut self) -> Vec<(WlSurface, Rectangle)> {
        std::mem::take(&mut self.window.ime.rectangles)
    }
}

delegate_noop!(Window: ZwpTextInputManagerV3);
delegate_noop!(Window: ZwpInputMethodManagerV2);

impl Dispatch<ZwpTextInputV3, ()> for Window {
    fn event(
        window: &mut Self,
        _: &ZwpTextInputV3,
        event: zwp_text_input_v3::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        window.ime.text.push(event);
    }
}

impl Dispatch<ZwpInputMethodV2, ()> for Window {
    fn event(
        window: &mut Self,
        method: &ZwpInputMethodV2,
        event: zwp_input_method_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        window.ime.method.push((method.clone(), event));
    }
}

impl Dispatch<ZwpInputMethodKeyboardGrabV2, ()> for Window {
    fn event(
        window: &mut Self,
        _: &ZwpInputMethodKeyboardGrabV2,
        event: zwp_input_method_keyboard_grab_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        window.ime.grab.push(event);
    }
}

impl Dispatch<ZwpInputPopupSurfaceV2, WlSurface> for Window {
    fn event(
        window: &mut Self,
        _: &ZwpInputPopupSurfaceV2,
        event: zwp_input_popup_surface_v2::Event,
        surface: &WlSurface,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_input_popup_surface_v2::Event::TextInputRectangle {
            x,
            y,
            width,
            height,
        } = event
        {
            window
                .ime
                .rectangles
                .push((surface.clone(), (x, y, width, height)));
        }
    }
}
