use std::io;

use wayland_client::protocol::{wl_keyboard, wl_pointer, wl_seat};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::pointer_constraints::zv1::client::{
    zwp_locked_pointer_v1, zwp_pointer_constraints_v1,
};
use wayland_protocols::wp::relative_pointer::zv1::client::{
    zwp_relative_pointer_manager_v1, zwp_relative_pointer_v1,
};

use super::{ClientEvent, Surface, Window, XdgClient};

#[derive(Debug, Default)]
pub(super) struct Seat {
    pub(super) relative: Option<zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1>,
    pub(super) constraints: Option<zwp_pointer_constraints_v1::ZwpPointerConstraintsV1>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
}

impl XdgClient {
    /// Request a lock on this window. Wait for `Locked(true)` before sending motion.
    pub fn lock_pointer(&self) -> io::Result<()> {
        let seat = &self.window.seat;
        let (Some(constraints), Some(pointer)) = (&seat.constraints, &seat.pointer) else {
            return Err(io::Error::other("no lockable pointer"));
        };
        constraints.lock_pointer(
            &self.surface,
            pointer,
            None,
            zwp_pointer_constraints_v1::Lifetime::Oneshot,
            &self.queue.handle(),
            (),
        );
        self.queue.flush().map_err(io::Error::other)
    }
}

delegate_noop!(Window: zwp_pointer_constraints_v1::ZwpPointerConstraintsV1);
delegate_noop!(Window: zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1);

impl Dispatch<wl_seat::WlSeat, ()> for Window {
    fn event(
        window: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        else {
            return;
        };
        if caps.contains(wl_seat::Capability::Pointer) && window.seat.pointer.is_none() {
            let pointer = seat.get_pointer(qh, ());
            if let Some(manager) = &window.seat.relative {
                manager.get_relative_pointer(&pointer, qh, ());
            }
            window.seat.pointer = Some(pointer);
        }
        if caps.contains(wl_seat::Capability::Keyboard) && window.seat.keyboard.is_none() {
            window.seat.keyboard = Some(seat.get_keyboard(qh, ()));
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for Window {
    fn event(
        window: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        window.events.push(match event {
            wl_pointer::Event::Enter { surface, .. } => {
                ClientEvent::PointerFocus(Some(*surface.data::<Surface>().unwrap()))
            }
            wl_pointer::Event::Leave { .. } => ClientEvent::PointerFocus(None),
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => ClientEvent::Motion {
                x: surface_x,
                y: surface_y,
            },
            _ => return,
        });
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Window {
    fn event(
        window: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        window.events.push(match event {
            wl_keyboard::Event::Enter { .. } => ClientEvent::KeyboardFocus(true),
            wl_keyboard::Event::Leave { .. } => ClientEvent::KeyboardFocus(false),
            _ => return,
        });
    }
}

impl Dispatch<zwp_locked_pointer_v1::ZwpLockedPointerV1, ()> for Window {
    fn event(
        window: &mut Self,
        _: &zwp_locked_pointer_v1::ZwpLockedPointerV1,
        event: zwp_locked_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        window.events.push(match event {
            zwp_locked_pointer_v1::Event::Locked => ClientEvent::Locked(true),
            zwp_locked_pointer_v1::Event::Unlocked => ClientEvent::Locked(false),
            _ => return,
        });
    }
}

impl Dispatch<zwp_relative_pointer_v1::ZwpRelativePointerV1, ()> for Window {
    fn event(
        window: &mut Self,
        _: &zwp_relative_pointer_v1::ZwpRelativePointerV1,
        event: zwp_relative_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwp_relative_pointer_v1::Event::RelativeMotion {
            utime_hi,
            utime_lo,
            dx,
            dy,
            dx_unaccel,
            dy_unaccel,
        } = event
        {
            window.events.push(ClientEvent::Relative {
                time_us: (u64::from(utime_hi) << 32) | u64::from(utime_lo),
                delta: (dx, dy),
                unaccelerated: (dx_unaccel, dy_unaccel),
            });
        }
    }
}
