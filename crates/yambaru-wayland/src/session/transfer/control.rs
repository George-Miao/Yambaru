//! Keep one policy grab across an implicit press, its promotion to a drag or
//! popup, and any remaining buttons. Smithay still owns the actual seat grab.

use smithay::input::pointer::{Focus, GrabStartData};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, Serial};
use yambaru_core::control::{Click, Grab, GrabId, Role, Target, Transfer};

use super::{Action, Capture, State};
use crate::session::scene::Layer;
use crate::session::workspaces::ButtonPress;

impl State {
    pub(in super::super) fn take_control(&mut self, target: Target) -> Transfer {
        self.sync_grab();
        let Some(control) = self.control_mut() else {
            return Transfer::Rejected;
        };
        let result = control.keyboard(target);
        // During a grab, requesting the anchor only withdraws a deferred
        // transfer. A shell drag can start on a non-keyboard owner.
        if result == Transfer::Applied && control.grab().is_none() {
            self.promote(target);
        }
        result
    }

    fn promote(&mut self, target: Target) {
        self.trigger = None;
        self.control_changed(target);
        // A new owner can have the same surface ID but a different transform.
        // Revoke the old pointer focus before another input can reach it.
        self.refocus();
    }

    // This runs before issuing a serial or touching the seat's pressed set.
    // Always test the physical hit, even while a grab redirects motion.
    pub(in super::super) fn workspace_press(&mut self, press: &ButtonPress) -> bool {
        let code = press.code;
        let Some(control) = self.control() else {
            return false;
        };
        if control.consumed(code) {
            return true;
        }
        self.sync_grab();
        self.refocus();
        let free = !self.grabbed() && !self.keyboard.is_grabbed();
        // An outside dismissal must not restore a blocked popup parent or
        // send either edge of this click to the newly revealed surface.
        if self.dismiss_blocked_popup(self.pointer.current_focus().as_ref())
            || (free && self.pointer_inside && self.blocked_hit(self.pointer.current_location()))
        {
            self.control_mut().unwrap().consume(code);
            self.trigger = None;
            return true;
        }
        if self.drag_press(press) {
            return true;
        }
        let target = self
            .pointer_inside
            .then(|| self.workspace_target_at(self.pointer.current_location()))
            .flatten();
        let control = self.control_mut().unwrap();
        let Some(target) = target else {
            // Background and letterbox bars grant no serial. In particular,
            // do not let Smithay create an implicit grab with no target.
            if !free {
                return false;
            }
            control.consume(code);
            self.trigger = None;
            if self.pointer_inside && !self.withdrawn_tile_hit() {
                self.focus(None);
            }
            return true;
        };
        match control.press(target, code) {
            Click::Consume => {
                self.trigger = None;
                if self.transfer.grab.is_none() {
                    self.promote(target);
                }
                true
            }
            Click::Reject => {
                control.consume(code);
                self.trigger = None;
                true
            }
            Click::Forward => {
                if free {
                    self.press_workspace(target, self.pointer.current_location());
                    self.transfer.grab = self
                        .control_mut()
                        .unwrap()
                        .begin_grab(target, Grab::Pointer);
                }
                false
            }
        }
    }

    pub(in super::super) fn sync_grab(&mut self) {
        if self.control().is_none() {
            return;
        }
        if self
            .popup_grab
            .as_ref()
            .is_some_and(|grab| !grab.has_ended())
        {
            if self.transfer.grab.is_none()
                && let Some(target) = self.focused_target()
            {
                self.transfer.grab = self.control_mut().unwrap().begin_grab(target, Grab::Modal);
            }
            return;
        }
        if self.grabbed() {
            return;
        }
        if let Some(id) = self.transfer.grab.take() {
            self.end_workspace_grab(id);
        }
    }

    pub(in super::super) fn end_workspace_grab(&mut self, id: GrabId) {
        let control = self.control_mut().unwrap();
        let pending = control.pending();
        if control.end_grab(id) == Some(Transfer::Applied)
            && let Some(target) = pending
        {
            self.promote(target);
        }
    }

    pub(in super::super) fn lost_grab(&mut self, id: GrabId) {
        self.drag_revoked(id);
        if self.transfer.grab != Some(id) {
            return;
        }
        self.transfer.grab = None;
        self.trigger = None;
        if !self.transfer.presses.is_empty() {
            self.disarm(self.time());
        }
        self.dismiss_popup();
    }

    // Smithay ClickGrab freezes a translation at the press. A fit, in contrast,
    // scales motion and can change between consecutive presentations. Capture
    // the surface, not its projected origin; recompute that on every motion.
    pub(in super::super) fn capture_click(&mut self, button: u32, serial: Serial) {
        let pointer = self.pointer.clone();
        let start = GrabStartData {
            focus: pointer.current_focus().zip(self.pointer_origin),
            location: pointer.current_location(),
            button,
        };
        pointer.set_grab(
            self,
            Capture {
                start,
                action: Action::Click,
            },
            serial,
            Focus::Keep,
        );
    }

    pub(in super::super) fn implicit_surface(&self) -> Option<WlSurface> {
        self.pointer.with_grab(|_, grab| {
            let capture = grab.downcast_ref::<Capture>()?;
            if !matches!(capture.action, Action::Click) {
                return None;
            }
            Some(capture.start.focus.as_ref()?.0.clone())
        })?
    }

    pub(in super::super) fn pointer_layer(&self, location: Point<f64, Logical>) -> Option<&Layer> {
        if let Some(id) = self.transfer.grab
            && let Some(surface) = self.implicit_surface()
        {
            let target = id.target()?;
            if self.control()?.role(target) != Some(Role::Owner) {
                return None;
            }
            return self.layers.iter().find(|layer| {
                layer.surface == surface
                    && layer.permits_input(self)
                    && layer.current(self)
                    && layer.projection.is_some_and(|view| view.target == target)
            });
        }
        self.layer_at(location)
    }
}
