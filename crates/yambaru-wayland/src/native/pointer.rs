use std::ffi::OsStr;

use input::{Device, DeviceCapability};

use super::devices::Resolution;
use super::pad::Touchpad;
use super::seat::Seat;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MouseProfile {
    pub natural_scroll: Option<bool>,
    pub left_handed: Option<bool>,
}

/// `None` requests the device default. An absent readback means the setting
/// is unavailable, not that it was disabled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Setting {
    pub requested: Option<bool>,
    pub effective: Option<bool>,
}

impl Setting {
    pub(super) fn typing(device: &Device, requested: Option<bool>) -> Self {
        let effective = device.config_dwt_is_available().then(|| {
            let value = requested.unwrap_or_else(|| device.config_dwt_default_enabled());
            let _ = device.config_dwt_set_enabled(value);
            device.config_dwt_enabled()
        });
        Self {
            requested,
            effective,
        }
    }

    pub(super) fn scroll(device: &mut Device, requested: Option<bool>) -> Self {
        let effective = device.config_scroll_has_natural_scroll().then(|| {
            let value =
                requested.unwrap_or_else(|| device.config_scroll_default_natural_scroll_enabled());
            let _ = device.config_scroll_set_natural_scroll_enabled(value);
            device.config_scroll_natural_scroll_enabled()
        });
        Self {
            requested,
            effective,
        }
    }

    pub(super) fn handedness(device: &Device, requested: Option<bool>) -> Self {
        let effective = device.config_left_handed_is_available().then(|| {
            let value = requested.unwrap_or_else(|| device.config_left_handed_default());
            let _ = device.config_left_handed_set(value);
            device.config_left_handed()
        });
        Self {
            requested,
            effective,
        }
    }
}

#[derive(Debug)]
pub struct Mouse {
    pub id: u64,
    pub name: String,
    pub natural_scroll: Setting,
    pub left_handed: Setting,
    path: Option<String>,
}

impl Mouse {
    fn report_pending(&mut self, seat: &Seat) {
        if let Some(config) = &seat.pending {
            let profile = config.mouse_profile(self.path.as_deref(), &self.name);
            self.natural_scroll.requested = profile.natural_scroll;
            self.left_handed.requested = profile.left_handed;
        }
    }

    fn apply(&mut self, device: &mut Device, seat: &Seat) {
        let profile = seat.applied.mouse_profile(self.path.as_deref(), &self.name);
        self.natural_scroll = Setting::scroll(device, profile.natural_scroll);
        self.left_handed = Setting::handedness(device, profile.left_handed);
        self.report_pending(seat);
    }
}

pub(super) enum Pointer {
    Pad(Touchpad),
    Mouse(Mouse),
    Other,
}

impl Pointer {
    pub fn add(device: &mut Device, id: u64, hardware: Resolution, seat: &Seat) -> Self {
        if !device.has_capability(DeviceCapability::Pointer) {
            return Self::Other;
        }
        // SAFETY: The udev reference belongs to this device in our udev
        // context.
        let Some(udev) = (unsafe { device.udev_device() }) else {
            return Self::Other;
        };
        let tagged = |tag: &str| udev.property_value(tag) == Some(OsStr::new("1"));
        let pad = tagged("ID_INPUT_TOUCHPAD");
        if !pad && !tagged("ID_INPUT_MOUSE") {
            return Self::Other;
        }
        let path = udev
            .property_value("ID_PATH")
            .and_then(OsStr::to_str)
            .map(str::to_owned);
        if pad {
            return Self::Pad(Touchpad::add(device, id, hardware, path, seat));
        }
        let name = device.name().into_owned();
        let profile = seat.applied.mouse_profile(path.as_deref(), &name);
        let mut mouse = Mouse {
            id,
            name,
            path,
            natural_scroll: Setting::scroll(device, profile.natural_scroll),
            left_handed: Setting::handedness(device, profile.left_handed),
        };
        mouse.report_pending(seat);
        Self::Mouse(mouse)
    }

    pub fn resume(&mut self, device: &mut Device, hardware: Resolution, seat: &Seat) {
        match self {
            Self::Pad(pad) => pad.resume(device, hardware, seat),
            Self::Mouse(mouse) => mouse.apply(device, seat),
            Self::Other => {}
        }
    }

    pub fn reload(&mut self, device: &mut Device, seat: &Seat) {
        match self {
            Self::Pad(pad) => pad.reload(device, seat),
            Self::Mouse(mouse) if seat.pending.is_some() => mouse.report_pending(seat),
            Self::Mouse(mouse) => mouse.apply(device, seat),
            Self::Other => {}
        }
    }
}
