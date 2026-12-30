use std::fs::File;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::fs::FileExt;

use wayland_client::protocol::wl_region::WlRegion;
use wayland_client::protocol::{wl_keyboard, wl_pointer, wl_seat, wl_touch};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
    zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
    zwp_keyboard_shortcuts_inhibitor_v1::{self, ZwpKeyboardShortcutsInhibitorV1},
};
use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_pointer_constraints_v1::{
    Lifetime, ZwpPointerConstraintsV1,
};
use wayland_protocols::wp::pointer_constraints::zv1::client::{
    zwp_confined_pointer_v1, zwp_locked_pointer_v1,
};
use wayland_protocols::wp::relative_pointer::zv1::client::{
    zwp_relative_pointer_manager_v1, zwp_relative_pointer_v1,
};

use super::{ClientEvent, Surface, Window, XdgClient};

#[derive(Debug, Default)]
pub(super) struct Seat {
    pub(super) proxy: Option<wl_seat::WlSeat>,
    pub(super) relative: Option<zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1>,
    pub(super) constraints: Option<ZwpPointerConstraintsV1>,
    pub(super) shortcuts: Option<ZwpKeyboardShortcutsInhibitManagerV1>,
    inhibitor: Option<ZwpKeyboardShortcutsInhibitorV1>,
    keymap: Option<String>,
    axis: bool,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    touch: Option<wl_touch::WlTouch>,
    focus: Option<Surface>,
}

impl XdgClient {
    /// The first seat advertised to this client, shared with its input devices.
    pub fn seat(&self) -> Option<&wl_seat::WlSeat> {
        self.window.seat.proxy.as_ref()
    }

    /// Borrow this seat's pointer for protocols tied to the same input stream.
    pub fn pointer(&self) -> Option<&wl_pointer::WlPointer> {
        self.window.seat.pointer.as_ref()
    }

    /// The surface named by the most recent keyboard enter, until leave.
    pub fn keyboard_focus(&self) -> Option<Surface> {
        self.window.seat.focus
    }

    /// The latest XKB text from this seat, excluding its terminal NUL.
    pub fn keymap(&self) -> Option<&str> {
        self.window.seat.keymap.as_deref()
    }

    pub fn inhibit_shortcuts(&mut self) -> io::Result<()> {
        let seat = &mut self.window.seat;
        let (Some(manager), Some(proxy)) = (&seat.shortcuts, &seat.proxy) else {
            return Err(io::Error::other("missing shortcut inhibition or seat"));
        };
        if seat.inhibitor.is_some() {
            return Err(io::Error::other("already inhibiting shortcuts"));
        }
        seat.inhibitor =
            Some(manager.inhibit_shortcuts(&self.surface, proxy, &self.queue.handle(), ()));
        self.queue.flush().map_err(io::Error::other)
    }

    pub fn release_shortcuts(&mut self) -> io::Result<()> {
        let inhibitor = self
            .window
            .seat
            .inhibitor
            .take()
            .ok_or_else(|| io::Error::other("no shortcut inhibitor"))?;
        inhibitor.destroy();
        self.queue.flush().map_err(io::Error::other)
    }

    /// Forward the initiating serial unchanged. The compositor decides whether
    /// to grab.
    pub fn request_move(&self, serial: u32) -> io::Result<()> {
        let seat = self
            .seat()
            .ok_or_else(|| io::Error::other("missing wl_seat"))?;
        self.toplevel._move(seat, serial);
        self.queue.flush().map_err(io::Error::other)
    }

    fn constraint_target(&self) -> io::Result<(&ZwpPointerConstraintsV1, &wl_pointer::WlPointer)> {
        let seat = &self.window.seat;
        seat.constraints
            .as_ref()
            .zip(seat.pointer.as_ref())
            .ok_or_else(|| io::Error::other("missing pointer or pointer constraints"))
    }

    /// Request a lock on this window. Wait for `Locked(true)` before sending
    /// motion.
    pub fn lock_pointer(&self) -> io::Result<()> {
        self.lock_pointer_with(Lifetime::Oneshot, None)?;
        self.queue.flush().map_err(io::Error::other)
    }

