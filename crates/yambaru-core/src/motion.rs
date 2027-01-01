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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timing {
    open: u16,
    movement: u16,
    resize: u16,
    close: u16,
    settle: u16,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            open: 160,
            movement: 180,
            resize: 200,
            close: 140,
            settle: 280,
        }
    }
}

impl Timing {
    pub const REDUCED: Self = Self {
        open: 0,
        movement: 0,
        resize: 0,
        close: 0,
        settle: 0,
    };

    /// Each duration is in milliseconds, at most two seconds. Zero disables
    /// just that transition, including any associated shader phase.
    pub fn new(open: u16, movement: u16, resize: u16, close: u16, settle: u16) -> Option<Self> {
        [open, movement, resize, close, settle]
            .into_iter()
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
        self.open
    }

    pub fn move_ms(self) -> u16 {
        self.movement
    }

    pub fn resize_ms(self) -> u16 {
        self.resize
    }

    pub fn close_ms(self) -> u16 {
        self.close
    }

    pub fn settle_ms(self) -> u16 {
        self.settle
    }

    fn duration(self, event: Event) -> Duration {
        let ms = match event {
            Event::Stable => 0,
            Event::Open => self.open,
            Event::Move => self.movement,
            Event::Resize | Event::Expand => self.resize,
            Event::Settle => self.settle,
            Event::Close => self.close,
        };
        Duration::from_millis(ms.into())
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
                elapsed: self.duration,
                active: false,
            };
        }

        let t = elapsed.div_duration_f64(self.duration);
        let (slot, phase) = if matches!(self.event, Event::Settle | Event::Expand) {
            let phase = match self.event {
                Event::Settle => damped(t, 8.),
                _ => glide(t),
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
            elapsed,
            active: true,
        }
    }
}

/// A quick initial response and a soft landing without overshoot. Sampling
/// by elapsed fraction keeps the motion independent of the display rate.
pub fn glide(progress: f64) -> f64 {
    damped(progress.clamp(0., 1.), 6.)
}

fn damped(progress: f64, rate: f64) -> f64 {
    let step = |x: f64| 1. - (1. + x) * (-x).exp();
    step(rate * progress) / step(rate)
}

/// Move the viewport and its window on the same rounded logical edges.
pub fn glide_clip(from: Rect, to: Rect, progress: f32) -> Rect {
    if from == to {
        return to;
    }
    blend(from, to, glide(progress.into()))
}

fn blend(from: Rect, to: Rect, phase: f64) -> Rect {
    const UNIT: i128 = 1 << 53;
    let weight = (phase * UNIT as f64).round() as i128;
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
