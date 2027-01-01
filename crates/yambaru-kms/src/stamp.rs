use std::time::Duration;

use drm::control::connector::Interface;
use rustix::time::{ClockId, clock_gettime};

use crate::FlipMode;

/// Evidence attached to a matching DRM completion, not a prediction made
/// at submission. An async event can name the previous vblank.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlipStamp {
    /// CLOCK_MONOTONIC presentation time, estimated at completion for async
    /// flips.
    pub time: Duration,
    /// A completion estimate is suitable for callbacks but not measured
    /// cadence.
    pub estimated: bool,
    /// Vblank counter extended across 32-bit wraps within this output
    /// generation. Zero for asynchronous flips without a reliable retrace.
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
        // page-flip interrupt. Do not infer this from Atomic support: VKMS, for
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

    pub fn stamp(&mut self, frame: u32, time: Duration, mode: FlipMode) -> FlipStamp {
        // The last vblank can predate the client's commit. Sample only on
        // the matching IRQ event and never count its stale MSC as a wrap.
        let (time, sequence) = match mode {
            FlipMode::Async => (
                Duration::try_from(clock_gettime(ClockId::Monotonic)).expect("monotonic clock"),
                0,
            ),
            FlipMode::Sync => {
                self.sequence += u64::from(frame.wrapping_sub(self.sequence as u32));
                (time, self.sequence)
            }
        };
        FlipStamp {
            time,
            estimated: mode == FlipMode::Async,
            sequence,
            // DRM_CAP_TIMESTAMP_MONOTONIC identifies only the clock domain.
            // drm_crtc_get_last_vbltimestamp can fall back to ktime_get()
            // without telling userspace that a hardware measurement failed.
            hardware_clock: false,
            hardware_completion: self.hardware_flip,
            vsync: self.hardware_flip && mode == FlipMode::Sync,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skipped_vblanks_across_wrap_are_not_counted_as_one_flip() {
        let mut counter = Counter::new("vkms", Interface::Virtual);
        let before = counter.stamp(u32::MAX - 2, Duration::from_secs(15), FlipMode::Sync);
        let after = counter.stamp(4, Duration::from_micros(15_116_667), FlipMode::Sync);
        assert_eq!(before.sequence, u64::from(u32::MAX) - 2);
        assert_eq!(after.sequence - before.sequence, 7);
        assert_eq!(after.time, Duration::from_micros(15_116_667));
        assert!(!after.hardware_clock && !after.hardware_completion && !after.vsync);

        let mut replugged = Counter::new("vkms", Interface::Virtual);
        assert_eq!(replugged.stamp(4, after.time, FlipMode::Sync).sequence, 4);
    }

    #[test]
    fn irq_completion_does_not_imply_a_hardware_clock() {
        let mut physical = Counter::new("amdgpu", Interface::DisplayPort);
        let mut virtual_output = Counter::new("amdgpu", Interface::Virtual);
        let stamp = physical.stamp(50, Duration::from_secs(10), FlipMode::Sync);
        assert!(stamp.vsync && stamp.hardware_completion && !stamp.hardware_clock);
        let stamp = virtual_output.stamp(50, stamp.time, FlipMode::Sync);
        assert!(!stamp.vsync && !stamp.hardware_completion && !stamp.hardware_clock);
    }
}
