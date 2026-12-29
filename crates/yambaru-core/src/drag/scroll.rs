use std::time::Duration;

use super::{Hit, Sample};
use crate::WorkspaceId;
use crate::geometry::Point;
use crate::layout::{Layout, Mode};

const FRAME: Duration = Duration::from_millis(16);
const MAX_STEP: Duration = Duration::from_millis(32);
const SPEED: u64 = 640;
const UNITS: u64 = 1_000_000_000;

// A move scrolls the destination strip, not the strip the grab came from.
fn direction(sample: Sample<'_>, point: Point) -> i32 {
    let work = sample.head.work;
    if !work.contains(point) || matches!(sample.hit, Hit::Indicator(_) | Hit::Blocked) {
        return 0;
    }
    let (offset, extent) = match sample.head.active.mode {
        Mode::Scroll => (point.x.abs_diff(work.origin.x), work.size.width()),
        Mode::Vertical => (point.y.abs_diff(work.origin.y), work.size.height()),
        _ => return 0,
    };
    let margin = extent.div_ceil(4).min(32);
    if offset < margin {
        -1
    } else if offset >= extent - margin {
        1
    } else {
        0
    }
}

/// Cumulative offset from the canonical strip, not the preceding projection.
/// Dropping it needs no inverse pan, even after clamping at either endpoint.
#[derive(Debug, Default)]
pub(super) struct Scroll {
    workspace: Option<WorkspaceId>,
    direction: i32,
    fraction: u64,
    pub delta: i32,
}

impl Scroll {
    pub fn edge(
        &mut self,
        layout: &Layout,
        sample: Sample<'_>,
        point: Point,
        elapsed: Duration,
    ) -> Option<Duration> {
        let head = sample.head;
        if self.workspace != Some(head.active.id) {
            *self = Self {
                workspace: Some(head.active.id),
                ..Self::default()
            };
        }
        let direction = direction(sample, point);
        let dwelling = self.direction == direction;
        if !dwelling {
            self.direction = direction;
            self.fraction = 0;
        }
        if direction == 0 {
            return None;
        }
        let limit = layout.clamp_pan(
            head.head.area,
            if direction > 0 { i32::MAX } else { i32::MIN },
        )?;
        if dwelling {
            let distance = elapsed.min(MAX_STEP).as_nanos() as u64 * SPEED + self.fraction;
            let step = (distance / UNITS) as i32;
            self.fraction = distance % UNITS;
            self.delta = if direction > 0 {
                self.delta.saturating_add(step).min(limit)
            } else {
                self.delta.saturating_sub(step).max(limit)
            };
        }
        if self.delta == limit {
            self.fraction = 0;
            None
        } else {
            sample.at.checked_add(FRAME)
        }
    }
}
