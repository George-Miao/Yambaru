use std::collections::BTreeMap;
use std::num::NonZeroU32;

use input::{AsRaw, Device, ThreeFingerDragState, ffi};

use super::TabletTarget;
use super::devices::Resolution;
use super::pointer::{MouseProfile, Setting};
use super::seat::Seat;
use crate::{Trackpad, TrackpadError};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Profile {
    pub drag: bool,
    pub tap: bool,
    pub speed: f64,
    pub disable_while_typing: Option<bool>,
    pub natural_scroll: Option<bool>,
    pub left_handed: Option<bool>,

    /// Override the hardware X resolution in counts/mm, on both axes.
    pub resolution_x: Option<NonZeroU32>,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            drag: true,
            tap: true,
            speed: 0.1,
            disable_while_typing: None,
            natural_scroll: None,
            left_handed: None,
            resolution_x: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Config {
    pub default: Profile,

    /// Match the udev ID_PATH first, then the device name.
    pub pads: BTreeMap<String, Profile>,

    pub mouse: MouseProfile,
    pub mice: BTreeMap<String, MouseProfile>,

    /// Exact output connector by udev ID_PATH or device name, in that order.
    pub touchscreens: BTreeMap<String, String>,

    /// Drawing tool target by exact udev ID_PATH, then device name.
    pub tablets: BTreeMap<String, TabletTarget>,
}

impl Config {
    pub fn validate(&self) -> Result<(), TrackpadError> {
        for profile in std::iter::once(&self.default).chain(self.pads.values()) {
            if !(-1.0..=1.0).contains(&profile.speed) {
                return Err(TrackpadError::Speed(profile.speed));
            }
        }
        Ok(())
    }

    pub(super) fn profile(&self, path: Option<&str>, name: &str) -> Profile {
        path.and_then(|key| self.pads.get(key))
            .or_else(|| self.pads.get(name))
            .copied()
            .unwrap_or(self.default)
    }

    pub(super) fn mouse_profile(&self, path: Option<&str>, name: &str) -> MouseProfile {
        path.and_then(|key| self.mice.get(key))
            .or_else(|| self.mice.get(name))
            .copied()
            .unwrap_or(self.mouse)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Acceleration {
    Yambaru,
    Libinput,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolutionSource {
    Device,
    Override,
    Unavailable,
}

/// Requested modes and device readback for this connection, not the next
/// device that happens to reuse its event node.
#[derive(Debug)]
pub struct Pad {
    pub id: u64,
    pub name: String,
    pub drag_requested: bool,
    pub native_drag: bool,
    pub tap_requested: bool,
    pub tap: bool,
    pub tap_drag: bool,
    pub drag_lock: bool,
    pub disable_while_typing: Setting,
    pub natural_scroll: Setting,
    pub left_handed: Setting,
    pub acceleration: Acceleration,
    pub speed: f64,
    pub resolution_x: Option<u32>,
    pub resolution_source: ResolutionSource,
    pub fallback_reason: Option<&'static str>,
}

pub(super) struct Touchpad {
    pub status: Pad,
    pub filter: Option<Trackpad>,
    path: Option<String>,
    hardware: Resolution,
}

impl Touchpad {
    pub fn add(
        device: &mut Device,
        id: u64,
        hardware: Resolution,
        path: Option<String>,
        seat: &Seat,
    ) -> Self {
        let name = device.name().into_owned();
        let profile = seat.applied.profile(path.as_deref(), &name);
        let status = configure(device, id, name, hardware, profile);
        let filter = status.resolution_x.map(|x| filter(x, status.speed));
        let mut pad = Self {
            status,
            filter,
            path,
            hardware,
        };
        pad.report_pending(seat);
        pad
    }

    pub fn resume(&mut self, device: &mut Device, hardware: Resolution, seat: &Seat) {
        self.hardware = hardware;
        if let Some(filter) = &mut self.filter {
            filter.reset();
        }
        // Reopening this pad does not end a different device's grab.
        self.apply(device, &seat.applied);
        self.report_pending(seat);
    }

    pub fn reload(&mut self, device: &mut Device, seat: &Seat) {
        if seat.pending.is_some() {
            self.report_pending(seat);
        } else {
            self.apply(device, &seat.applied);
        }
    }

    fn report_pending(&mut self, seat: &Seat) {
        if let Some(config) = &seat.pending {
            let profile = config.profile(self.path.as_deref(), &self.status.name);
            self.status.drag_requested = profile.drag;
            self.status.tap_requested = profile.tap;
            self.status.disable_while_typing.requested = profile.disable_while_typing;
            self.status.natural_scroll.requested = profile.natural_scroll;
            self.status.left_handed.requested = profile.left_handed;
        }
    }

    fn apply(&mut self, device: &mut Device, config: &Config) {
        let profile = config.profile(self.path.as_deref(), &self.status.name);
        let name = std::mem::take(&mut self.status.name);
        let next = configure(device, self.status.id, name, self.hardware, profile);
        if self.status.resolution_x != next.resolution_x {
            self.filter = next.resolution_x.map(|x| filter(x, next.speed));
        } else if let Some(filter) = &mut self.filter {
            filter
                .set_speed(next.speed)
                .expect("validated profile speed");
        }
        self.status = next;
    }
}

fn configure(
    device: &mut Device,
    id: u64,
    name: String,
    hardware: Resolution,
    profile: Profile,
) -> Pad {
    use ThreeFingerDragState::{Disabled, EnabledThreeFinger};

    // Tap-and-drag, drag lock and the tap button map are independent. Never
    // rewrite them, even when tapping or three-finger drag is turned off.
    if device.config_tap_finger_count() > 0 {
        let _ = device.config_tap_set_enabled(profile.tap);
    }
    if device.config_3fg_drag_get_finger_count() >= 3 {
        let mode = if profile.drag {
            EnabledThreeFinger
        } else {
            Disabled
        };
        let _ = device.config_3fg_drag_set_enabled(mode);
    }
    // input 0.10's bool getter panics on the sticky state added in 1.27.
    // SAFETY: The borrowed device outlives the getter and owns this handle.
    let lock =
        unsafe { ffi::libinput_device_config_tap_get_drag_lock_enabled(device.as_raw_mut()) };
    let (resolution_source, resolution) = calibration(hardware, profile);
    let (acceleration, speed) = if resolution.is_ok() {
        (Acceleration::Yambaru, profile.speed)
    } else {
        if device.config_accel_is_available() {
            let _ = device.config_accel_set_speed(profile.speed);
        }
        (Acceleration::Libinput, device.config_accel_speed())
    };
    Pad {
        id,
        name,
        drag_requested: profile.drag,
        native_drag: device.config_3fg_drag_get_enabled() == EnabledThreeFinger,
        tap_requested: profile.tap,
        tap: device.config_tap_enabled(),
        tap_drag: device.config_tap_drag_enabled(),
        drag_lock: lock != ffi::libinput_config_drag_lock_state_LIBINPUT_CONFIG_DRAG_LOCK_DISABLED,
        disable_while_typing: Setting::typing(device, profile.disable_while_typing),
        natural_scroll: Setting::scroll(device, profile.natural_scroll),
        left_handed: Setting::handedness(device, profile.left_handed),
        acceleration,
        speed,
        resolution_x: resolution.ok(),
        resolution_source,
        fallback_reason: resolution.err(),
    }
}

pub(super) fn calibration(
    hardware: Resolution,
    profile: Profile,
) -> (ResolutionSource, Resolution) {
    match (profile.resolution_x, hardware) {
        (Some(x), _) => (ResolutionSource::Override, Ok(x.get())),
        (_, Ok(x)) => (ResolutionSource::Device, Ok(x)),
        (_, Err(reason)) => (ResolutionSource::Unavailable, Err(reason)),
    }
}

pub(super) fn filter(x: u32, speed: f64) -> Trackpad {
    let mut filter = Trackpad::new(f64::from(x)).expect("a positive u32 yields finite DPI");
    filter.set_speed(speed).expect("validated profile speed");
    filter
}
