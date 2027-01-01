use std::time::Instant;

use smithay::backend::input::AxisSource;
use smithay::delegate_pointer_gestures;
use smithay::input::pointer::{
    GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent, GesturePinchEndEvent,
    GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent, GestureSwipeUpdateEvent,
};
use smithay::utils::SERIAL_COUNTER;

use super::{Activation, Native, State};
use crate::native::{Event, Gesture, Owner, Phase, Sources, TabletInfo, Tip, Touch};

#[cfg(test)]
mod tests;

impl Native {
    pub(in crate::session) fn reset_lock_input(&mut self, state: &mut State) {
        if state.take_lock_reset() && self.seat == Activation::Ready {
            // The logical seat has already been balanced. Discard both the
            // old generation's terminal edges and unread kernel/libinput
            // batches; timestamps cannot distinguish a queued old press.
            let input = self.input.as_mut().expect("enabled seat");
            input.cancel(|event| state.retire_device(&event));
            input.measure(!state.locked());
            state.scroll = Default::default();
        }
    }
}

pub(super) fn activity(event: &Event) -> bool {
    match event {
        Event::Key { cancelled, .. } | Event::Button { cancelled, .. } => !cancelled,
        Event::DeviceLost { .. } | Event::KeyRevoked { .. } | Event::ButtonShared { .. } => false,
        Event::Touch { phase, .. } => !matches!(phase, Touch::Frame | Touch::Cancel),
        Event::Tablet { sample, .. } => !matches!(sample.phase, Tip::Out | Tip::Cancel),
        Event::Motion { delta, raw, .. } => *delta != (0., 0.) || *raw != (0., 0.),
        Event::Axis { frame, .. } => {
            frame.axis != (0., 0.) || frame.v120.is_some_and(|v| v != (0, 0))
        }
        Event::Gesture { phase, .. } => !matches!(phase, Phase::End { cancelled: true }),
    }
}

#[cfg(feature = "test-input")]
impl crate::session::Session {
    /// Dispatch a native input event in the isolated headless workspace lab.
    pub fn workspace_input(&mut self, event: Event) {
        assert!(self.native.is_none() && self.state.workspaces.is_some());
        self.state.native_event(event);
    }

    /// Simulate touchscreen hotplug on an isolated workspace seat only.
    pub fn set_touch_capability(&mut self, present: bool) {
        assert!(self.native.is_none() && self.state.workspaces.is_some());
        self.state.touch_capability(present);
    }

    /// Inject a contact with the same connector routing as a native device.
    pub fn workspace_touch(&mut self, device: u64, output: Option<&str>, phase: Touch) {
        assert!(self.native.is_none() && self.state.workspaces.is_some());
        self.state
            .route_event(Event::Touch { device, phase }, None, output, None);
    }

    /// Dispatch one hardware report on an isolated workspace seat.
    pub fn workspace_tablet(
        &mut self,
        device: u64,
        info: TabletInfo<'_>,
        sample: crate::native::Tablet,
    ) {
        assert!(self.native.is_none() && self.state.workspaces.is_some());
        self.state
            .route_event(Event::Tablet { device, sample }, None, None, Some(info));
    }

    /// Invert a virtual panel without changing its dimensions.
    pub fn workspace_rotate_180(&mut self, head: usize) {
        assert!(self.native.is_none() && self.state.workspaces.is_some());
        let output = &self
            .outputs
            .iter()
            .find(|o| o.id == head)
            .expect("virtual head")
            .head;
        self.state.absolute_output_lost(head);
        output.change_current_state(None, Some(smithay::utils::Transform::_180), None, None);
        self.state.dirty = true;
    }
}

impl State {
    pub(super) fn retire_device(&mut self, event: &Event) {
        if let Event::DeviceLost { device } = event {
            self.dirty |= self.tablets.remove(*device, &mut self.trigger);
        }
    }

