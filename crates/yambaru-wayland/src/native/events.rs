use std::cell::RefCell;

use input::{
    Event as InputEvent,
    event::{
        gesture::{
            GestureEndEvent, GestureEvent, GestureEventCoordinates, GestureEventTrait,
            GestureHoldEvent, GesturePinchEvent, GesturePinchEventTrait, GestureSwipeEvent,
        },
        keyboard::{KeyState, KeyboardEvent, KeyboardEventTrait},
        pointer::{
            Axis as InputAxis, ButtonState, PointerEvent, PointerEventTrait, PointerScrollEvent,
        },
    },
};
use smithay::{
    backend::input::{Axis, AxisRelativeDirection, AxisSource},
    input::pointer::AxisFrame,
};

use super::{
    Connection, Event, Gesture, Phase,
    devices::Nodes,
    seat::{Control, Motion as Source, Seat},
};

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
                match self.pad.as_mut() {
                    Some(pad) => pad.filter.as_mut().map_or(Source::Fallback, Source::Pad),
                    None => Source::Mouse,
                },
                || (e.dx(), e.dy()),
            )),
            InputEvent::Pointer(Button(e)) => self.binding.button(
                nodes,
                seat,
                e.button(),
                e.button_state() == ButtonState::Pressed,
                e.time_usec(),
            ),
            InputEvent::Keyboard(KeyboardEvent::Key(e)) => seat.control(
                id,
                Control::Key(e.key()),
                e.key_state() == KeyState::Pressed,
                e.time_usec(),
            ),
            // Libinput emits legacy Axis events alongside Scroll*. Consume only
            // the latter so high-resolution wheels never get counted twice.
            InputEvent::Pointer(ScrollFinger(e)) => {
                Some(self.scroll(&e, AxisSource::Finger, |_| None))
            }
            InputEvent::Pointer(ScrollContinuous(e)) => {
                Some(self.scroll(&e, AxisSource::Continuous, |_| None))
            }
            InputEvent::Pointer(ScrollWheel(e)) => {
                Some(self.scroll(&e, AxisSource::Wheel, |axis| {
                    Some(e.scroll_value_v120(axis).round() as i32)
                }))
            }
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
    ) -> Event {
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
        Event::Axis(frame)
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
