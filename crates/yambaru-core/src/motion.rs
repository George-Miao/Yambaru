//! Presentation motion for one placement on one output. The session supplies
//! monotonic time and the last shown sample, not a queued or predicted frame.
//! No sample changes the placement's layout, configure or input authority.

use std::time::Duration;

use crate::geometry::{Point, Rect, Size};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Stable,
    Open,
    Move,
    Resize,
    Expand,
    Settle,
    Close,
}

/// Unset durations use the desktop's physical springs or opening/closing
/// curves. An explicit millisecond duration selects the timed transition
/// for just that event. In particular, zero is different from unset.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Timing {
    open: Option<u16>,
    movement: Option<u16>,
    resize: Option<u16>,
    close: Option<u16>,
    settle: Option<u16>,
}

// Critically damped unit mass, from rest. The deadline is the decay
// envelope at epsilon = 0.0001, not a number of rendered frames.
const DECAY: f64 = 4. * std::f64::consts::LN_10;

fn spring_duration(stiffness: f64) -> Duration {
    Duration::from_secs_f64(DECAY / stiffness.sqrt())
}

impl Timing {
    pub const REDUCED: Self = Self {
        open: Some(0),
        movement: Some(0),
        resize: Some(0),
        close: Some(0),
        settle: Some(0),
    };

    /// Each duration is in milliseconds, at most two seconds. Zero disables
    /// just that transition, including any associated shader phase.
    pub fn new(open: u16, movement: u16, resize: u16, close: u16, settle: u16) -> Option<Self> {
        Self::configured(
            Some(open),
            Some(movement),
            Some(resize),
            Some(close),
            Some(settle),
        )
    }

    pub fn configured(
        open: Option<u16>,
        movement: Option<u16>,
        resize: Option<u16>,
        close: Option<u16>,
        settle: Option<u16>,
    ) -> Option<Self> {
        [open, movement, resize, close, settle]
            .into_iter()
            .flatten()
            .all(|ms| ms <= 2000)
            .then_some(Self {
                open,
                movement,
                resize,
                close,
                settle,
            })
    }

    pub fn open_ms(self) -> u16 {
        self.open.unwrap_or(150)
    }

    pub fn move_ms(self) -> u16 {
        millis(self.duration(Event::Move))
    }

    pub fn resize_ms(self) -> u16 {
        millis(self.duration(Event::Resize))
    }

    pub fn close_ms(self) -> u16 {
        self.close.unwrap_or(150)
    }

    pub fn settle_ms(self) -> u16 {
        millis(self.duration(Event::Settle))
    }

    fn configured_ms(self, event: Event) -> Option<u16> {
        match event {
            Event::Stable => Some(0),
            Event::Open => self.open,
            Event::Move => self.movement,
            Event::Resize | Event::Expand => self.resize,
            Event::Settle => self.settle,
            Event::Close => self.close,
        }
    }

    fn duration(self, event: Event) -> Duration {
        match self.configured_ms(event) {
            Some(ms) => Duration::from_millis(ms.into()),
            None if matches!(event, Event::Open | Event::Close) => Duration::from_millis(150),
            None => spring_duration(800.),
        }
    }

    /// Workspace switches have a stiffer spring than window movement. A
    /// timed keyboard switch follows move_ms; a gesture follows settle_ms.
    pub fn workspace(self, gesture: bool) -> WorkspaceTiming {
        let ms = if gesture { self.settle } else { self.movement };
        WorkspaceTiming(ms)
    }
}

fn millis(duration: Duration) -> u16 {
    duration.as_micros().div_ceil(1000) as u16
}

#[derive(Clone, Copy, Debug)]
pub struct WorkspaceTiming(Option<u16>);

impl WorkspaceTiming {
    pub fn disabled(self) -> bool {
        self.0 == Some(0)
    }

    pub fn phase(self, elapsed: Duration) -> f64 {
        let duration = self.0.map_or_else(
            || spring_duration(1000.),
            |ms| Duration::from_millis(ms.into()),
        );
        if elapsed >= duration {
            return 1.;
        }
        let t = elapsed.div_duration_f64(duration);
        if self.0.is_some() {
            damped(t, 6.)
        } else {
            spring(t)
        }
    }
}

/// Fit this slot once against the current viewport for both paint and input.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    pub slot: Rect,
    pub opacity: f32,
    pub event: Event,

    /// Linear phase for event hooks. Geometry and opacity are already eased.
    pub progress: f32,

    /// One exact eased sample for the body, clip and projected content.
    pub phase: f64,
    pub elapsed: Duration,

    /// Only active samples need another frame. An inactive transparent sample
    /// ends the lifetime of the outgoing image.
    pub active: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Motion {
    from: Rect,
    to: Rect,
    opacity: f32,
    event: Event,
    start: Duration,
    duration: Duration,
    timed: bool,
}

impl Motion {
    pub fn open(slot: Rect, now: Duration, timing: Timing) -> Self {
        Self {
            from: slot,
            to: slot,
            opacity: 0.0,
            event: Event::Open,
            start: now,
            duration: timing.duration(Event::Open),
            timed: timing.open.is_some(),
        }
    }

    /// Direct manipulation bypasses interpolation, including any pending fade.
    pub fn track(slot: Rect) -> Self {
        Self {
            from: slot,
            to: slot,
            opacity: 1.0,
            event: Event::Stable,
            start: Duration::ZERO,
            duration: Duration::ZERO,
            timed: true,
        }
    }

