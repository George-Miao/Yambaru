use smithay::backend::input::{ButtonState, KeyState};
use smithay::desktop::Window;
use smithay::input::keyboard::{KeyboardTarget, ModifiersState};
use smithay::input::pointer::{
    ButtonEvent, CursorImageStatus, MotionEvent, PointerHandle, RelativeMotionEvent,
};
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Serial};
use smithay::wayland::pointer_constraints::{
    PointerConstraint, PointerConstraintsHandler, with_pointer_constraint,
};
use smithay::wayland::selection::SelectionHandler;
use smithay::wayland::selection::data_device::{
    DataDeviceHandler, DataDeviceState, ServerDndGrabHandler, set_data_device_focus,
};
use smithay::{delegate_pointer_constraints, delegate_relative_pointer, delegate_seat};

use super::State;

type Position = Point<f64, Logical>;
type Hit = (WlSurface, Position);

/// A matching release is part of the same click, not a fresh grab authority.
pub(super) struct Trigger {
    owner: ObjectId,
    button: Option<u32>,
    press: Serial,
    release: Option<Serial>,
}

impl Trigger {
    pub fn permits(&self, root: &WlSurface, serial: Serial) -> bool {
        (serial == self.press || self.release == Some(serial))
            && self.owner.same_client_as(&root.id())
    }
}

impl State {
    pub(super) const KEY_F12: u32 = 88;

    pub(super) fn focus(&mut self, window: Option<&Window>) {
        let window = window.filter(|_| self.keyboard_active);
        if let Some(window) = window {
            self.space.raise_element(window, true);
        } else {
            for window in self.space.elements() {
                window.set_activated(false);
            }
        }
        let surface = window
            .and_then(Window::toplevel)
            .map(|top| top.wl_surface().clone());
        self.keyboard
            .clone()
            .set_focus(self, surface, SERIAL_COUNTER.next_serial());
        for top in self.space.elements().filter_map(Window::toplevel) {
            top.send_pending_configure();
        }
        self.dirty = true;
    }

