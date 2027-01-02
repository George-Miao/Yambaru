//! Fixture-only sampling. Retain a fixed rolling window, never client data.

use std::collections::VecDeque;
use std::io;
use std::time::{Duration, Instant};

use rustix::time::{ClockId, clock_gettime};
use yambaru_render::{Frame, Target};

use super::super::TestInput;
use super::{Capture, Pipeline, Session, Stamp};

const WINDOW: usize = 1024;

/// Durations are [p50, p99] in microseconds over the most recent 1,024
/// observations. Frame and miss counts cover the cohort since reset;
/// input and GPU counts report the observations retained for percentiles.
#[derive(Debug, Clone, Copy)]
pub struct FrameMetrics {
    pub samples: u64,
    pub input_samples: usize,
    pub gpu_samples: usize,
    pub missed: u64,
    pub input_delay_us: [u64; 2],
    pub prepare_us: [u64; 2],
    pub record_us: [u64; 2],
    pub submit_us: [u64; 2],
    pub gpu_us: Option<[u64; 2]>,
}

#[derive(Default)]
struct Series(VecDeque<u64>);

impl Series {
    fn add(&mut self, duration: Duration) {
        if self.0.len() == WINDOW {
            self.0.pop_front();
        }
        self.0.push_back(duration.as_micros() as u64);
    }

    fn percentiles(&self) -> [u64; 2] {
        if self.0.is_empty() {
            return [0; 2];
        }
        let mut samples: Vec<_> = self.0.iter().copied().collect();
        samples.sort_unstable();
        [50, 99].map(|p| samples[(samples.len() * p).div_ceil(100) - 1])
    }
}

#[derive(Default)]
pub(super) struct Trace {
    start: Option<Instant>,
    deadline: Option<Instant>,
    successor: Option<(Target, Instant, bool)>,
    last: Option<(Target, Stamp)>,
    samples: u64,
    missed: u64,
    input: Series,
    prepare: Series,
    record: Series,
    submit: Series,
    gpu: Series,
}

impl Trace {
    pub fn started(&mut self, start: Instant) {
        self.start = Some(start);
    }

    pub fn submitted(&mut self, frame: &Frame, deferred: bool) -> io::Result<()> {
        let times = frame.timings;
        assert_eq!(times.thread, std::thread::current().id());
        self.prepare
            .add(times.submitted - self.start.take().unwrap() - times.record - times.submit);
        self.record.add(times.record);
        self.submit.add(times.submit);
        if !deferred && let Some(duration) = frame.gpu_time().map_err(io::Error::other)? {
            self.completed(duration);
        }
        self.deadline = Some(frame.deadline);
        self.samples += 1;
        Ok(())
    }

    pub fn completed(&mut self, duration: Duration) {
        self.gpu.add(duration);
    }

    // A direct presentation is a real frame, not a GPU timing sample.
    pub fn direct(&mut self, deadline: Instant) {
        self.deadline = Some(deadline);
        self.samples += 1;
    }

    pub fn flipped(
        &mut self,
        refresh: Duration,
        target: Target,
        stamp: Stamp,
        following: Option<Target>,
        measured: bool,
    ) {
        let now = Instant::now();
        let deadline = self.deadline.take().unwrap();
        let missed = match self.successor.take() {
            // An overlapping render's first opportunity is the vblank after
            // its predecessor. Event dispatch latency is not a skipped flip.
            Some((next, at, previous)) if next == target => (previous && measured)
                .then(|| skipped(self.last.unwrap().1, stamp, refresh))
                .flatten()
                .unwrap_or_else(|| now.duration_since(at) > refresh),
            _ => now.duration_since(deadline) > refresh,
        };
        self.missed += u64::from(missed);
        self.successor = following.map(|next| (next, now, measured));
        self.last = Some((target, stamp));
    }
}

fn skipped(previous: Stamp, current: Stamp, refresh: Duration) -> Option<bool> {
    // Synchronous DRM completions carry a sequence independently of the
    // stronger presentation guarantees advertised to Wayland clients.
    if !previous.variable && !current.variable {
        let delta = (current.sequence as u32).wrapping_sub(previous.sequence as u32);
        if (1..=i32::MAX as u32).contains(&delta) {
            return Some(delta > 1);
        }
    }
    if current.time > previous.time {
        // Round to the nearest refresh when only the presentation clock
        // is available. Kernel timestamps can be quantized to microseconds.
        return Some(current.time - previous.time > refresh + refresh / 2);
    }
    None
}

