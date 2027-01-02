//! A contact keeps its surface and output from down through release.

use wayland_server::protocol::wl_surface::WlSurface;

use super::absolute::Target;
use super::plane::Plane;
use super::{Position, State, Trigger};
use crate::native::Touch;
use crate::session::Head;

mod delivery;

pub(in crate::session) use delivery::Contacts;

impl State {
    pub(in crate::session) fn touch_capability(&mut self, present: bool) {
        if present == self.touch.is_some() {
            return;
        }
        if present {
            self.touch = Some(Contacts::new(self.seat.add_touch()));
        } else {
            self.cancel_touches();
            self.touch = None;
            self.seat.remove_touch();
        }
    }

    pub(super) fn cancel_touches(&mut self) {
        self.cancel_overview_touch(None);
        if let Some(touch) = &mut self.touch {
            touch.clear(&mut self.trigger);
        }
    }

    pub(in crate::session) fn touch_lost(&mut self, device: u64) {
        self.cancel_overview_touch(Some(device));
        if let Some(touch) = &mut self.touch {
            touch.device_lost(&mut self.trigger, device);
        }
    }

    pub(super) fn touch_output_lost(&mut self, head: usize) {
        if let Some(touch) = &mut self.touch {
            touch.cancel(&mut self.trigger, |finger| finger.head == head);
        }
    }

    pub(super) fn revoke_touches(&mut self, revoked: impl Fn(&WlSurface) -> bool) {
        if let Some(touch) = &mut self.touch {
            touch.cancel(&mut self.trigger, |finger| revoked(finger.target.surface()));
        }
    }

    pub(super) fn touch_active(&self) -> bool {
        self.touch.as_ref().is_some_and(|touch| !touch.idle())
    }

    pub(super) fn sync_touches(&mut self) {
        if !self.touch_active() {
            return;
        }
        let mut touch = self.touch.take().unwrap();
        if self.accepts_absolute() {
            touch.reconcile(self);
        } else {
            touch.interrupt(&mut self.trigger);
        }
        self.touch = Some(touch);
    }

    pub(in crate::session) fn touch_input(
        &mut self,
        device: u64,
        output: Option<&str>,
        phase: Touch,
    ) {
        let Some(mut touch) = self.touch.take() else {
            return;
        };
        touch.event(self, device, output, phase);
        self.touch = Some(touch);
    }
}
