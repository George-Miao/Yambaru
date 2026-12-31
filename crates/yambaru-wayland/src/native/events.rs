use std::cell::RefCell;
use std::sync::LazyLock;

use input::event::gesture::{
    GestureEndEvent, GestureEvent, GestureEventCoordinates, GestureEventTrait, GestureHoldEvent,
    GesturePinchEvent, GesturePinchEventTrait, GestureSwipeEvent,
};
use input::event::keyboard::{KeyState, KeyboardEvent, KeyboardEventTrait, KeyboardKeyEvent};
use input::event::pointer::{
    Axis as InputAxis, ButtonState, PointerEvent, PointerEventTrait, PointerScrollEvent,
};
use input::event::switch::SwitchEvent;
use input::{AsRaw, Event as InputEvent, ffi};
use smithay::backend::input::{Axis, AxisRelativeDirection, AxisSource};
use smithay::input::pointer::AxisFrame;

use super::devices::Nodes;
use super::seat::{Control, Motion as Source, Seat};
use super::{Connection, Event, Gesture, Phase, Pointer, Tablet, Touch};

type IsReset = unsafe extern "C" fn(*mut ffi::libinput_event_keyboard) -> libc::c_int;

fn reset_getter() -> Option<IsReset> {
    static GET: LazyLock<Option<IsReset>> = LazyLock::new(|| {
        let name = c"yambaru_libinput_event_keyboard_is_reset";
        // SAFETY: RTLD_DEFAULT searches linked objects for this C string.
        let symbol = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
        if symbol.is_null() {
            return None;
        }
        // SAFETY: POSIX permits converting a dlsym result to its function
        // pointer type. Our linked libinput exports this private name with
        // exactly the IsReset ABI and stays loaded for the process lifetime.
        Some(unsafe { std::mem::transmute::<*mut libc::c_void, IsReset>(symbol) })
    });
    *GET
}

/// Whether the loaded libinput can distinguish a keyboard reset from a key-up.
pub fn keyboard_resets_supported() -> bool {
    reset_getter().is_some()
}

fn is_reset(event: &mut KeyboardKeyEvent) -> bool {
    let Some(get) = reset_getter() else {
        return false;
    };
    // SAFETY: The getter only reads this live event and retains no pointer.
    unsafe { get(event.as_raw_mut()) != 0 }
}

impl Connection {
    pub fn translate(
        &mut self,
        seat: &mut Seat,
        event: InputEvent,
        nodes: &RefCell<Nodes>,
    ) -> Option<Event> {
        use PointerEvent::*;

        let id = self.binding.id;
        match event {
            InputEvent::Pointer(Motion(e)) => Some(seat.motion(
                id,
                e.time_usec(),
                (e.dx_unaccelerated(), e.dy_unaccelerated()),
                match &mut self.pointer {
                    Pointer::Pad(pad) => pad.filter.as_mut().map_or(Source::Fallback, Source::Pad),
                    _ => Source::Mouse,
                },
                || (e.dx(), e.dy()),
            )),
            InputEvent::Pointer(Button(e)) => self.binding.control(
                nodes,
                seat,
                Control::Button(e.button()),
                e.button_state() == ButtonState::Pressed,
                e.time_usec(),
            ),
            InputEvent::Keyboard(KeyboardEvent::Key(mut e)) => {
                let key = Control::Key(e.key());
                let time = e.time_usec();
                if e.key_state() == KeyState::Pressed {
                    seat.control(id, key, true, time)
                } else {
                    self.binding
                        .release(nodes, seat, key, time, is_reset(&mut e))
                }
            }
            InputEvent::Switch(SwitchEvent::Toggle(e)) => {
                self.switches.toggle(e.switch()?, e.switch_state());
                None
            }
            // Libinput emits legacy Axis events alongside Scroll*. Consume only
            // the latter so high-resolution wheels never get counted twice.
            InputEvent::Pointer(ScrollFinger(e)) => {
                Some(seat.axis(id, self.scroll(&e, AxisSource::Finger, |_| None)))
            }
            InputEvent::Pointer(ScrollContinuous(e)) => {
                Some(seat.axis(id, self.scroll(&e, AxisSource::Continuous, |_| None)))
            }
            InputEvent::Pointer(ScrollWheel(e)) => Some(seat.axis(
                id,
                self.scroll(&e, AxisSource::Wheel, |axis| {
                    Some(e.scroll_value_v120(axis).round() as i32)
                }),
            )),
            InputEvent::Touch(e) => self.binding.touch(&nodes.borrow(), Touch::decode(e)?),
            InputEvent::Tablet(e) => self.binding.tablet(&nodes.borrow(), Tablet::decode(e)?),
            InputEvent::Gesture(e) => {
                let time = e.time();
                let fingers = e.finger_count() as u32;
                let (kind, mut phase) = gesture(e)?;
                if matches!(phase, Phase::End { .. }) && self.binding.closing(&nodes.borrow()) {
                    phase = Phase::End { cancelled: true };
                }
                seat.gesture(id, kind, fingers, phase, time)
            }
            _ => None,
        }
    }

    fn scroll(
        &self,
        event: &(impl PointerScrollEvent + PointerEventTrait),
        source: AxisSource,
        v120: impl Fn(InputAxis) -> Option<i32>,
    ) -> AxisFrame {
        let mut frame = AxisFrame::new(event.time()).source(source);
        let inverted = self.device.config_scroll_natural_scroll_enabled();
        for (input, axis) in [
            (InputAxis::Horizontal, Axis::Horizontal),
            (InputAxis::Vertical, Axis::Vertical),
        ] {
            if !event.has_axis(input) {
                continue;
            }
            if inverted {
                frame = frame.relative_direction(axis, AxisRelativeDirection::Inverted);
            }
            let value = event.scroll_value(input);
            if value == 0.0 {
                frame = frame.stop(axis);
            } else {
                frame = frame.value(axis, value);
                if let Some(steps) = v120(input) {
                    frame = frame.v120(axis, steps);
                }
            }
        }
        frame
    }
}

fn gesture(event: GestureEvent) -> Option<(Gesture, Phase)> {
    use GestureEvent::{Hold, Pinch, Swipe};
    use GestureHoldEvent as H;
    use GesturePinchEvent as P;
    use GestureSwipeEvent as S;

    let end = |cancelled| Phase::End { cancelled };
    Some(match event {
        Swipe(S::Begin(_)) => (Gesture::Swipe, Phase::Begin),
        Swipe(S::Update(e)) => (
            Gesture::Swipe,
            Phase::Update {
                delta: (e.dx(), e.dy()),
                scale: 1.0,
                rotation: 0.0,
            },
        ),
        Swipe(S::End(e)) => (Gesture::Swipe, end(e.cancelled())),
        Pinch(P::Begin(_)) => (Gesture::Pinch, Phase::Begin),
        Pinch(P::Update(e)) => (
            Gesture::Pinch,
            Phase::Update {
                delta: (e.dx(), e.dy()),
                scale: e.scale(),
                rotation: e.angle_delta(),
            },
        ),
        Pinch(P::End(e)) => (Gesture::Pinch, end(e.cancelled())),
        Hold(H::Begin(_)) => (Gesture::Hold, Phase::Begin),
        Hold(H::End(e)) => (Gesture::Hold, end(e.cancelled())),
        _ => return None,
    })
}
