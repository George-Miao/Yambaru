//! Each output generation has its own flip history. Read the monotonic clock
//! only to expire idle samples, never to time a frame or schedule a repaint.

use std::cell::RefCell;
use std::time::Duration;

use rustix::time::{ClockId, clock_gettime};
use smithay::output::Output;

const WINDOW: usize = 32;
const IDLE: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Sample {
    pub fps: u32,
    pub last_frame_us: u32,
}

#[derive(Default)]
struct History {
    stamps: [Duration; WINDOW],
    newest: usize,
    len: usize,

    #[cfg(all(test, feature = "test-input"))]
    manual_now: Option<Duration>,
}

impl History {
    fn ago(&self, flips: usize) -> Duration {
        self.stamps[(self.newest + WINDOW - flips) % WINDOW]
    }

    fn push(&mut self, stamp: Duration) {
        if self.len > 0 && stamp <= self.ago(0) {
            self.len = 0;
        }
        while self.len > 0 && stamp - self.ago(self.len - 1) >= IDLE {
            self.len -= 1;
        }
        self.newest = (self.newest + 1) % WINDOW;
        self.stamps[self.newest] = stamp;
        self.len = (self.len + 1).min(WINDOW);
    }

    fn sample(&self, now: Duration) -> Option<Sample> {
        if self.len < 2 || now.checked_sub(self.ago(0))? >= IDLE {
            return None;
        }
        // Count intervals, not timestamps. A missed vblank increases elapsed
        // time without adding a frame. The entire window is under one second.
        let intervals = self.len - 1;
        let elapsed = (self.ago(0) - self.ago(intervals)).subsec_nanos() as u64;
        let fps = (intervals as u64 * 1_000_000_000 + elapsed / 2) / elapsed;
        Some(Sample {
            fps: fps as u32,
            last_frame_us: (self.ago(0) - self.ago(1)).subsec_micros(),
        })
    }
}

pub(super) fn record(output: &Output, measured: Option<Duration>) {
    let Some(stamp) = measured else {
        // Never bridge an unmeasured flip with a later vblank interval.
        return reset_fps(output);
    };
    output
        .user_data()
        .get_or_insert(RefCell::<History>::default)
        .borrow_mut()
        .push(stamp);
}

pub(in crate::session) fn reset_fps(output: &Output) {
    if let Some(history) = output.user_data().get::<RefCell<History>>() {
        history.borrow_mut().len = 0;
    }
}

pub(super) fn current(output: &Output) -> Option<Sample> {
    let history = output.user_data().get::<RefCell<History>>()?.borrow();
    #[cfg(all(test, feature = "test-input"))]
    if let Some(now) = history.manual_now {
        return history.sample(now);
    }
    let now = Duration::try_from(clock_gettime(ClockId::Monotonic)).expect("monotonic clock");
    history.sample(now)
}

pub(in crate::session) fn fps(output: &Output) -> Option<u32> {
    current(output).map(|sample| sample.fps)
}

// Renderer fixtures supply a monotonic timeline with an arbitrary origin.
#[cfg(all(test, feature = "test-input"))]
pub(in crate::session) fn sample_fps(output: &Output, stamp: Duration) {
    record(output, Some(stamp));
    let history = output.user_data().get::<RefCell<History>>().unwrap();
    history.borrow_mut().manual_now = Some(stamp);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stall_counts_once_and_leaves_the_rolling_window() {
        let mut history = History::default();
        let ms = Duration::from_millis;
        history.push(ms(0));
        assert_eq!(history.sample(ms(0)), None);
        history.push(ms(10));
        history.push(ms(40));
        assert_eq!(
            history.sample(ms(45)),
            Some(Sample {
                fps: 50,
                last_frame_us: 30_000,
            })
        );
        for i in 1..=80 {
            history.push(ms(40 + i * 10));
        }
        assert_eq!(history.sample(ms(840)).unwrap().fps, 100);
    }

    #[test]
    fn idle_and_discontinuous_timestamps_need_a_new_pair() {
        let mut history = History::default();
        let us = Duration::from_micros;
        history.push(us(0));
        history.push(us(8_333));
        assert_eq!(history.sample(us(8_334)).unwrap().fps, 120);
        assert_eq!(history.sample(us(1_008_333)), None);
        for stamp in [1_008_333, 1_025_000, 20_000] {
            history.push(us(stamp));
            assert_eq!(history.sample(us(stamp)), None);
            history.push(us(stamp + 16_667));
            assert_eq!(history.sample(us(stamp + 16_667)).unwrap().fps, 60);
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
        record(&fast, None);
        assert_eq!(fps(&fast), None);
        sample_fps(&fast, Duration::from_micros(25_000));
        assert_eq!(fps(&fast), None);
        sample_fps(&fast, Duration::from_micros(33_333));
        assert_eq!(fps(&fast), Some(120));
        assert_eq!(fps(&slow), Some(30));
        assert!(session.request_lock());
        assert_eq!(fps(&fast), None);
        assert_eq!(fps(&slow), None);
    }
}
