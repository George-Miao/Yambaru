use wayland_client::globals::GlobalListContents;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_keyboard, wl_output, wl_pointer, wl_region,
    wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_subcompositor, wl_subsurface, wl_touch,
};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::ext::session_lock::v1::client::ext_session_lock_v1;
use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_confined_pointer_v1;
use wayland_protocols::xdg::shell::client::{xdg_popup, xdg_positioner, xdg_surface, xdg_wm_base};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1;

use super::{
    ExtSessionLockManagerV1, ExtSessionLockV1, ZwlrLayerShellV1, ZwlrLayerSurfaceV1,
    ZwpPointerConstraintsV1,
};

#[derive(Default)]
pub(super) struct Events {
    pub(super) workspaces: super::workspaces::Catalog,
    pub(super) configure: Option<(u32, u32, u32)>,
    pub(super) closed: bool,
    pub(super) frame: bool,
    pub(super) locked: bool,
    pub(super) press: Option<u32>,
    pub(super) pointer_device: Option<wl_pointer::WlPointer>,
    pub(super) confinement: Vec<bool>,
    pub(super) touches: Vec<wl_touch::Event>,
    pub(super) popup_geometry: bool,
    pub(super) popup_configured: bool,
    pub(super) popup_done: bool,
    pub(super) pointer: Option<(WlSurface, f64, f64)>,
    pub(super) keyboard: Option<WlSurface>,
    pub(super) buttons: Vec<(u32, bool, u32)>,
    pub(super) keys: Vec<(u32, bool, u32)>,
    // Even a transient enter followed by leave must be visible to the lock
    // test.
    pub(super) activity: bool,
}

delegate_noop!(Events: ZwlrLayerShellV1);
delegate_noop!(Events: ExtSessionLockManagerV1);
delegate_noop!(Events: ZwpPointerConstraintsV1);
delegate_noop!(Events: xdg_positioner::XdgPositioner);
delegate_noop!(Events: wl_compositor::WlCompositor);
delegate_noop!(Events: wl_subcompositor::WlSubcompositor);
delegate_noop!(Events: wl_subsurface::WlSubsurface);
delegate_noop!(Events: wl_region::WlRegion);
delegate_noop!(Events: ignore wl_output::WlOutput);
delegate_noop!(Events: ignore WlSurface);
delegate_noop!(Events: ignore wl_shm::WlShm);
delegate_noop!(Events: wl_shm_pool::WlShmPool);

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Events {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // Initial globals are checked by Wire. A private admission must not
        // advertise a new privileged global to an already bound registry.
        if let wl_registry::Event::Global { interface, .. } = event {
            super::Authority::Public.check(&interface);
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for Events {
    fn event(
        events: &mut Self,
        _: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        assert!(!events.closed, "event after layer close: {event:?}");
        match event {
            zwlr_layer_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => {
                events.configure = Some((serial, width, height));
            }
            zwlr_layer_surface_v1::Event::Closed => events.closed = true,
            _ => unreachable!(),
        }
    }
}

impl Dispatch<ExtSessionLockV1, ()> for Events {
    fn event(
        events: &mut Self,
        _: &ExtSessionLockV1,
        event: ext_session_lock_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        assert!(matches!(event, ext_session_lock_v1::Event::Locked));
        assert!(!events.locked);
        events.locked = true;
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Events {
    fn event(
        _: &mut Self,
        wm: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl Dispatch<xdg_popup::XdgPopup, ()> for Events {
    fn event(
        events: &mut Self,
        _: &xdg_popup::XdgPopup,
        event: xdg_popup::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        assert!(
            !events.popup_done,
            "xdg_popup event after popup_done: {event:?}"
        );
        match event {
            xdg_popup::Event::Configure {
                x,
                y,
                width,
                height,
            } => {
                assert_eq!((x, y, width, height), (40, 96, 48, 32));
                events.popup_geometry = true;
            }
            xdg_popup::Event::PopupDone => events.popup_done = true,
            _ => unreachable!(),
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for Events {
    fn event(
        events: &mut Self,
        xdg: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            assert!(!events.popup_done, "xdg_surface.configure after popup_done");
            xdg.ack_configure(serial);
            events.popup_configured = true;
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for Events {
    fn event(
        events: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        assert!(!events.frame);
        events.frame = true;
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for Events {
    fn event(
        _: &mut Self,
        buffer: &wl_buffer::WlBuffer,
        _: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        buffer.destroy();
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for Events {
    fn event(
        events: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
            assert!(caps.contains(wl_seat::Capability::Pointer | wl_seat::Capability::Keyboard));
            // Touch hotplug repeats the full set of capabilities.
            if events.pointer_device.is_none() {
                events.pointer_device = Some(seat.get_pointer(qh, ()));
                seat.get_keyboard(qh, ());
            }
        }
    }
}

impl Dispatch<wl_touch::WlTouch, ()> for Events {
    fn event(
        events: &mut Self,
        _: &wl_touch::WlTouch,
        event: wl_touch::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_touch::Event::Down { serial, .. } = event {
            events.press = Some(serial);
        }
        events.touches.push(event);
        events.activity = true;
    }
}

impl Dispatch<zwp_confined_pointer_v1::ZwpConfinedPointerV1, ()> for Events {
    fn event(
        events: &mut Self,
        _: &zwp_confined_pointer_v1::ZwpConfinedPointerV1,
        event: zwp_confined_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        events.confinement.push(match event {
            zwp_confined_pointer_v1::Event::Confined => true,
            zwp_confined_pointer_v1::Event::Unconfined => false,
            _ => unreachable!(),
        });
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for Events {
    fn event(
        events: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                surface,
                surface_x,
                surface_y,
                ..
            } => {
                events.pointer = Some((surface, surface_x, surface_y));
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                let (_, x, y) = events
                    .pointer
                    .as_mut()
                    .expect("motion without pointer focus");
                (*x, *y) = (surface_x, surface_y);
            }
            wl_pointer::Event::Button {
                serial,
                button,
                time,
                state: WEnum::Value(edge),
            } => {
                assert!(events.pointer.is_some());
                if edge == wl_pointer::ButtonState::Pressed {
                    events.press = Some(serial);
                }
                events
                    .buttons
                    .push((button, edge == wl_pointer::ButtonState::Pressed, time));
            }
            wl_pointer::Event::Leave { .. } => {
                events.pointer = None;
                return;
            }
            _ => return,
        }
        events.activity = true;
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Events {
    fn event(
        events: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Enter { surface, keys, .. } => {
                assert!(keys.is_empty());
                events.keyboard = Some(surface);
            }
            wl_keyboard::Event::Key {
                key,
                time,
                state: WEnum::Value(edge),
                ..
            } => {
                assert!(events.keyboard.is_some());
                events
                    .keys
                    .push((key, edge == wl_keyboard::KeyState::Pressed, time));
            }
            wl_keyboard::Event::Leave { .. } => {
                events.keyboard = None;
                return;
            }
            _ => return,
        }
        events.activity = true;
    }
}