    pub fn retarget(&mut self, shown: Sample, slot: Rect, now: Duration, timing: Timing) {
        let event = if shown.slot.size != slot.size {
            Event::Resize
        } else if shown.slot != slot {
            Event::Move
        } else {
            Event::Open
        };
        self.target(shown, slot, now, timing, event);
    }

    /// Animate entering or leaving fullscreen from the confirmed edges. The
    /// application can acknowledge its new size at any point in this motion.
    pub fn expand(shown: Sample, slot: Rect, now: Duration, timing: Timing) -> Self {
        Self {
            from: shown.slot,
            to: slot,
            opacity: shown.opacity,
            event: Event::Expand,
            start: now,
            duration: timing.duration(Event::Expand),
            timed: timing.resize.is_some(),
        }
    }

    pub fn destination(&self) -> Rect {
        self.to
    }

    /// Start from the confirmed direct pose on release, not the last pointer
    /// request, which may never have reached the screen.
    pub fn settle(&mut self, shown: Sample, slot: Rect, now: Duration, timing: Timing) {
        self.target(shown, slot, now, timing, Event::Settle);
    }

    fn target(&mut self, shown: Sample, slot: Rect, now: Duration, timing: Timing, event: Event) {
        if self.to == slot && self.event != Event::Close {
            if timing.duration(self.event).is_zero() {
                *self = Self::track(slot);
            }
            return;
        }
        if shown.slot == slot && shown.opacity == 1.0 {
            *self = Self::track(slot);
            return;
        }
        *self = Self {
            from: shown.slot,
            to: slot,
            opacity: shown.opacity,
            event,
            start: now,
            duration: timing.duration(event),
            timed: timing.configured_ms(event).is_some(),
        };
    }

    /// Fade only a compositor-owned image at its last confirmed position.
    pub fn close(&mut self, shown: Sample, now: Duration, timing: Timing) {
        let duration = timing.duration(Event::Close);
        if self.event == Event::Close && !duration.is_zero() {
            return;
        }
        *self = Self {
            from: shown.slot,
            to: shown.slot,
            opacity: shown.opacity,
            event: Event::Close,
            timed: timing.close.is_some(),
            start: now,
            duration: if shown.opacity == 0.0 {
                Duration::ZERO
            } else {
                duration
            },
        };
    }

    pub fn sample(&self, now: Duration) -> Sample {
        let elapsed = now.saturating_sub(self.start);
        let opacity = if self.event == Event::Close { 0.0 } else { 1.0 };
        if elapsed >= self.duration {
            return Sample {
                slot: self.to,
                opacity,
                event: Event::Stable,
                progress: 1.0,
                phase: 1.,
                elapsed: self.duration,
                active: false,
            };
        }

        let t = elapsed.div_duration_f64(self.duration);
        let (slot, phase) = if !self.timed {
            let phase = match self.event {
                Event::Open => 1. - (-10. * t).exp2(),
                Event::Close => t * (2. - t),
                _ => spring(t),
            };
            (blend(self.from, self.to, phase), phase)
        } else if matches!(self.event, Event::Settle | Event::Expand) {
            let phase = match self.event {
                Event::Settle => damped(t, 8.),
                _ => damped(t, 6.),
            };
            (blend(self.from, self.to, phase), phase)
        } else if self.from == self.to {
            (self.to, t * t * (3.0 - 2.0 * t))
        } else {
            // Preserve exact smoothstep ties, even for nonbinary phases.
            let n = elapsed.as_nanos() as i128;
            let d = self.duration.as_nanos() as i128;
            let weight = n * n * (3 * d - 2 * n);
            let unit = d * d * d;
            let slot = interpolate(self.from, self.to, weight, unit);
            (slot, weight as f64 / unit as f64)
        };
        Sample {
            slot,
            opacity: self.opacity + (opacity - self.opacity) * phase as f32,
            event: self.event,
            progress: (t as f32).min(1.0_f32.next_down()),
            phase,
            elapsed,
            active: true,
        }
    }
}

fn step(x: f64) -> f64 {
    1. - (1. + x) * (-x).exp()
}

fn spring(progress: f64) -> f64 {
    step(DECAY * progress)
}

fn damped(progress: f64, rate: f64) -> f64 {
    step(rate * progress) / step(rate)
}

/// Move the viewport and its window on the same rounded logical edges.
pub fn blend(from: Rect, to: Rect, phase: f64) -> Rect {
    if from == to {
        return to;
    }
    const UNIT: i128 = 1 << 53;
    let weight = (phase.clamp(0., 1.) * UNIT as f64).round() as i128;
    interpolate(from, to, weight, UNIT)
}

fn interpolate(from: Rect, to: Rect, weight: i128, unit: i128) -> Rect {
    // Round shared absolute edges only once, with ties toward positive
    // infinity. Deltas below 2^33 times at most (2_000_000_000 ns)^3 fit in
    // i128.
    let edge =
        |a: i64, b: i64| a + ((i128::from(b - a) * weight + unit / 2).div_euclid(unit)) as i64;
    let x = edge(from.origin.x.into(), to.origin.x.into());
    let y = edge(from.origin.y.into(), to.origin.y.into());
    let width = edge(from.right(), to.right()) - x;
    let height = edge(from.bottom(), to.bottom()) - y;
    Rect {
        origin: Point {
            x: x as i32,
            y: y as i32,
        },
        size: Size::new(width as u32, height as u32)
            .expect("shared edge interpolation preserves positive signed extents"),
    }
}

#[cfg(test)]
mod tests;
