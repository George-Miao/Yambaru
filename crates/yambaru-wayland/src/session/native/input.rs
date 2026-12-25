use smithay::{
    delegate_pointer_gestures,
    input::pointer::{
        GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent, GesturePinchEndEvent,
        GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent,
        GestureSwipeUpdateEvent,
    },
    utils::SERIAL_COUNTER,
};

use super::State;
use crate::native::{Event, Gesture, Owner, Phase};

impl State {
    pub(super) fn native_event(&mut self, event: Event) {
        if !self.keyboard_active {
            return;
        }
        match event {
            Event::Motion {
                delta,
                raw,
                time_us,
            } => self.relative(delta, raw, time_us),
            Event::Button {
                code,
                time,
                cancelled: true,
                ..
            } => self.cancel_button(code, time),
            Event::Button {
                code, down, time, ..
            } => self.button(code, down, time),
            Event::Key { code, down, time } => self.key(code, down, time),
            Event::Axis(axis) => {
                let pointer = self.pointer.clone();
                pointer.axis(self, axis);
                pointer.frame(self);
            }
            Event::Gesture {
                kind,
                phase,
                fingers,
                time,
                owner: Owner::Client,
                ..
            } => {
                self.gesture(kind, phase, fingers, time);
            }
            // Reserved for shell navigation. The input source counts the
            // admission; no client gesture or workspace action is generated.
            Event::Gesture {
                owner: Owner::Navigation,
                ..
            } => (),
        }
    }

    fn gesture(&mut self, kind: Gesture, phase: Phase, fingers: u32, time: u32) {
        let pointer = self.pointer.clone();
        match (kind, phase) {
            (Gesture::Swipe, Phase::Begin) => pointer.gesture_swipe_begin(
                self,
                &GestureSwipeBeginEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                    fingers,
                },
            ),
            (Gesture::Swipe, Phase::Update { delta, .. }) => pointer.gesture_swipe_update(
                self,
                &GestureSwipeUpdateEvent {
                    time,
                    delta: delta.into(),
                },
            ),
            (Gesture::Swipe, Phase::End { cancelled }) => pointer.gesture_swipe_end(
                self,
                &GestureSwipeEndEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                    cancelled,
                },
            ),
            (Gesture::Pinch, Phase::Begin) => pointer.gesture_pinch_begin(
                self,
                &GesturePinchBeginEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                    fingers,
                },
            ),
            (
                Gesture::Pinch,
                Phase::Update {
                    delta,
                    scale,
                    rotation,
                },
            ) => pointer.gesture_pinch_update(
                self,
                &GesturePinchUpdateEvent {
                    time,
                    delta: delta.into(),
                    scale,
                    rotation,
                },
            ),
            (Gesture::Pinch, Phase::End { cancelled }) => pointer.gesture_pinch_end(
                self,
                &GesturePinchEndEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                    cancelled,
                },
            ),
            (Gesture::Hold, Phase::Begin) => pointer.gesture_hold_begin(
                self,
                &GestureHoldBeginEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                    fingers,
                },
            ),
            (Gesture::Hold, Phase::End { cancelled }) => pointer.gesture_hold_end(
                self,
                &GestureHoldEndEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                    cancelled,
                },
            ),
            (Gesture::Hold, Phase::Update { .. }) => unreachable!("holds have no updates"),
        }
    }
}

delegate_pointer_gestures!(State);