    /// Queue a lock. Keep the proxy to change the region or destroy the lock.
    pub fn lock_pointer_with(
        &self,
        lifetime: Lifetime,
        region: Option<&WlRegion>,
    ) -> io::Result<zwp_locked_pointer_v1::ZwpLockedPointerV1> {
        let (manager, pointer) = self.constraint_target()?;
        Ok(manager.lock_pointer(
            &self.surface,
            pointer,
            region,
            lifetime,
            &self.queue.handle(),
            (),
        ))
    }

    /// Queue confinement. Wait for `Confined(true)` before testing motion.
    pub fn confine_pointer(
        &self,
        lifetime: Lifetime,
        region: Option<&WlRegion>,
    ) -> io::Result<zwp_confined_pointer_v1::ZwpConfinedPointerV1> {
        let (manager, pointer) = self.constraint_target()?;
        Ok(manager.confine_pointer(
            &self.surface,
            pointer,
            region,
            lifetime,
            &self.queue.handle(),
            (),
        ))
    }
}

delegate_noop!(Window: ZwpKeyboardShortcutsInhibitManagerV1);

impl Dispatch<ZwpKeyboardShortcutsInhibitorV1, ()> for Window {
    fn event(
        window: &mut Self,
        _: &ZwpKeyboardShortcutsInhibitorV1,
        event: zwp_keyboard_shortcuts_inhibitor_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let active = match event {
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Active => true,
            zwp_keyboard_shortcuts_inhibitor_v1::Event::Inactive => false,
            _ => return,
        };
        window.events.push(ClientEvent::ShortcutsInhibited(active));
    }
}

delegate_noop!(Window: ZwpPointerConstraintsV1);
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
        // A private method receives keys only from its explicit IME grab.
        if window.ime.private {
            return;
        }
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
        if caps.contains(wl_seat::Capability::Touch) {
            if window.seat.touch.is_none() {
                window.seat.touch = Some(seat.get_touch(qh, ()));
                window.events.push(ClientEvent::TouchCapability(true));
            }
        } else if let Some(touch) = window.seat.touch.take() {
            if touch.version() >= 3 {
                touch.release();
            }
            window.events.push(ClientEvent::TouchCapability(false));
        }
    }
}

