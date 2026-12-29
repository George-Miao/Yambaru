use std::ffi::CStr;
use std::fs::OpenOptions;
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::OwnedFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use evdev::AbsoluteAxisCode as Axis;
use input::{DeviceCapability, Libinput, LibinputInterface, ffi};

use crate::{capability, pending};

pub(super) fn library() {
    let mut info = MaybeUninit::<libc::Dl_info>::uninit();
    let getter = ffi::libinput_device_config_3fg_drag_get_finger_count;
    // SAFETY: The linked function stays mapped and dladdr writes to our Dl_info
    // on success.
    if unsafe { libc::dladdr(getter as *const _, info.as_mut_ptr()) } != 0 {
        // SAFETY: The successful lookup provides the linked object's
        // NUL-terminated path.
        let path = unsafe { CStr::from_ptr(info.assume_init().dli_fname) };
        println!("libinput.path={}", path.to_string_lossy());
        println!(
            "libinput.fast_start=pending shim=libinput-3fg-drag until S02 gesture qualification"
        );
    } else {
        pending("libinput.path", "dladdr failed");
    }
    if yambaru_wayland::native::keyboard_resets_supported() {
        println!("libinput.keyboard_reset=supported shim=libinput-key-reset");
    } else {
        println!("libinput.keyboard_reset=unsupported fallback=descriptor-check");
    }
    for axis in [
        c"libinput_event_pointer_get_dx_unaccelerated",
        c"libinput_event_pointer_get_dy_unaccelerated",
    ] {
        // SAFETY: The name is NUL-terminated; the result is only checked for
        // symbol presence.
        let symbol = unsafe { libc::dlsym(libc::RTLD_DEFAULT, axis.as_ptr()) };
        capability(
            axis.to_string_lossy(),
            !symbol.is_null(),
            "upgrade-libinput",
        );
    }
}

// Hand libinput only the read-only, nonblocking descriptor of this pad. Do not
// subscribe to a seat, read events, change settings or open any other devices.
struct Pad(Option<OwnedFd>);

impl LibinputInterface for Pad {
    fn open_restricted(&mut self, _: &Path, _: i32) -> Result<OwnedFd, i32> {
        self.0.take().ok_or(-libc::EACCES)
    }

    fn close_restricted(&mut self, fd: OwnedFd) {
        drop(fd);
    }
}

pub(super) fn inspect(path: &Path) -> io::Result<()> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    match resolution(file.try_clone()?.into()) {
        Ok(axes) => axes.report(),
        Err(error) => pending("touchpad.resolution", error),
    }
    let mut context = Libinput::new_from_path(Pad(Some(file.into())));
    let path = path
        .to_str()
        .ok_or_else(|| io::Error::other("non-UTF8 devnode"))?;
    let device = context
        .path_add_device(path)
        .ok_or_else(|| io::Error::other("libinput could not initialize pad"))?;
    let fingers = device.config_3fg_drag_get_finger_count();
    println!("touchpad.model={:?} drag_fingers={fingers}", device.name());
    capability(
        "touchpad.native_drag",
        fingers >= 3,
        "disable-three-finger-drag",
    );
    capability(
        "touchpad.pointer_motion",
        device.has_capability(DeviceCapability::Pointer),
        "disable-pad-pointing",
    );
    Ok(())
}

#[derive(Default)]
struct Axes {
    single: [i32; 2],
    multi: Option<[i32; 2]>,
}

fn resolution(fd: OwnedFd) -> io::Result<Axes> {
    let device = evdev::Device::from_fd(fd)?;
    let mut axes = Axes::default();
    for (axis, info) in device.get_absinfo()? {
        let value = info.resolution();
        match axis {
            Axis::ABS_X => axes.single[0] = value,
            Axis::ABS_Y => axes.single[1] = value,
            Axis::ABS_MT_POSITION_X => axes.multi.get_or_insert_default()[0] = value,
            Axis::ABS_MT_POSITION_Y => axes.multi.get_or_insert_default()[1] = value,
            _ => (),
        }
    }
    Ok(axes)
}

impl Axes {
    // libinput reports both unaccelerated deltas in the pad's X resolution.
    fn units_per_mm(&self) -> Option<i32> {
        // A reported but uncalibrated MT axis makes libinput derive the
        // scale. The single-touch axes do not establish that scale.
        let [x, y] = self.multi.unwrap_or(self.single);
        (x > 0 && y > 0).then_some(x)
    }

    fn report(&self) {
        println!(
            "touchpad.resolution=abs:{:?} mt:{:?} units/mm (zero means unavailable)",
            self.single,
            self.multi.as_slice().as_flattened()
        );
        match self.units_per_mm() {
            Some(x) => {
                println!("touchpad.unaccelerated_units_per_mm=x:{x} y:{x} shim=evdev-EVIOCGABS")
            }
            None => pending(
                "touchpad.unaccelerated_units_per_mm",
                "active axes not calibrated; use override or libinput acceleration",
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anisotropic_and_uncalibrated_pads() {
        let mut axes = Axes {
            single: [32, 40],
            multi: Some([24, 48]),
        };
        assert_eq!(axes.units_per_mm(), Some(24));
        for missing in [[0, 48], [24, 0], [0, 0]] {
            axes.multi = Some(missing);
            assert_eq!(axes.units_per_mm(), None);
        }
        axes.multi = None;
        assert_eq!(axes.units_per_mm(), Some(32));
        axes.single[0] = -1;
        assert_eq!(axes.units_per_mm(), None);
    }
}
