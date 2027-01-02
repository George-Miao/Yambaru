//! Each output generation has its own flip history. Read the monotonic clock
//! only to expire idle samples, never to time a frame or schedule a repaint.

use std::cell::RefCell;
use std::time::Duration;

use rustix::time::{ClockId, clock_gettime};
use smithay::output::Output;
use yambaru_render::Frame;

const WINDOW: usize = 32;
const IDLE: Duration = Duration::from_secs(1);

/// Latest confirmed Vulkan frame, in microseconds. A missing stage did not
/// run or could not be measured. GPU time excludes the packed host transfer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameCost {
    pub gbm: bool,
    pub gpu_us: Option<u32>,
    pub readback_us: Option<u32>,
    pub scanout_copy_us: Option<u32>,
}

fn micros(duration: Duration) -> u32 {
    duration.as_micros().min(u128::from(u32::MAX)) as u32
}

impl FrameCost {
    pub(super) fn scanout(gpu: Option<Duration>) -> Self {
        Self {
            gbm: true,
            gpu_us: gpu.map(micros),
            ..Default::default()
        }
    }

    pub(super) fn measured(frame: &Frame, copy: Option<Duration>) -> Self {
        let mut cost = Self {
            gbm: frame.scanout().is_some(),
            scanout_copy_us: copy.map(micros),
            ..Default::default()
        };
        // Never reject an accepted KMS commit because timestamps failed.
        if let Ok(Some((total, readback))) = frame.gpu_times() {
            cost.gpu_us = Some(micros(total.saturating_sub(readback.unwrap_or_default())));
            cost.readback_us = readback.map(micros);
        }
        cost
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameTiming {
    pub cost: FrameCost,
    intervals: [u32; WINDOW - 1],
    count: usize,
}

impl FrameTiming {
    /// Confirmed intervals, oldest first, including the gap before motion.
    pub fn flip_intervals_us(&self) -> &[u32] {
        &self.intervals[..self.count]
    }
}

#[derive(Default)]
struct History {
    stamps: [Duration; WINDOW],
    cost: FrameCost,
    newest: usize,
    len: usize,
    run: usize,
    moving: bool,

    #[cfg(all(test, feature = "test-input"))]
    manual_now: Option<Duration>,
}

impl History {
    fn ago(&self, flips: usize) -> Duration {
        self.stamps[(self.newest + WINDOW - flips) % WINDOW]
    }

    fn push(&mut self, stamp: Duration, moving: bool) {
        if self.len > 0 && stamp <= self.ago(0) {
            self.len = 0;
        }
        while self.len > 0 && stamp - self.ago(self.len - 1) >= IDLE {
            self.len -= 1;
        }
        self.newest = (self.newest + 1) % WINDOW;
        self.stamps[self.newest] = stamp;
        self.len = (self.len + 1).min(WINDOW);
        // A new animation starts on its first confirmed flip, not the last
        // repaint of an idle desktop. Keep the full history for profiling.
        // Never classify a long interval within a run as idle.
        self.run = if moving && !self.moving {
            1
        } else {
            (self.run + 1).min(self.len)
        };
        self.moving = moving;
    }

    fn timing(&self) -> FrameTiming {
        let mut timing = FrameTiming {
            cost: self.cost,
            count: self.len.saturating_sub(1),
            ..Default::default()
        };
        for i in 0..timing.count {
            let end = timing.count - i - 1;
            timing.intervals[i] = (self.ago(end) - self.ago(end + 1)).subsec_micros();
        }
        timing
    }

    fn recent(&self, now: Duration) -> bool {
        self.len > 0 && now.checked_sub(self.ago(0)).is_some_and(|age| age < IDLE)
    }

    fn now(&self) -> Duration {
        #[cfg(all(test, feature = "test-input"))]
        if let Some(now) = self.manual_now {
            return now;
        }
        Duration::try_from(clock_gettime(ClockId::Monotonic)).expect("monotonic clock")
    }

    fn fps(&self, now: Duration) -> Option<u32> {
        if self.run < 2 || !self.recent(now) {
            return None;
        }
        // Count intervals, not timestamps. A missed vblank increases elapsed
        // time without adding a frame. The entire window is under one second.
        let intervals = self.run - 1;
        let elapsed = (self.ago(0) - self.ago(intervals)).subsec_nanos() as u64;
        let fps = (intervals as u64 * 1_000_000_000 + elapsed / 2) / elapsed;
        Some(fps as u32)
    }
}

pub(super) fn record(output: &Output, measured: Option<Duration>, cost: FrameCost, moving: bool) {
    let Some(stamp) = measured else {
        // Never bridge an unmeasured flip with a later vblank interval.
        return reset_fps(output);
    };
    let mut history = output
        .user_data()
        .get_or_insert(RefCell::<History>::default)
        .borrow_mut();
    history.push(stamp, moving);
    history.cost = cost;
}

pub(super) fn complete(
    output: &Output,
    pending: &mut Option<(u64, FrameCost)>,
    shown: Option<u64>,
    frame: u64,
    duration: Duration,
) {
    let cost = FrameCost::scanout(Some(duration));
    if let Some((id, next)) = pending
        && *id == frame
    {
        *next = cost;
    } else if shown == Some(frame)
        && let Some(history) = output.user_data().get::<RefCell<History>>()
    {
        let mut history = history.borrow_mut();
        if history.len > 0 {
            history.cost = cost;
        }
    }
}

pub(in crate::session) fn reset_fps(output: &Output) {
    if let Some(history) = output.user_data().get::<RefCell<History>>() {
        history.borrow_mut().len = 0;
    }
}

// The first confirmed frame can have stage costs but no preceding interval.
// Read the clock once so all fields expire together.
pub(super) fn snapshot(output: &Output) -> (Option<u32>, Option<FrameTiming>) {
    let Some(history) = output.user_data().get::<RefCell<History>>() else {
        return (None, None);
    };
    let history = history.borrow();
    let now = history.now();
    let timing = (history.recent(now)
        && (history.len >= 2 || history.cost != FrameCost::default()))
    .then(|| history.timing());
    (history.fps(now), timing)
}

pub(in crate::session) fn fps(output: &Output) -> Option<u32> {
    let history = output.user_data().get::<RefCell<History>>()?.borrow();
    history.fps(history.now())
}

// Renderer fixtures supply a monotonic timeline with an arbitrary origin.
#[cfg(all(test, feature = "test-input"))]
pub(in crate::session) fn sample_fps(output: &Output, stamp: Duration) {
    record(output, Some(stamp), FrameCost::default(), false);
    let history = output.user_data().get::<RefCell<History>>().unwrap();
    history.borrow_mut().manual_now = Some(stamp);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_scanout_cost_only_amends_the_matching_receipt() {
        use smithay::output::{PhysicalProperties, Subpixel};

        let output = Output::new(
            "display".to_owned(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "test".to_owned(),
                model: "test".to_owned(),
            },
        );
        let ms = Duration::from_millis;
        let first = FrameCost::scanout(None);
        record(&output, Some(ms(10)), first, false);
        let mut pending = Some((2, first));
        let timing = || {
            output
                .user_data()
                .get::<RefCell<History>>()
                .unwrap()
                .borrow()
                .timing()
        };
        complete(&output, &mut pending, Some(1), 1, ms(3));
        assert_eq!(timing().cost.gpu_us, Some(3000));
        assert_eq!(pending, Some((2, first)));
        complete(&output, &mut pending, Some(1), 2, ms(4));
        assert_eq!(timing().cost.gpu_us, Some(3000));
        record(&output, Some(ms(18)), pending.take().unwrap().1, false);
        complete(&output, &mut pending, Some(2), 1, ms(5));
        let sample = timing();
        assert_eq!(sample.cost.gpu_us, Some(4000));
        assert_eq!(sample.flip_intervals_us(), &[8000]);
        reset_fps(&output);
        complete(&output, &mut pending, Some(2), 2, ms(6));
        assert_eq!(snapshot(&output), (None, None));
    }

    #[test]
    fn a_stall_counts_once_and_leaves_the_rolling_window() {
        let mut history = History::default();
        let ms = Duration::from_millis;
        history.push(ms(0), false);
        assert_eq!(history.fps(ms(0)), None);
        history.push(ms(10), false);
        history.push(ms(40), false);
        assert_eq!(history.fps(ms(45)), Some(50));
        assert_eq!(history.timing().flip_intervals_us(), &[10_000, 30_000]);
        for i in 1..=80 {
            history.push(ms(40 + i * 10), false);
        }
        assert_eq!(history.fps(ms(840)), Some(100));
        history.push(ms(865), false);
        let timing = history.timing();
        assert_eq!(&timing.flip_intervals_us()[..30], &[10_000; 30]);
        assert_eq!(timing.flip_intervals_us()[30..], [25_000]);
    }

    #[test]
    fn motion_excludes_the_idle_boundary_but_preserves_every_measured_interval() {
        let mut history = History::default();
        let us = Duration::from_micros;
        history.push(us(0), false);
        history.push(us(8_333), false);
        history.push(us(208_333), true);
        assert_eq!(history.fps(us(208_333)), None);
        history.push(us(216_666), true);
        assert_eq!(history.fps(us(216_666)), Some(120));
        history.push(us(283_333), true);
        assert_eq!(history.fps(us(283_333)), Some(27));
        history.push(us(291_666), false);
        assert_eq!(history.fps(us(291_666)), Some(36));
        assert_eq!(
            history.timing().flip_intervals_us(),
            &[8_333, 200_000, 8_333, 66_667, 8_333]
        );
    }

    #[test]
    fn idle_and_discontinuous_timestamps_need_a_new_pair() {
        let mut history = History::default();
        let us = Duration::from_micros;
        history.push(us(0), true);
        history.push(us(8_333), true);
        assert_eq!(history.fps(us(8_334)), Some(120));
        assert_eq!(history.fps(us(1_008_333)), None);
        for stamp in [1_008_333, 1_025_000, 20_000] {
            history.push(us(stamp), true);
            assert_eq!(history.fps(us(stamp)), None);
            history.push(us(stamp + 16_667), true);
            assert_eq!(history.fps(us(stamp + 16_667)), Some(60));
        }
    }

    #[cfg(feature = "test-input")]
    #[test]
    fn lock_revokes_both_output_histories_before_any_cover_flip() {
        use wayland_server::ListeningSocket;

        use crate::session::{Session, Target};

        let dir = tempfile::tempdir().unwrap();
        let listener = ListeningSocket::bind_absolute(dir.path().join("rate")).unwrap();
        let mut session = Session::new(listener, Target::Headless, || {}).unwrap();
        session.state.enable_desktop().unwrap();
        for output in &session.outputs {
            session
                .state
                .connect_workspace(output.id, &output.head, &output.head.name())
                .unwrap();
            sample_fps(&output.head, Duration::ZERO);
        }
        let [fast, slow] = [0, 1].map(|id| session.outputs[id].head.clone());
        sample_fps(&fast, Duration::from_micros(8_333));
        assert_eq!(fps(&fast), Some(120));
        assert_eq!(fps(&slow), None);
        sample_fps(&slow, Duration::from_micros(33_333));
        assert_eq!(fps(&slow), Some(30));
        record(&fast, None, FrameCost::default(), false);
        assert_eq!(fps(&fast), None);
        let stamp = Duration::from_micros(25_000);
        let cost = FrameCost {
            scanout_copy_us: Some(1024),
            ..Default::default()
        };
        record(&fast, Some(stamp), cost, false);
        fast.user_data()
            .get::<RefCell<History>>()
            .unwrap()
            .borrow_mut()
            .manual_now = Some(stamp);
        let (sample, timing) = snapshot(&fast);
        assert_eq!(sample, None);
        let timing = timing.unwrap();
        assert_eq!(timing.flip_intervals_us(), &[] as &[u32]);
        assert_eq!(timing.cost, cost);
        sample_fps(&fast, Duration::from_micros(33_333));
        assert_eq!(fps(&fast), Some(120));
        assert_eq!(fps(&slow), Some(30));
        assert!(session.request_lock());
        assert_eq!(fps(&fast), None);
        assert_eq!(fps(&slow), None);
    }
}
