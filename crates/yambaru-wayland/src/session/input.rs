use std::rc::Rc;
use std::time::Instant;

pub(super) use keys::Keys;
use smithay::backend::input::ButtonState;
use smithay::desktop::Window;
use smithay::input::keyboard::{KeyboardTarget, ModifiersState};
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, CursorImageStatus, MotionEvent, PointerHandle, RelativeMotionEvent,
};
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Serial};
use smithay::wayland::pointer_constraints::{
    PointerConstraint, PointerConstraintsHandler, with_pointer_constraint,
};
use smithay::{delegate_pointer_constraints, delegate_relative_pointer, delegate_seat};
use yambaru_core::control::Click;

use super::State;
use super::layer::{Band, Surface};
use crate::native::{FingerScroll, Owner};

mod inhibit;
mod keys;
mod release;
mod shortcuts;
mod touch;

pub(super) use touch::Contacts;

type Position = Point<f64, Logical>;
type Hit = (WlSurface, Position);

#[derive(Default)]
pub(super) struct Scroll {
    pub(super) streams: FingerScroll<Option<Owner>>,
    // Smithay assigns a fresh serial even on a return to the same surface.
    entered: Option<Serial>,
}

/// A matching release is part of the same click, not a fresh grab authority.
pub(super) struct Trigger {
    owner: ObjectId,
    layer: Option<Rc<Surface>>,
    button: Option<u32>,
    press: Serial,
    release: Option<Serial>,
}

impl Trigger {
    pub fn permits(&self, root: &WlSurface, serial: Serial) -> bool {
        self.layer.is_none()
            && (serial == self.press || self.release == Some(serial))
            && self.owner.same_client_as(&root.id())
    }

    pub(super) fn layer_root(&self) -> Option<&WlSurface> {
        self.layer.as_ref().map(|item| &item.root)
    }

    pub(super) fn permits_layer(&self, state: &State, root: &WlSurface, serial: Serial) -> bool {
        (serial == self.press || self.release == Some(serial))
            && self
                .layer
                .as_ref()
                .is_some_and(|item| item.root == *root && item.current(state))
    }
}

impl State {
    pub(super) fn focus(&mut self, window: Option<&Window>) {
        if self.locked()
            || self.layer_focused()
            || (self.workspaces.is_some() && self.defer_workspace_focus(window))
        {
            return;
        }
        if let Some(window) = window.filter(|_| self.keyboard_active) {
            self.space.raise_element(window, true);
            self.apply_window_focus(Some(window));
        } else {
            self.withdraw_window_focus();
        }
    }

    // A presentation may retire the prior owner before its replacement is
    // ready. Leave the seat without changing the pending focus request.
    pub(super) fn withdraw_window_focus(&mut self) {
        for window in self.space.elements() {
            window.set_activated(false);
        }
        self.apply_window_focus(None);
    }

    fn apply_window_focus(&mut self, window: Option<&Window>) {
        let surface = window
            .and_then(Window::toplevel)
            .map(|top| top.wl_surface().clone());
        self.keyboard
            .clone()
            .set_focus(self, surface, SERIAL_COUNTER.next_serial());
        self.sync_seat();
        // Workspace feedback tracks the exact serial and must send the
        // activation change together with the owner's size.
        if self.workspaces.is_some() {
            self.workspace_focused();
        } else {
            for top in self.space.elements().filter_map(Window::toplevel) {
                top.send_pending_configure();
            }
        }
        self.dirty = true;
    }

    pub(super) fn cancel_input(&mut self) {
        self.cancel_touches();
        if self.locked() {
            self.detach_keyboard();
            // Ending a grab would otherwise apply its deferred transfer.
            if let Some(control) = self.control_mut()
                && control.pending().is_some()
                && let Some(anchor) = control.grab().and_then(|grab| grab.target())
            {
                control.keyboard(anchor);
            }
        } else {
            self.clear_layer_input();
            self.cancel_keys();
        }
        self.pointer_inside = false;
        self.invalidate_activation();
        self.cancel_drag();
        self.finish_scroll(self.time());
        if self.locked() {
            // Drain the physical streams until their stops or a source reset.
            self.scroll.streams.retire_navigation();
        } else {
            self.scroll = Scroll::default();
        }
        self.reset_navigation_input();
        if let Some(control) = self.control_mut() {
            control.clear_consumed();
        }
        let time = self.time();
        while let Some(&(button, _)) = self.transfer.presses.last() {
            self.cancel_button(button, time);
        }
        // Clear Smithay's pending hit before an ungrab can restore it.
        self.leave_pointer();
        self.dismiss_popup();
        self.trigger = None;
        self.focus(None);
    }

    pub(super) fn cancel_button(&mut self, code: u32, time: u32) {
        self.picker_release(code, true);
        self.clear_resize_click();
        self.drag_release(code, None);
        if self.transfer.presses.iter().any(|&(held, _)| held == code) {
            self.cancel_transfer(time);
            self.trigger = None;
        }
        self.button(0, code, false, time);
    }