    pub(super) fn key(&mut self, code: u32, down: bool, time: u32) {
        if code == Self::KEY_F12 {
            if down && !self.binding_down {
                (self.binding)();
            }
            self.binding_down = down;
            return;
        }
        let Some(key) = code.checked_add(8) else {
            return;
        };
        let state = if down {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        let serial = SERIAL_COUNTER.next_serial();
        if down {
            self.trigger = self.keyboard.current_focus().map(|surface| Trigger {
                owner: surface.id(),
                button: None,
                press: serial,
                release: None,
            });
        }
        let keyboard = self.keyboard.clone();
        let (_, changed) = keyboard.input_intercept(self, key.into(), state, |_, _, _| ());
        // The nested host follows keys with authoritative modifier masks.
        keyboard.input_forward(
            self,
            key.into(),
            state,
            serial,
            time,
            changed && self.host_modifiers.is_none(),
        );
    }

    pub(super) fn cancel_input(&mut self) {
        self.pointer_inside = false;
        let time = self.time();
        while let Some(&(button, _)) = self.transfer.presses.last() {
            self.cancel_button(button, time);
        }
        self.dismiss_popup();
        self.leave_pointer();
        for key in self.keyboard.pressed_keys() {
            self.key(key.raw() - 8, false, time);
        }
        self.binding_down = false;
        self.trigger = None;
        self.focus(None);
    }

    pub(super) fn cancel_button(&mut self, code: u32, time: u32) {
        if self.transfer.presses.iter().any(|&(held, _)| held == code) {
            self.cancel_transfer(time);
            self.trigger = None;
            self.button(code, false, time);
        }
    }

    pub(super) fn button(&mut self, code: u32, down: bool, time: u32) {
        let pointer = self.pointer.clone();
        let serial = SERIAL_COUNTER.next_serial();
        let held = self
            .transfer
            .presses
            .iter()
            .position(|&(key, _)| key == code);
        match (down, held) {
            (true, None) => {
                // An implicit grab can also start over empty space or over a
                // client without a wl_pointer. Neither received this serial.
                let focus = pointer.current_focus();
                if self.transfer.presses.is_empty() {
                    self.transfer.hover.clone_from(&focus);
                }
                let delivered = focus
                    .and_then(|surface| surface.client())
                    .is_some_and(|client| pointer.client_pointers(&client).next().is_some());
                self.transfer
                    .presses
                    .push((code, delivered.then_some(serial)));
            }
            (false, Some(index)) => {
                self.transfer.presses.swap_remove(index);
                if self.transfer.presses.is_empty() {
                    self.transfer.hover = None;
                }
            }
            _ => return,
        }
        if down && !pointer.is_grabbed() && !self.keyboard.is_grabbed() {
            let window = self.window_at(pointer.current_location());
            self.focus(window.as_ref());
            if code == 0x110
                && self.keyboard.modifier_state().logo
                && let Some(window) = window
            {
                self.mod_move(window, code, serial);
            }
        }
        let target = pointer.current_focus();
        if down {
            self.trigger = target.map(|surface| Trigger {
                owner: surface.id(),
                button: Some(code),
                press: serial,
                release: None,
            });
        } else if let (Some(trigger), Some(target)) = (&mut self.trigger, target)
            && trigger.button == Some(code)
            && trigger.release.is_none()
            && trigger.owner.same_client_as(&target.id())
        {
            trigger.release = Some(serial);
        }
        pointer.button(
            self,
            &ButtonEvent {
                button: code,
                state: if down {
                    ButtonState::Pressed
                } else {
                    ButtonState::Released
                },
                time,
                serial,
            },
        );
        pointer.frame(self);
        if !down && !pointer.is_grabbed() {
            self.refocus();
        }
    }

    fn hit(&self, location: Position) -> Option<Hit> {
        let layer = self.layer_at(location)?;
        Some((layer.surface.clone(), layer.bounds.loc.to_f64()))
    }

    fn clamp(&self, location: Position) -> Position {
        // Unequal modes and unplugged heads leave gaps in the desktop.
        // Project onto the closest actual output, not their bounding box.
        let mut nearest = location;
        let mut distance = f64::INFINITY;
        for head in self.space.outputs() {
            let bounds = self.space.output_geometry(head).unwrap().to_f64();
            if bounds.contains(location) {
                return location;
            }
            let end = bounds.loc + bounds.size.to_point();
            let x = location.x.clamp(bounds.loc.x, end.x.next_down());
            let y = location.y.clamp(bounds.loc.y, end.y.next_down());
            let d = (x - location.x).powi(2) + (y - location.y).powi(2);
            if d < distance {
                distance = d;
                nearest = (x, y).into();
            }
        }
        nearest
    }

    pub(super) fn refocus(&mut self) {
        if !self.pointer_inside {
            return;
        }
        let old = self.pointer.current_location();
        let location = self.clamp(old);
        let hit = self.hit(location);
        let previous = if self.transfer.presses.is_empty() {
            self.pointer.current_focus()
        } else {
            self.transfer.hover.clone()
        };
        if old != location
            || self.pointer_origin != hit.as_ref().map(|(_, origin)| *origin)
            || previous.as_ref() != hit.as_ref().map(|(surface, _)| surface)
        {
            self.move_pointer(location, hit, self.time());
        } else {
            self.activate_constraint();
        }
    }

    pub(super) fn leave_pointer(&mut self) {
        self.pointer_inside = false;
        self.move_pointer(self.pointer.current_location(), None, self.time());
    }

    fn move_pointer(&mut self, location: Position, hit: Option<Hit>, time: u32) {
        self.pointer_origin = hit.as_ref().map(|(_, origin)| *origin);
        if !self.transfer.presses.is_empty() {
            self.transfer.hover = hit.as_ref().map(|(surface, _)| surface.clone());
        }
        let pointer = self.pointer.clone();
        pointer.motion(
            self,
            hit,
            &MotionEvent {
                location,
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
        pointer.frame(self);
        self.activate_constraint();
        self.dirty = true;
    }

    pub(super) fn motion(&mut self, location: Position, time: u32) {
        self.pointer_inside = true;
        let mut location = self.clamp(location);
        let mut hit = self.hit(location);
        if let Some(surface) = self.pointer.current_focus() {
            let locked = with_pointer_constraint(&surface, &self.pointer, |constraint| {
                constraint
                    .filter(|c| c.is_active())
                    .map(|c| matches!(*c, PointerConstraint::Locked(_)))
            });
            match locked {
                Some(true) => return,
                Some(false) => {
                    let Some(layer) = self
                        .layer_at(self.pointer.current_location())
                        .filter(|layer| layer.surface == surface)
                    else {
                        return;
                    };
                    let origin = layer.bounds.loc.to_f64();
                    let size = layer.bounds.size;
                    let local = location - origin;
                    if local.x < 0.0
                        || local.y < 0.0
                        || local.x >= f64::from(size.w)
                        || local.y >= f64::from(size.h)
                    {
                        let edge = Position::from((
                            local.x.clamp(0.0, f64::from(size.w - 1)),
                            local.y.clamp(0.0, f64::from(size.h - 1)),
                        ));
                        location = origin + edge;
                        hit = self.hit(location);
                    }
                    if hit.as_ref().is_none_or(|(target, _)| *target != surface)
                        || with_pointer_constraint(&surface, &self.pointer, |constraint| {
                            constraint.is_some_and(|c| {
                                c.region().is_some_and(|r| {
                                    !r.contains((location - origin).to_i32_floor())
                                })
                            })
                        })
                    {
                        return;
                    }
                }
                None => {}
            }
        }
        self.move_pointer(location, hit, time);
    }

    pub(super) fn relative(&mut self, delta: (f64, f64), raw: (f64, f64), utime: u64) {
        let pointer = self.pointer.clone();
        let start = pointer.current_location();
        let delta = Position::from(delta);
        // Deliver the original event to the current focus before clipping or
        // crossing a surface boundary. A lock suppresses only absolute motion.
        pointer.relative_motion(
            self,
            self.hit(start),
            &RelativeMotionEvent {
                delta,
                delta_unaccel: raw.into(),
                utime,
            },
        );
        self.motion(start + delta, (utime / 1000) as u32);
    }

    fn activate_constraint(&self) {
        let location = self.pointer.current_location();
        let Some((surface, origin)) = self.hit(location) else {
            return;
        };
        if self.pointer.current_focus().as_ref() != Some(&surface) {
            return;
        }
        with_pointer_constraint(&surface, &self.pointer, |constraint| {
            if let Some(constraint) = constraint
                && !constraint.is_active()
                && constraint
                    .region()
                    .is_none_or(|region| region.contains((location - origin).to_i32_floor()))
            {
                constraint.activate();
            }
        });
    }

    pub(super) fn visible_cursor(&self) -> &CursorImageStatus {
        let locked = self.pointer.current_focus().is_some_and(|surface| {
            with_pointer_constraint(&surface, &self.pointer, |constraint| {
                constraint
                    .is_some_and(|c| c.is_active() && matches!(*c, PointerConstraint::Locked(_)))
            })
        });
        if !self.pointer_inside || locked {
            &CursorImageStatus::Hidden
        } else {
            &self.cursor
        }
    }
}

impl PointerConstraintsHandler for State {
    fn new_constraint(&mut self, _: &WlSurface, _: &PointerHandle<Self>) {
        self.activate_constraint();
        self.dirty = true;
    }

    // Cursor position hints are advisory. Keep the real seat position on
    // unlock.
    fn cursor_position_hint(&mut self, _: &WlSurface, _: &PointerHandle<Self>, _: Position) {}
}

impl SeatHandler for State {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seats
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        set_data_device_focus(&self.display, seat, focused.and_then(Resource::client));
        if let (Some(focus), Some(serialized)) = (focused, self.host_modifiers) {
            let modifiers = ModifiersState {
                serialized,
                ..Default::default()
            };
            focus.modifiers(seat, self, modifiers, SERIAL_COUNTER.next_serial());
        }
    }

    fn cursor_image(&mut self, _: &Seat<Self>, image: CursorImageStatus) {
        self.cursor = image;
        self.dirty = true;
    }
}

impl SelectionHandler for State {
    type SelectionUserData = ();
}

impl DataDeviceHandler for State {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.clipboard
    }
}

impl ServerDndGrabHandler for State {}

delegate_seat!(State);
delegate_relative_pointer!(State);
delegate_pointer_constraints!(State);