    // Stop the batch at a console request. Libseat can queue a disable
    // during switch_session; dispatch it before accepting more input.
    pub(super) fn device_event(
        &mut self,
        event: Event,
        sources: Sources<'_>,
        switch: impl FnOnce(u8) -> std::io::Result<()>,
    ) -> bool {
        // Reserve the physical chord even without client or lock focus.
        // No policy press means its matching up is ignored.
        if !self.lock_reset_pending() && sources.reserve_vt(switch) {
            self.interrupt_assistance();
            self.cancel_corner();
            self.clear_resize_click();
            if !self.locked() && self.keyboard_active {
                self.activity(Instant::now());
            }
            return false;
        }
        self.source_event(event, Some(sources));
        true
    }

    pub(super) fn native_event(&mut self, event: Event) {
        self.source_event(event, None);
    }

    pub(super) fn source_event(&mut self, event: Event, sources: Option<Sources<'_>>) {
        self.route_event(
            event,
            sources,
            sources.and_then(Sources::touch_output),
            sources.and_then(Sources::tablet),
        );
    }

    fn route_event(
        &mut self,
        event: Event,
        sources: Option<Sources<'_>>,
        output: Option<&str>,
        tablet: Option<TabletInfo<'_>>,
    ) {
        self.retire_device(&event);
        if !self.keyboard_active || (sources.is_some() && self.lock_reset_pending()) {
            return;
        }
        if self.locked() {
            match event {
                Event::Key { .. } | Event::KeyRevoked { .. } => {}
                Event::Axis { device, frame } if frame.source == Some(AxisSource::Finger) => {
                    self.finger_route(device, &frame, None);
                    return;
                }
                _ => return,
            }
        } else {
            if !matches!(event, Event::Key { .. }) && self.assistance.armed() {
                self.revoke_assistance();
            }
            if activity(&event) {
                self.activity(Instant::now());
            }
        }
        if matches!(
            event,
            Event::Axis { .. }
                | Event::Touch { .. }
                | Event::Tablet { .. }
                | Event::Gesture { .. }
                | Event::DeviceLost { .. }
                | Event::KeyRevoked { .. }
        ) {
            self.cancel_corner();
            self.clear_resize_click();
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
                device,
                code,
                down,
                time,
                ..
            } => self.button(device, code, down, time),
            Event::ButtonShared { .. } => self.clear_resize_click(),
            Event::Key {
                device,
                code,
                down,
                time,
                cancelled,
            } => {
                // A new press must see the preceding layout command. Another
                // up may be part of the very same disconnect, so never force
                // it.
                if down
                    && !cancelled
                    && self.release_deadline().is_some()
                    && let Some(sources) = sources
                {
                    self.settle_releases(Instant::now(), true, |release| sources.live(release));
                }
                self.native_key(device, code, down, time, cancelled, sources);
            }
            Event::KeyRevoked { device, code } => self.revoke_key(device, code),
            Event::DeviceLost { device } => {
                self.touch_lost(device);
                self.retire_navigation_device(device);
            }
            Event::Touch { device, phase } => self.touch_input(device, output, phase),
            Event::Tablet { device, sample } => self.tablet_input(device, tablet, sample),
            Event::Axis { device, frame } => {
                if self.navigation_axis(device, &frame) {
                    return;
                }
                let pointer = self.pointer.clone();
                pointer.axis(self, frame);
                pointer.frame(self);
            }
            Event::Gesture {
                device,
                kind,
                phase,
                fingers,
                time,
                owner: Owner::Client,
            } => {
                if self.forward_gesture(device, kind, phase) {
                    self.gesture(kind, phase, fingers, time);
                }
            }
            Event::Gesture {
                device,
                kind,
                phase,
                fingers,
                owner: Owner::Navigation,
                ..
            } => {
                if fingers == 4 {
                    self.navigation_gesture(device, kind, phase);
                }
            }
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