#[test]
fn confirmed_successors_use_the_output_clock_even_at_sequence_wrap() {
    use wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind;

    let stamp = |sequence, us| Stamp {
        time: Duration::from_micros(us),
        sequence,
        flags: Kind::empty(),
        variable: false,
    };
    let refresh = Duration::from_nanos(8_333_333);
    let previous = stamp(u32::MAX.into(), 0);
    assert_eq!(skipped(previous, stamp(0, 8_334), refresh), Some(false));
    assert_eq!(skipped(previous, stamp(1, 16_667), refresh), Some(true));
    assert_eq!(skipped(stamp(0, 0), stamp(0, 8_334), refresh), Some(false));
}

impl Pipeline {
    pub(in crate::session) fn input(&mut self, input: TestInput) {
        let TestInput::Motion(x, y, time) = input else {
            return;
        };
        let now = clock_gettime(ClockId::Monotonic);
        let ms = (now.tv_sec * 1_000 + now.tv_nsec / 1_000_000) as u32;
        for head in &mut self.heads {
            let origin = head.output.current_location().to_f64();
            let size = crate::session::render::upright_mode(&head.output)
                .unwrap()
                .size
                .to_f64()
                .to_logical(head.output.current_scale().fractional_scale());
            if smithay::utils::Rectangle::new(origin, size).contains((x, y)) {
                // The source timestamp is a wrapping millisecond count. The
                // result includes up to one millisecond of source quantization.
                let elapsed = Duration::from_millis(ms.wrapping_sub(time).into())
                    + Duration::from_nanos((now.tv_nsec % 1_000_000) as u64);
                head.trace.input.add(elapsed);
            }
        }
    }
}

impl Session {
    /// Real primary accepted by the native controller, before processing its
    /// flip.
    pub fn pending_primary(&self, id: usize) -> Option<Target> {
        let head = self.gpu.as_ref()?.heads.iter().find(|head| head.id == id)?;
        head.queue
            .submitted()
            .filter(|_| head.queue.submitted_frame().is_none())
    }

    /// A completed submission ready for a controller decision, without
    /// readback.
    pub fn pending_target(&self, id: usize) -> Option<Target> {
        self.gpu_frame(id).map(|frame| frame.target)
    }

    /// A cohort can start or finish only after all scheduled display work
    /// drains and the controller consumes any outstanding capture.
    pub fn metrics_ready(&self) -> bool {
        !self.state.redraw_pending()
            && self.gpu.as_ref().is_some_and(|gpu| {
                !gpu.heads.is_empty()
                    && gpu.retiring.is_empty()
                    && matches!(gpu.capture, Capture::Idle)
                    && gpu.feed.is_none()
                    && gpu.mirrors.is_empty()
                    && gpu.outputs_idle()
                    && gpu.deadline().is_none()
            })
    }

    /// Start a measurement cohort only between frames on every head. This
    /// neither acknowledges a pending submission nor forgets the last flip.
    pub fn reset_metrics(&mut self) -> bool {
        if !self.metrics_ready() {
            return false;
        }
        let gpu = self.gpu.as_mut().expect("idle GPU cohort");
        for head in &mut gpu.heads {
            // Keep the warm storage and all scheduling/flip state.
            let trace = &mut head.trace;
            trace.samples = 0;
            trace.missed = 0;
            trace.input.0.clear();
            trace.prepare.0.clear();
            trace.record.0.clear();
            trace.submit.0.clear();
            trace.gpu.0.clear();
        }
        true
    }

    /// Last matching scanout event, including the measured clock and MSC.
    pub fn last_flip(&self, id: usize) -> Option<(Target, Duration, u64, u32)> {
        let (target, stamp) = self
            .gpu
            .as_ref()?
            .heads
            .iter()
            .find(|head| head.id == id)?
            .trace
            .last?;
        Some((target, stamp.time, stamp.sequence, stamp.flags.bits()))
    }

    pub fn metrics(&self, id: usize) -> Option<FrameMetrics> {
        let trace = &self
            .gpu
            .as_ref()?
            .heads
            .iter()
            .find(|head| head.id == id)?
            .trace;
        Some(FrameMetrics {
            samples: trace.samples,
            input_samples: trace.input.0.len(),
            gpu_samples: trace.gpu.0.len(),
            missed: trace.missed,
            input_delay_us: trace.input.percentiles(),
            prepare_us: trace.prepare.percentiles(),
            record_us: trace.record.percentiles(),
            submit_us: trace.submit.percentiles(),
            gpu_us: (!trace.gpu.0.is_empty()).then(|| trace.gpu.percentiles()),
        })
    }
}
