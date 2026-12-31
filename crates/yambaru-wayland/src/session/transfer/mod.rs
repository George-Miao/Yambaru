//! A seat has one implicit pointer grab. Only its live initiating press may
//! promote it to a window operation or a client data-device drag.

use device::Drag;
use smithay::desktop::Window;
use smithay::input::Seat;
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, ClickGrab, Focus, GestureHoldBeginEvent, GestureHoldEndEvent,
    GesturePinchBeginEvent, GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent,
    GestureSwipeEndEvent, GestureSwipeUpdateEvent, GrabStartData, MotionEvent, PointerGrab,
    PointerInnerHandle, RelativeMotionEvent,
};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_seat::WlSeat;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, SERIAL_COUNTER, Serial};
use smithay::wayland::compositor::get_parent;
use smithay::wayland::shell::xdg::ToplevelSurface;
use window::Operation;
use yambaru_core::control::GrabId;

use super::{State, shell};

mod control;
mod device;
mod window;

#[cfg(test)]
mod transfers;

/// Current pointer routing, without identifying the client or its surfaces.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GrabOwner {
    Implicit,
    Popup,
    DataDevice,
    Window,
    Workspace,
    Draining,
}

#[derive(Default)]
pub(super) struct Transfer {
    pub presses: Vec<(u32, Option<Serial>)>,
    pub grab: Option<GrabId>,

    // Grabs redirect or clear wl_pointer focus. Cache the real hit separately
    // so presentation alone cannot synthesize motion or request another flip.
    pub hover: Option<WlSurface>,

    pub next_id: u64,
    drag: Option<Drag>,
}

fn belongs_to(surface: &WlSurface, root: &WlSurface) -> bool {
    let mut current = surface.clone();
    loop {
        if current == *root {
            return true;
        }
        if !current.is_alive() {
            return false;
        }
        let Some(parent) = get_parent(&current) else {
            return false;
        };
        current = parent;
    }
}

impl State {
    pub(super) fn grabbed(&self) -> bool {
        !self.transfer.presses.is_empty() || self.pointer.is_grabbed()
    }

    // Read live ownership. A modifier drag consumes the press in workspace
    // policy, while a data-device drag replaces an earlier implicit grab.
    pub(super) fn grab_owner(&self) -> Option<GrabOwner> {
        if self.drag_active() {
            return Some(GrabOwner::Workspace);
        }
        if self.dragging() {
            return Some(GrabOwner::DataDevice);
        }
        if self.layer_grabbed()
            || self
                .popup_grab
                .as_ref()
                .is_some_and(|grab| !grab.has_ended())
        {
            return Some(GrabOwner::Popup);
        }
        self.pointer
            .with_grab(|_, grab| {
                match grab
                    .downcast_ref::<Capture>()
                    .map(|capture| &capture.action)
                {
                    Some(Action::Window(_)) => GrabOwner::Window,
                    Some(Action::Drain) => GrabOwner::Draining,
                    Some(Action::Click) | None => GrabOwner::Implicit,
                }
            })
            .or_else(|| (!self.transfer.presses.is_empty()).then_some(GrabOwner::Draining))
    }

    pub(super) fn dragging(&self) -> bool {
        self.transfer.drag.is_some()
    }

    pub(super) fn transfer_active(&self) -> bool {
        self.dragging()
            || self.pointer.with_grab(|_, grab| {
                grab.downcast_ref::<Capture>()
                    .is_some_and(|capture| !matches!(capture.action, Action::Click))
            }) == Some(true)
    }

    fn initiator(&self, serial: Serial) -> Option<GrabStartData<Self>> {
        let start = self.pointer.with_grab(|active, grab| {
            let implicit = grab.is::<ClickGrab<Self>>()
                || grab
                    .downcast_ref::<Capture>()
                    .is_some_and(|capture| matches!(capture.action, Action::Click));
            (active == serial && implicit).then(|| grab.start_data().clone())
        })??;
        let (surface, _) = start.focus.as_ref()?;
        (self
            .transfer
            .presses
            .contains(&(start.button, Some(serial)))
            && surface.is_alive()
            && shell::mapped(surface)
            && self.pointer.current_focus().as_ref() == Some(surface)
            && self.layers.iter().any(|layer| {
                layer.surface == *surface
                    && layer.current(self)
                    && layer.projection.is_none_or(|view| {
                        self.transfer
                            .grab
                            .is_some_and(|id| id.target() == Some(view.target))
                    })
            }))
        .then_some(start)
    }

