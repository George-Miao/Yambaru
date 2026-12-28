use input::event::switch::{Switch, SwitchState};
use input::{Device, DeviceCapability};

/// Logical libinput state, not a request to suspend the system. A missing
/// switch is distinct from an open lid or a keyboard in laptop mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Switches {
    pub lid_closed: Option<bool>,
    pub tablet_mode: Option<bool>,
}

impl Switches {
    pub(super) fn probe(device: &Device) -> Self {
        if !device.has_capability(DeviceCapability::Switch) {
            return Self::default();
        }
        // Libinput queues an initial toggle for switches logically on.
        let present = |switch| (device.switch_has_switch(switch) == Ok(true)).then_some(false);
        Self {
            lid_closed: present(Switch::Lid),
            tablet_mode: present(Switch::TabletMode),
        }
    }

    pub(super) fn toggle(&mut self, switch: Switch, state: SwitchState) {
        let value = Some(state == SwitchState::On);
        match switch {
            Switch::Lid => self.lid_closed = value,
            Switch::TabletMode => self.tablet_mode = value,
            _ => {}
        }
    }

    pub(super) fn aggregate(live: impl Iterator<Item = Self>) -> Self {
        // Any on beats off, and off beats absent.
        live.fold(Self::default(), |a, b| Self {
            lid_closed: a.lid_closed.max(b.lid_closed),
            tablet_mode: a.tablet_mode.max(b.tablet_mode),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removing_a_closed_lid_reveals_the_remaining_open_lid_without_clearing_tablet_mode() {
        let mut first = Switches::default();
        let mut second = Switches::default();
        first.toggle(Switch::Lid, SwitchState::On);
        second.toggle(Switch::Lid, SwitchState::On);
        second.toggle(Switch::TabletMode, SwitchState::On);
        second.toggle(Switch::Lid, SwitchState::Off);
        let both = Switches::aggregate([first, second].into_iter());
        assert_eq!(
            (both.lid_closed, both.tablet_mode),
            (Some(true), Some(true))
        );
        let remaining = Switches::aggregate([second].into_iter());
        assert_eq!(
            (remaining.lid_closed, remaining.tablet_mode),
            (Some(false), Some(true))
        );
        let absent = Switches::aggregate(std::iter::empty());
        assert_eq!((absent.lid_closed, absent.tablet_mode), (None, None));
    }
}