impl Dispatch<wl_touch::WlTouch, ()> for Window {
    fn event(
        window: &mut Self,
        _: &wl_touch::WlTouch,
        event: wl_touch::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let event = match event {
            wl_touch::Event::Down {
                serial,
                time,
                surface,
                id,
                x,
                y,
            } => {
                let Some(surface) = surface.data::<Surface>().copied() else {
                    return;
                };
                ClientEvent::TouchDown {
                    serial,
                    time,
                    surface,
                    id,
                    x,
                    y,
                }
            }
            wl_touch::Event::Motion { time, id, x, y } => {
                ClientEvent::TouchMotion { time, id, x, y }
            }
            wl_touch::Event::Up { serial, time, id } => ClientEvent::TouchUp { serial, time, id },
            wl_touch::Event::Frame => ClientEvent::TouchFrame,
            wl_touch::Event::Cancel => ClientEvent::TouchCancel,
            _ => return,
        };
        window.events.push(event);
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
        let event = match event {
            wl_pointer::Event::Enter {
                surface,
                surface_x,
                surface_y,
                ..
            } => {
                // Destroying overlapping surfaces can queue an enter for the
                // next surface after this client already destroyed its proxy.
                if !surface.is_alive() {
                    return;
                }
                window.events.push(ClientEvent::PointerFocus(Some(
                    *surface.data::<Surface>().unwrap(),
                )));
                ClientEvent::PointerEnter {
                    x: surface_x,
                    y: surface_y,
                }
            }
            wl_pointer::Event::Leave { .. } => ClientEvent::PointerFocus(None),
            wl_pointer::Event::Button {
                serial,
                time,
                button,
                state: WEnum::Value(state),
            } => ClientEvent::Button {
                serial,
                time,
                button,
                pressed: state == wl_pointer::ButtonState::Pressed,
            },
            wl_pointer::Event::Axis {
                time,
                axis: WEnum::Value(wl_pointer::Axis::VerticalScroll),
                value,
            } => ClientEvent::VerticalAxis { time, value },
            wl_pointer::Event::AxisStop {
                time,
                axis: WEnum::Value(wl_pointer::Axis::VerticalScroll),
            } => ClientEvent::VerticalStop(time),
            wl_pointer::Event::Axis {
                time,
                axis: WEnum::Value(wl_pointer::Axis::HorizontalScroll),
                value,
            } => ClientEvent::HorizontalAxis { time, value },
            wl_pointer::Event::AxisStop {
                time,
                axis: WEnum::Value(wl_pointer::Axis::HorizontalScroll),
            } => ClientEvent::HorizontalStop(time),
            wl_pointer::Event::AxisSource {
                axis_source: WEnum::Value(source),
            } => ClientEvent::AxisSource(source),
            wl_pointer::Event::AxisRelativeDirection {
                axis: WEnum::Value(axis),
                direction: WEnum::Value(direction),
            } => ClientEvent::AxisRelativeDirection { axis, direction },
            wl_pointer::Event::AxisValue120 {
                axis: WEnum::Value(axis),
                value120,
            } => ClientEvent::AxisValue120 { axis, value120 },
            wl_pointer::Event::Frame if std::mem::take(&mut window.seat.axis) => {
                ClientEvent::AxisFrame
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => ClientEvent::Motion {
                x: surface_x,
                y: surface_y,
            },
            _ => return,
        };
        if matches!(
            event,
            ClientEvent::HorizontalAxis { .. }
                | ClientEvent::VerticalAxis { .. }
                | ClientEvent::HorizontalStop(_)
                | ClientEvent::VerticalStop(_)
                | ClientEvent::AxisRelativeDirection { .. }
                | ClientEvent::AxisValue120 { .. }
                | ClientEvent::AxisSource(_)
        ) {
            window.seat.axis = true;
        }
        window.events.push(event);
    }
}

pub(super) fn keymap(fd: OwnedFd, size: u32) -> io::Result<String> {
    // A sealed mapping can share its file offset with several keyboards.
    let mut bytes = vec![0; size as usize];
    File::from(fd).read_exact_at(&mut bytes, 0)?;
    if bytes.last() == Some(&0) {
        bytes.pop();
    }
    String::from_utf8(bytes).map_err(io::Error::other)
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
        let event = match event {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                fd,
                size,
            } => {
                window.seat.keymap = Some(keymap(fd, size).expect("valid XKB keymap fd"));
                ClientEvent::Keymap
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => {
                ClientEvent::RepeatInfo { rate, delay }
            }
            wl_keyboard::Event::Modifiers {
                serial,
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
            } => ClientEvent::Modifiers {
                serial,
                depressed: mods_depressed,
                latched: mods_latched,
                locked: mods_locked,
                group,
            },
            wl_keyboard::Event::Enter { surface, keys, .. } => {
                let (keys, rest) = keys.as_chunks::<4>();
                assert!(rest.is_empty(), "malformed wl_keyboard.enter array");
                window.events.extend(
                    keys.iter()
                        .map(|key| ClientEvent::EnterKey(u32::from_ne_bytes(*key))),
                );
                window.seat.focus = surface.data::<Surface>().copied();
                ClientEvent::KeyboardFocus(true)
            }
            wl_keyboard::Event::Leave { .. } => {
                window.seat.focus = None;
                ClientEvent::KeyboardFocus(false)
            }
            wl_keyboard::Event::Key {
                serial,
                time,
                key,
                state: WEnum::Value(state),
            } => ClientEvent::Key {
                serial,
                time,
                key,
                pressed: state == wl_keyboard::KeyState::Pressed,
            },
            _ => return,
        };
        window.events.push(event);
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

impl Dispatch<zwp_confined_pointer_v1::ZwpConfinedPointerV1, ()> for Window {
    fn event(
        window: &mut Self,
        _: &zwp_confined_pointer_v1::ZwpConfinedPointerV1,
        event: zwp_confined_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        window.events.push(match event {
            zwp_confined_pointer_v1::Event::Confined => ClientEvent::Confined(true),
            zwp_confined_pointer_v1::Event::Unconfined => ClientEvent::Confined(false),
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
