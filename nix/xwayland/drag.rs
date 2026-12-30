//! One data source per X11 drag, authorized by the real implicit pointer grab.

use hecs::Entity;
use wayland_client::protocol::wl_data_device_manager::DndAction;
use wayland_client::protocol::wl_data_source::{self, WlDataSource};
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
use xcb::x;

use super::{InnerServerState, MyWorld};
use crate::X11Selection;
use crate::xstate::xdnd::{Message, URI};

pub(super) const LEFT: u32 = 0x110;

pub(super) struct Press {
    pub pointer: Entity,
    pub surface: Entity,
    pub serial: u32,
    pub active: bool,
    pub time: u32,
    pub pending: Vec<wayland_client::protocol::wl_pointer::Event>,
}

// Use separate userdata rather than testing the most recent clipboard ID.
// A late send/cancel must never address either the clipboard or a later drag.
struct Drag;

impl Dispatch<WlDataSource, Drag> for MyWorld {
    fn event(
        state: &mut Self,
        source: &WlDataSource,
        event: wl_data_source::Event,
        _: &Drag,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state
            .drops
            .push_back(Message::Source(source.clone(), event));
    }
}

impl<S: X11Selection + 'static> InnerServerState<S> {
    pub(crate) fn drag_origin(&self) -> Option<(x::Window, u32)> {
        let press = self.drag_press.as_ref()?;
        let surface = self.world.get::<&WlSurface>(press.surface).ok()?;
        let (window, ..) = self.drop_target(&surface)?;
        self.world
            .contains(press.pointer)
            .then_some((window, press.serial))
    }

    pub(crate) fn start_export(
        &mut self,
        origin: (x::Window, u32),
    ) -> Option<(WlDataSource, WlSurface)> {
        if self.drag_origin() != Some(origin) {
            return None;
        }
        let press = self.drag_press.as_mut()?;
        if press.active {
            return None;
        }
        let (manager, device) = self.selection_states.drag_device()?;
        let seat = self.world.get::<&WlSeat>(press.pointer).ok()?;
        let surface = self.world.get::<&WlSurface>(press.surface).ok()?;
        if manager.version() < 3 || device.data().seat() != &*seat {
            return None;
        }
        let source = manager.create_data_source(&self.qh, Drag);
        source.offer(URI.to_owned());
        source.set_actions(DndAction::Copy);
        device
            .inner()
            .start_drag(Some(&source), &surface, None, press.serial);
        press.active = true;
        Some((source, (*surface).clone()))
    }
}