    pub(super) fn interactive(
        &mut self,
        top: ToplevelSurface,
        seat: WlSeat,
        serial: Serial,
        edge: Option<ResizeEdge>,
    ) {
        // Freeform Space geometry cannot override a solved workspace slot.
        if self.control().is_some()
            || Seat::<Self>::from_resource(&seat).as_ref() != Some(&self.seat)
            || self.keyboard.current_focus().as_ref() != Some(top.wl_surface())
        {
            return;
        }
        let Some(start) = self.initiator(serial) else {
            return;
        };
        let (origin, _) = start.focus.as_ref().expect("validated pointer focus");
        if let Some(layer) = self.layers.iter().find(|layer| layer.surface == *origin)
            && layer.window.toplevel() == Some(&top)
            && belongs_to(origin, top.wl_surface())
        {
            self.start_operation(layer.window.clone(), start, serial, edge);
        }
    }

    pub(super) fn mod_move(&mut self, window: Window, button: u32, serial: Serial) {
        let start = GrabStartData {
            focus: None,
            button,
            location: self.pointer.current_location(),
        };
        self.start_operation(window, start, serial, None);
    }

    fn start_operation(
        &mut self,
        window: Window,
        start: GrabStartData<Self>,
        serial: Serial,
        edge: Option<ResizeEdge>,
    ) {
        let Some(bounds) = self.window_bounds(&window) else {
            return;
        };
        self.trigger = None;
        self.clear_resize(&window);
        let operation = Operation {
            window,
            bounds,
            edge,
        };
        // The press and first motion may have arrived in one libinput frame,
        // before the application could possibly send its move request.
        operation.update(self, self.pointer.current_location() - start.location);
        self.pointer.clone().set_grab(
            self,
            Capture {
                start,
                action: Action::Window(operation),
            },
            serial,
            Focus::Clear,
        );
        self.dirty = true;
    }

    // A modifier move need not have a focused surface. The initial press
    // identifies its output even if the user has since crossed a seam.
    pub(super) fn retire_plain_capture(&mut self, id: usize) {
        if let Some(start) = self.pointer.grab_start_data()
            && self.space.output_under(start.location).any(|output| {
                self.heads
                    .iter()
                    .any(|head| head.id == id && head.output == *output)
            })
        {
            self.disarm(self.time());
        }
    }

    pub(super) fn cancel_transfer(&mut self, time: u32) {
        if self.transfer_active() {
            self.disarm(time);
        }
    }

    fn disarm(&mut self, time: u32) {
        let pointer = self.pointer.clone();
        let Some(mut start) = pointer.grab_start_data() else {
            return;
        };
        let serial = SERIAL_COUNTER.next_serial();
        if self.dragging() {
            // Smithay 0.7 tries to drop even on forced unset. Leaving the
            // destination first revokes its offer and makes unset cancel.
            self.leave_drag_target(time);
        }
        self.trigger = None;
        start.focus = None;
        // Drain the remaining physical releases without sending any to a new
        // focus. The normal seat button path still balances Smithay's state.
        pointer.set_grab(
            self,
            Capture {
                start,
                action: Action::Drain,
            },
            serial,
            Focus::Clear,
        );
    }

    fn leave_drag_target(&mut self, time: u32) {
        self.transfer.hover = None;
        self.pointer.clone().motion(
            self,
            None,
            &MotionEvent {
                location: self.pointer.current_location(),
                serial: SERIAL_COUNTER.next_serial(),
                time,
            },
        );
    }

