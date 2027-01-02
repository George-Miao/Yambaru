//! Sample motion on the display's grid, not at the start of CPU recording.
//! A prediction is never a frame deadline, input receipt or callback stamp.

use std::time::Duration;

use rustix::time::{ClockId, clock_gettime};

// DRM exposes refresh rounded to millihertz. Don't extrapolate that grid
// through a long idle interval. A fresh flip will restore the phase.
const MAX_AGE: Duration = Duration::from_millis(250);

pub(in crate::session) fn now() -> Duration {
    Duration::try_from(clock_gettime(ClockId::Monotonic)).expect("monotonic clock")
}

pub(in crate::session) struct Clock {
    period: Duration,
    last: Option<Duration>,
    earliest: Duration,
}

impl Clock {
    pub(super) fn new(refresh_mhz: i32) -> Self {
        Self {
            period: Duration::from_nanos(1_000_000_000_000 / refresh_mhz.max(1) as u64),
            last: None,
            earliest: Duration::ZERO,
        }
    }

    pub fn period(&self) -> Duration {
        self.period
    }

    pub fn reset(&mut self) {
        self.last = None;
    }

    pub fn presented(&mut self, stamp: Duration) {
        self.rebase(now(), stamp);
    }

    fn rebase(&mut self, now: Duration, stamp: Duration) {
        // A slightly early IRQ still identifies an occupied scanout slot.
        // A broken timestamp must not move the phase of the previous flip.
        if !stamp.is_zero()
            && stamp.saturating_sub(now) < self.period
            && self.last.is_none_or(|last| stamp > last)
        {
            self.last = Some(stamp);
            self.earliest = stamp + self.period;
        }
    }

    // Keep native animation samples and KMS timestamps in CLOCK_MONOTONIC
    // throughout. Scheduling deadlines remain std::time::Instant.
    pub fn target(&self, now: Duration) -> Option<Duration> {
        if now.saturating_sub(self.last?) > MAX_AGE {
            return None;
        }
        if now < self.earliest {
            return Some(self.earliest);
        }
        let phase = (now - self.earliest).as_nanos() % self.period.as_nanos();
        Some(now + (self.period - Duration::from_nanos(phase as u64)))
    }

    // Reserve at controller acceptance, before retiring any renderer work.
    pub fn reserve(&mut self, now: Duration) {
        if let Some(slot) = self.target(now) {
            self.earliest = slot + self.period;
        }
    }

    // Compare refresh slots, not exact timestamps. The IRQ and the rounded
    // mode period can disagree slightly even when the frame was on time.
    pub fn consumed(&self, sample: Duration, stamp: Duration) -> bool {
        self.last.is_some_and(|last| stamp > last) && sample.saturating_sub(stamp) < self.period / 2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn different_recording_times_share_a_pose_until_submission_reserves_it() {
        let ms = Duration::from_millis;
        let flip = ms(100);
        let mut fast = Clock::new(120_000);
        let mut slow = Clock::new(60_000);
        fast.rebase(ms(103), flip);
        slow.rebase(ms(104), flip);
        let interval = Duration::from_nanos(8_333_333);
        assert_eq!(fast.target(ms(103)), Some(flip + interval));
        assert_eq!(fast.target(ms(107)), Some(flip + interval));
        fast.reserve(ms(107));
        assert_eq!(fast.target(ms(107)), Some(flip + 2 * interval));
        assert_eq!(fast.target(ms(111)), Some(flip + 2 * interval));
        assert_eq!(fast.target(ms(135)), Some(flip + 5 * interval));
        assert_eq!(slow.target(ms(135)), Some(flip + 6 * interval));
    }

    #[test]
    fn late_acceptance_and_early_irqs_cannot_duplicate_a_sample() {
        let ms = Duration::from_millis;
        let mut clock = Clock::new(100_000);
        clock.rebase(ms(100), ms(101));
        assert_eq!(clock.target(ms(100)), Some(ms(111)));
        clock.reserve(ms(113));
        assert_eq!(clock.target(ms(113)), Some(ms(131)));
        assert!(!clock.consumed(ms(131), ms(122)));
        assert!(clock.consumed(ms(131), ms(130)));
        clock.rebase(ms(134), ms(131));
        assert_eq!(clock.target(ms(134)), Some(ms(141)));
        assert_eq!(clock.target(ms(141)), Some(ms(151)));
    }

    #[test]
    fn stale_or_regressing_samples_cannot_move_the_grid() {
        let ms = Duration::from_millis;
        let mut clock = Clock::new(100_000);
        clock.rebase(ms(100), ms(100));
        clock.reserve(ms(109));
        clock.rebase(ms(109), ms(96));
        assert_eq!(clock.target(ms(109)), Some(ms(120)));
        clock.reserve(ms(109));
        assert_eq!(clock.target(ms(111)), Some(ms(130)));
        clock.reserve(ms(341));
        let slot = clock.target(ms(342)).unwrap();
        assert_eq!(slot, ms(360));
        assert!(clock.consumed(slot, ms(360)));
        assert_eq!(clock.target(ms(3_600_100)), None);
        clock.rebase(ms(3_600_101), ms(3_600_099));
        assert_eq!(clock.target(ms(3_600_101)), Some(ms(3_600_109)));
        clock.reset();
        clock.reserve(ms(142));
        assert_eq!(clock.target(ms(143)), None);
        clock.rebase(ms(144), ms(244));
        assert_eq!(clock.target(ms(145)), None);
    }
}
