use std::ffi::OsStr;

use input::event::touch::{TouchEvent, TouchEventPosition, TouchEventSlot, TouchEventTrait};
use input::{Device, DeviceCapability};

use super::Config;

/// Slots are seat-wide. Positions are normalized physical panel coordinates,
/// before applying the output transform and logical scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Touch {
    Down {
        slot: u32,
        position: (f64, f64),
        time: u32,
    },
    Motion {
        slot: u32,
        position: (f64, f64),
        time: u32,
    },
    Up {
        slot: u32,
        time: u32,
    },
    Frame,
    Cancel,
}

impl Touch {
    pub(super) fn decode(event: TouchEvent) -> Option<Self> {
        let phase = match event {
            TouchEvent::Down(e) => Self::Down {
                slot: e.seat_slot(),
                position: (e.x_transformed(1), e.y_transformed(1)),
                time: e.time(),
            },
            TouchEvent::Motion(e) => Self::Motion {
                slot: e.seat_slot(),
                position: (e.x_transformed(1), e.y_transformed(1)),
                time: e.time(),
            },
            TouchEvent::Up(e) => Self::Up {
                slot: e.seat_slot(),
                time: e.time(),
            },
            TouchEvent::Frame(_) => Self::Frame,
            TouchEvent::Cancel(_) => Self::Cancel,
            _ => return None,
        };
        phase.checked()
    }

    fn checked(self) -> Option<Self> {
        // Never clamp a bad calibration onto an edge target, or let a lost
        // motion turn a drag into a tap at the last valid coordinate.
        let valid = |(x, y)| (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y);
        match self {
            Self::Down { position, .. } if !valid(position) => None,
            Self::Motion { position, .. } if !valid(position) => Some(Self::Cancel),
            _ => Some(self),
        }
    }
}

pub(super) struct Touchscreen {
    path: Option<String>,
    name: String,
    hardware: Option<String>,
}

impl Touchscreen {
    pub(super) fn probe(device: &Device) -> Option<Self> {
        if !device.has_capability(DeviceCapability::Touch) {
            return None;
        }
        // SAFETY: The device belongs to this input's udev context.
        let udev = unsafe { device.udev_device() };
        Some(Self {
            path: udev
                .as_ref()
                .and_then(|dev| dev.property_value("ID_PATH"))
                .and_then(OsStr::to_str)
                .map(str::to_owned),
            name: device.name().into_owned(),
            hardware: device.output_name().map(|name| name.into_owned()),
        })
    }

    pub(super) fn output<'a>(&'a self, config: &'a Config) -> Option<&'a str> {
        self.path
            .as_ref()
            .and_then(|path| config.touchscreens.get(path))
            .or_else(|| config.touchscreens.get(&self.name))
            .map(String::as_str)
            .or(self.hardware.as_deref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::Queue;
    use crate::native::seat::Seat;

    #[test]
    fn output_uses_the_applied_mapping_before_hardware_or_automatic_selection() {
        let mut screen = Touchscreen {
            path: Some("usb-path".into()),
            name: "Panel".into(),
            hardware: Some("eDP-1".into()),
        };
        let mut config = Config::default();
        config.touchscreens.insert("Panel".into(), "DP-1".into());
        let mut seat = Seat::new(config.clone());
        assert_eq!(screen.output(&seat.applied), Some("DP-1"));
        config
            .touchscreens
            .insert("usb-path".into(), "missing".into());
        seat.reload(config, Queue::Pending).unwrap();
        assert_eq!(screen.output(&seat.applied), Some("DP-1"));
        assert!(seat.settle());
        assert_eq!(screen.output(&seat.applied), Some("missing"));
        seat.reload(Config::default(), Queue::Drained).unwrap();
        assert_eq!(screen.output(&seat.applied), Some("eDP-1"));
        screen.hardware = None;
        assert_eq!(screen.output(&seat.applied), None);
    }

    #[test]
    fn invalid_samples_cannot_start_or_complete_a_tap() {
        for position in [
            (f64::NAN, 0.0),
            (0.5, f64::INFINITY),
            (-0.1, 0.5),
            (0.5, 1.1),
        ] {
            let down = Touch::Down {
                slot: 2,
                position,
                time: 0,
            };
            let motion = Touch::Motion {
                slot: 2,
                position,
                time: 1,
            };
            assert_eq!(down.checked(), None);
            assert_eq!(motion.checked(), Some(Touch::Cancel));
        }
        let edge = Touch::Down {
            slot: 1,
            position: (0.0, 1.0),
            time: 0,
        };
        assert_eq!(edge.checked(), Some(edge));
    }
}
