use std::time::Duration;

use drm::control::connector::Interface;

/// Measurements attached to one DRM page-flip completion, not the CPU time at
/// which the compositor happened to dispatch it. The flags are evidence, not
/// a request for a particular presentation mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlipStamp {
    /// Kernel vblank timestamp in CLOCK_MONOTONIC, with microsecond precision.
    pub time: Duration,
    /// Vblank counter extended across 32-bit wraps within this output
    /// generation.
    pub sequence: u64,
    /// Hardware measurements are known to have supplied the timestamp.
    pub hardware_clock: bool,
    /// Display hardware is known to have signalled the flip.
    pub hardware_completion: bool,
    /// Presentation is known to have been synchronized to hardware retrace.
    pub vsync: bool,
}

pub(super) struct Counter {
    sequence: u64,
    hardware_flip: bool,
}

impl Counter {
    pub fn new(driver: &str, interface: Interface) -> Self {
        // AMD Display Core's dm_pflip_high_irq delivers the event from the
        // page-flip interrupt. We never request an asynchronous (tearing)
        // flip. Do not infer this from Atomic support alone: VKMS, for
        // example, synthesizes vblank with an hrtimer.
        let hardware_flip = driver == "amdgpu"
            && matches!(
                interface,
                Interface::DisplayPort | Interface::HDMIA | Interface::EmbeddedDisplayPort
            );
        Self {
            sequence: 0,
            hardware_flip,
        }
    }

    pub fn stamp(&mut self, frame: u32, time: Duration) -> FlipStamp {
        // Sample only accepted flips in order. Idles can skip many vblanks;
        // the delta is modulo 2^32, not a count of compositor submissions.
        self.sequence += u64::from(frame.wrapping_sub(self.sequence as u32));
        FlipStamp {
            time,
            sequence: self.sequence,
            // DRM_CAP_TIMESTAMP_MONOTONIC identifies only the clock domain.
            // drm_crtc_get_last_vbltimestamp can fall back to ktime_get()
            // without telling userspace that a hardware measurement failed.
            hardware_clock: false,
            hardware_completion: self.hardware_flip,
            vsync: self.hardware_flip,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skipped_vblanks_across_wrap_are_not_counted_as_one_flip() {
        let mut counter = Counter::new("vkms", Interface::Virtual);
        let before = counter.stamp(u32::MAX - 2, Duration::from_secs(15));
        let after = counter.stamp(4, Duration::from_micros(15_116_667));
        assert_eq!(before.sequence, u64::from(u32::MAX) - 2);
        assert_eq!(after.sequence - before.sequence, 7);
        assert_eq!(after.time, Duration::from_micros(15_116_667));
        assert!(!after.hardware_clock && !after.hardware_completion && !after.vsync);

        let mut replugged = Counter::new("vkms", Interface::Virtual);
        assert_eq!(replugged.stamp(4, after.time).sequence, 4);
    }

    #[test]
    fn irq_completion_does_not_imply_a_hardware_clock() {
        let mut physical = Counter::new("amdgpu", Interface::DisplayPort);
        let mut virtual_output = Counter::new("amdgpu", Interface::Virtual);
        let stamp = physical.stamp(50, Duration::from_secs(10));
        assert!(stamp.vsync && stamp.hardware_completion && !stamp.hardware_clock);
        let stamp = virtual_output.stamp(50, stamp.time);
        assert!(!stamp.vsync && !stamp.hardware_completion && !stamp.hardware_clock);
    }
}