    pub(super) fn button(&mut self, device: u64, code: u32, down: bool, time: u32) {
        if down && self.locked() {
            return;
        }
        let held = self
            .transfer
            .presses
            .iter()
            .position(|&(key, _)| key == code);
        if down {
            let press = self.button_press(code, device, time);
            if held.is_some() {
                return;
            }
            self.suppress_shortcuts();
            if self.picker_press(code)
                || self.navigation_press(code)
                || self.layer_press(code)
                || (self.pressed_layer().is_none() && self.workspace_press(&press))
            {
                return;
            }
        } else if self
            .control_mut()
            .is_some_and(|control| control.release(code) == Click::Consume)
        {
            self.picker_release(code, false);
            self.drag_release(code, Some(device));
            return;
        } else if held.is_none() {
            return;
        }
        let pointer = self.pointer.clone();
        let serial = SERIAL_COUNTER.next_serial();
        match held {
            None => {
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
            Some(index) => {
                self.transfer.presses.swap_remove(index);
                if self.transfer.presses.is_empty() {
                    self.transfer.hover = None;
                    self.release_layer();
                }
            }
        }
        if down
            && self.pressed_layer().is_none()
            && !pointer.is_grabbed()
            && !self.keyboard.is_grabbed()
        {
            if self.transfer.grab.is_some() {
                self.capture_click(code, serial);
            } else {
                let window = self.window_at(pointer.current_location());
                self.focus(window.as_ref());
                if code == 0x110
                    && self.keyboard.modifier_state().logo
                    && let Some(window) = window
                {
                    self.mod_move(window, code, serial);
                }
            }
        }
        let target = pointer.current_focus();
        if down {
            let layer = self.pressed_layer().cloned();
            self.trigger = target
                .filter(|_| {
                    layer.is_none() || self.transfer.presses.contains(&(code, Some(serial)))
                })
                .map(|surface| Trigger {
                    owner: surface.id(),
                    layer,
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
        let first_delivered = down && self.transfer.presses.as_slice() == [(code, Some(serial))];
        if first_delivered {
            self.arm_layer_click(serial);
        }
        // A real pointer resource, its delivered press, and the current
        // controlling keyboard root must all belong to the same hit.
        if first_delivered
            && self.workspaces.is_some()
            && self.implicit_surface().is_some()
            && let Some(root) = self.keyboard.current_focus()
            && let Some(layer) = self.layer_at(pointer.current_location())
            && pointer.current_focus().as_ref() == Some(&layer.surface)
            && layer
                .window
                .toplevel()
                .is_some_and(|top| top.wl_surface() == &root)
            && layer.surface.id().same_client_as(&root.id())
        {
            self.activation_press(&root, serial);
        }
        self.sync_grab();
        if !down && !pointer.is_grabbed() {
            if !self.pointer_inside && self.control().is_some() {
                self.leave_pointer();
            } else {
                self.refocus();
            }
        }
    }

    fn pointer_hit(&self, location: Position) -> Option<Hit> {
        if self.drag_active() || self.picker_blocks() {
            return None;
        }
        self.layer_hit(Band::Above, location)
            .or_else(|| {
                let layer = self.pointer_layer(location)?;
                let origin = if layer.projection.is_some() {
                    location - layer.local(location)
                } else {
                    layer.bounds.loc.to_f64()
                };
                Some((layer.surface.clone(), origin))
            })
            .or_else(|| {
                self.layer_hit(Band::Below, location)
                    .filter(|_| self.workspace_target_at(location).is_none())
            })
            .filter(|(surface, _)| self.menu_target(surface))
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
        if !self.pointer_inside || self.locked() {
            return;
        }
        let old = self.pointer.current_location();
        let location = self.clamp(old);
        let hit = self.pointer_hit(location);
        // A fit change must not send absolute motion while a lock is active.
        // A real focus change still leaves the surface, deactivating the lock.
        if self.control().is_some()
            && hit.as_ref().is_some_and(|(surface, _)| {
                self.pointer.current_focus().as_ref() == Some(surface)
                    && self.pointer_locked(surface)
            })
        {
            return;
        }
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
        self.cancel_corner();
        self.pointer_inside = false;
        self.cancel_picker();
        self.cancel_drag();
        if self.transfer.grab.is_some() && self.implicit_surface().is_some() {
            return;
        }
        self.move_pointer(self.pointer.current_location(), None, self.time());
    }

    pub(super) fn finish_scroll(&mut self, time: u32) {
        let Some(entered) = self.scroll.entered.take() else {
            return;
        };
        if let Some(frame) = self.scroll.streams.retire_client(time)
            && self.pointer.last_enter() == Some(entered)
        {
            let pointer = self.pointer.clone();
            pointer.axis(self, frame);
            pointer.frame(self);
        }
    }

    pub(super) fn finger_route(
        &mut self,
        device: u64,
        frame: &AxisFrame,
        mut route: Option<Owner>,
    ) -> Option<Owner> {
        // Grabs may change focus inside Smithay, outside move_pointer.
        // Never send their old stop (including device cancellation) to a
        // later enter, or adopt a stream that began without a bound pointer.
        let entered = self.pointer.last_enter();
        if self.scroll.entered.is_some() && self.scroll.entered != entered {
            self.finish_scroll(frame.time);
        }
        if frame.axis == (0., 0.)
            || (route == Some(Owner::Client)
                && (entered.is_none()
                    || self.transfer_active()
                    || !self
                        .pointer
                        .current_focus()
                        .and_then(|surface| surface.client())
                        .is_some_and(|client| {
                            self.pointer.client_pointers(&client).next().is_some()
                        })))
        {
            route = None;
        }
        let owner = self.scroll.streams.update(device, frame, route);
        if owner == Some(Owner::Client) {
            self.scroll.entered = entered.filter(|_| self.scroll.streams.client_active());
        }
        owner
    }

    // Both ordinary and projected clicks retain the pressed surface.
    // A popup grab, in contrast, follows motion within its client.
    fn button_focus(&self) -> bool {
        self.pointer.with_grab(|_, grab| {
            let start = grab.start_data();
            start.button != 0 && start.focus.is_some()
        }) == Some(true)
    }

    fn move_pointer(&mut self, location: Position, hit: Option<Hit>, time: u32) {
        if self.scroll.entered.is_some()
            && !self.button_focus()
            && self.pointer.current_focus().as_ref() != hit.as_ref().map(|(surface, _)| surface)
        {
            self.finish_scroll(time);
        }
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
        if self.locked() {
            return;
        }
        self.pointer_inside = true;
        let mut location = self.clamp(location);
        let mut hit = self.pointer_hit(location);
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
                    let size = layer.bounds.size;
                    let local = layer.local(location);
                    if local.x < 0.0
                        || local.y < 0.0
                        || local.x >= f64::from(size.w)
                        || local.y >= f64::from(size.h)
                    {
                        let edge = Position::from((
                            local.x.clamp(0.0, f64::from(size.w - 1)),
                            local.y.clamp(0.0, f64::from(size.h - 1)),
                        ));
                        location = layer.global(edge);
                        hit = self.pointer_hit(location);
                    }
                    if self
                        .layer_at(location)
                        .is_none_or(|layer| layer.surface != surface)
                        || with_pointer_constraint(&surface, &self.pointer, |constraint| {
                            constraint.is_some_and(|c| {
                                c.region().is_some_and(|r| {
                                    !r.contains(layer.local(location).to_i32_floor())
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
        self.click_motion(location.x, location.y);
        let before = self.pointer_corner();
        self.move_pointer(location, hit, time);
        self.corner_motion(before);
        self.picker_motion();
        if self.drag_active() {
            self.update_drag(Instant::now());
        }
    }

    pub(super) fn relative(&mut self, delta: (f64, f64), raw: (f64, f64), utime: u64) {
        if self.locked() {
            return;
        }
        let pointer = self.pointer.clone();
        let start = pointer.current_location();
        let delta = Position::from(delta);
        // Deliver the original event to the current focus before clipping or
        // crossing a surface boundary. A lock suppresses only absolute motion.
        if (!self.drag_active() && !self.navigation_blocked()) || self.grabbed() {
            pointer.relative_motion(
                self,
                self.pointer_hit(start),
                &RelativeMotionEvent {
                    delta,
                    delta_unaccel: raw.into(),
                    utime,
                },
            );
        }
        self.motion(start + delta, (utime / 1000) as u32);
    }

    fn activate_constraint(&mut self) {
        if self.locked() || self.navigation_blocked() {
            return;
        }
        let location = self.pointer.current_location();
        let Some(layer) = self.layer_at(location) else {
            return;
        };
        if self.pointer.current_focus().as_ref() != Some(&layer.surface) {
            return;
        }
        let activated = with_pointer_constraint(&layer.surface, &self.pointer, |constraint| {
            if let Some(constraint) = constraint
                && !constraint.is_active()
                && constraint
                    .region()
                    .is_none_or(|region| region.contains(layer.local(location).to_i32_floor()))
            {
                constraint.activate();
                return true;
            }
            false
        });
        if activated {
            self.suppress_shortcuts();
        }
    }

    pub(super) fn pointer_constrained(&self) -> bool {
        self.pointer.current_focus().is_some_and(|surface| {
            with_pointer_constraint(&surface, &self.pointer, |constraint| {
                constraint.is_some_and(|c| c.is_active())
            })
        })
    }

    fn pointer_locked(&self, surface: &WlSurface) -> bool {
        with_pointer_constraint(surface, &self.pointer, |constraint| {
            constraint.is_some_and(|c| c.is_active() && matches!(*c, PointerConstraint::Locked(_)))
        })
    }

    pub(super) fn visible_cursor(&self) -> &CursorImageStatus {
        let locked = self
            .pointer
            .current_focus()
            .is_some_and(|surface| self.pointer_locked(&surface));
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
        self.keys.releases.clear();
        self.keys.inhibition = inhibit::Inhibition::None;
        self.invalidate_activation();
        self.selection_focus(focused);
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

delegate_seat!(State);
delegate_relative_pointer!(State);
delegate_pointer_constraints!(State);