    // A null buffer can remove the origin or destination without destroying
    // its role. Inspect the latched path, including synchronized ancestors.
    pub(super) fn check_press_mapping(&mut self) {
        self.revoke_press_if(|surface| {
            let mut current = surface.clone();
            loop {
                if !current.is_alive() || !shell::mapped(&current) {
                    return true;
                }
                let Some(parent) = get_parent(&current) else {
                    return false;
                };
                current = parent;
            }
        });
    }

    pub(super) fn retire_press(&mut self, surface: &WlSurface) {
        self.revoke_press_if(|origin| belongs_to(origin, surface));
    }

    fn revoke_press_if(&mut self, revoked: impl Fn(&WlSurface) -> bool) {
        self.revoke_absolute(&revoked);
        if self.transfer.presses.is_empty() {
            return;
        }
        let affected = self
            .transfer
            .drag
            .as_ref()
            .is_some_and(|drag| revoked(&drag.origin))
            || self.pointer.with_grab(|_, grab| {
                grab.start_data()
                    .focus
                    .as_ref()
                    .is_some_and(|(origin, _)| revoked(origin))
                    || grab.downcast_ref::<Capture>().is_some_and(|capture| {
                        matches!(&capture.action, Action::Window(op) if op.window
                                .toplevel()
                                .is_some_and(|top| revoked(top.wl_surface())))
                    })
            }) == Some(true);
        if affected {
            self.disarm(self.time());
        } else if self.dragging() && self.transfer.hover.as_ref().is_some_and(revoked) {
            self.leave_drag_target(self.time());
        }
    }
}

struct Capture {
    start: GrabStartData<State>,
    action: Action,
}

enum Action {
    Click,
    Window(Operation),
    Drain,
}

macro_rules! gestures {
    ($($method:ident: $event:ty),+ $(,)?) => {
        $(fn $method(&mut self, state: &mut State, handle: &mut PointerInnerHandle<'_, State>, event: &$event) {
            handle.$method(state, event);
        })+
    };
}

impl PointerGrab<State> for Capture {
    gestures! {
        gesture_swipe_begin: GestureSwipeBeginEvent,
        gesture_swipe_update: GestureSwipeUpdateEvent,
        gesture_swipe_end: GestureSwipeEndEvent,
        gesture_pinch_begin: GesturePinchBeginEvent,
        gesture_pinch_update: GesturePinchUpdateEvent,
        gesture_pinch_end: GesturePinchEndEvent,
        gesture_hold_begin: GestureHoldBeginEvent,
        gesture_hold_end: GestureHoldEndEvent,
    }

    fn start_data(&self) -> &GrabStartData<State> {
        &self.start
    }

    fn motion(
        &mut self,
        state: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        if matches!(self.action, Action::Click) {
            handle.motion(state, focus, event);
            return;
        }
        handle.motion(state, None, event);
        if let Action::Window(operation) = &self.action {
            operation.update(state, event.location - self.start.location);
        }
    }

    fn relative_motion(
        &mut self,
        state: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &RelativeMotionEvent,
    ) {
        handle.relative_motion(state, focus, event);
    }

    fn button(
        &mut self,
        state: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        event: &ButtonEvent,
    ) {
        if matches!(self.action, Action::Click) {
            handle.button(state, event);
        }
        if handle.current_pressed().is_empty() {
            handle.unset_grab(self, state, event.serial, event.time, false);
        } else if !handle.current_pressed().contains(&self.start.button)
            && let Action::Window(operation) = &self.action
        {
            // Retain capture for the other buttons, not the window operation.
            self.start.focus = None;
            operation.finish(state);
            self.action = Action::Drain;
        }
    }

    fn unset(&mut self, state: &mut State) {
        if let Action::Window(operation) = &self.action {
            operation.finish(state);
        }
    }

    fn axis(
        &mut self,
        state: &mut State,
        handle: &mut PointerInnerHandle<'_, State>,
        frame: AxisFrame,
    ) {
        handle.axis(state, frame);
    }

    fn frame(&mut self, state: &mut State, handle: &mut PointerInnerHandle<'_, State>) {
        handle.frame(state);
    }
}
