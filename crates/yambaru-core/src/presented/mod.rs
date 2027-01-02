//! Per-window XDG configure history and per-output presentation. The session
//! owns one `Surface` for the lifetime of a window generation. Synchronize it
//! after each control change and retire each output generation on teardown.
//! Plans are replaceable until submitted; only confirmed presentation changes
//! the transform used for input.
//!
//! Coordinates are logical throughout. The adapter supplies effective XDG
//! window geometry in surface-local units after buffer scale and viewport, not
//! a buffer's pixel dimensions or an assumed response to a size hint.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::time::Duration;

use crate::control::{Control, Feedback, Lifetime, Role, Target, View};
use crate::geometry::{PixelRect, Point, Rect, Scale, Size};
use crate::layout::Expansion;
use crate::{Desktop, OutputId, WindowId};

/// A confirmed window body in logical space, before viewport clipping.
/// Letterboxing can leave a fractional edge even at integer output scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Body([f64; 4]);

impl From<Rect> for Body {
    fn from(slot: Rect) -> Self {
        Self([
            slot.origin.x.into(),
            slot.origin.y.into(),
            slot.right() as f64,
            slot.bottom() as f64,
        ])
    }
}

impl Body {
    pub fn blend(self, target: Self, phase: f64) -> Self {
        if phase <= 0. {
            return self;
        }
        if phase >= 1. {
            return target;
        }
        Self(std::array::from_fn(|i| {
            (target.0[i] - self.0[i]).mul_add(phase, self.0[i])
        }))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sizing {
    /// Center and contain a resting client, preserving its aspect ratio.
    Contain,
    /// Attach the four edges of a new buffer to the moving window.
    Stretch(Body),
}

/// A rigid displacement on the output's sampling grid. Keep it separate
/// from the local fit: moving a snapped texel is not the same as snapping
/// a translated logical edge, particularly at half-pixel ties.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Translation {
    pub area: Rect,
    pub scale: Scale,

    /// Physical extent of the stationary viewport, clipped to the framebuffer.
    pub size: Size,

    pub pixels: Point,
}

impl Translation {
    pub fn logical(self) -> (f64, f64) {
        let scale = f64::from(self.scale.units()) / 120.;
        (
            f64::from(self.pixels.x) / scale,
            f64::from(self.pixels.y) / scale,
        )
    }

    /// A page may end between physical pixels. Its flush body edges meet
    /// the actual seam; interior contours and the sampling transform do not
    /// stretch to absorb the rounding error.
    pub fn contour(self, [l, t, r, b]: [f64; 4]) -> [f64; 4] {
        let (dx, dy) = self.logical();
        let scale = f64::from(self.scale.units()) / 120.;
        let right = if r == self.area.right() as f64 {
            f64::from(self.area.origin.x)
                + (f64::from(self.size.width()) + f64::from(self.pixels.x)) / scale
        } else {
            r + dx
        };
        let bottom = if b == self.area.bottom() as f64 {
            f64::from(self.area.origin.y)
                + (f64::from(self.size.height()) + f64::from(self.pixels.y)) / scale
        } else {
            b + dy
        };
        [l + dx, t + dy, right, bottom]
    }

    /// Logical layout evidence is integral. Never rasterize this estimate.
    fn placement(self, mut rect: Rect) -> Rect {
        let (x, y) = self.logical();
        rect.origin.x = rect.origin.x.saturating_add(x.round() as i32);
        rect.origin.y = rect.origin.y.saturating_add(y.round() as i32);
        rect
    }

    /// Apply the hard clip at pixel centers before moving it. An edge
    /// halfway through a pixel includes that pixel on the leading side.
    pub fn crop(self, rect: Rect) -> PixelRect {
        let edge = |p: i64, origin: i32, span: u32, extent: u32, delta: i32| {
            // Clipping locally first bounds the product by i32::MAX * u32::MAX.
            let local = (p - i64::from(origin)).clamp(0, i64::from(span));
            let pixel = (local * i64::from(self.scale.units()) + 59) / 120;
            let limit = i64::from(extent);
            (pixel.min(limit) + i64::from(delta)).clamp(0, limit)
        };
        let x = |p| {
            edge(
                p,
                self.area.origin.x,
                self.area.size.width(),
                self.size.width(),
                self.pixels.x,
            )
        };
        let y = |p| {
            edge(
                p,
                self.area.origin.y,
                self.area.size.height(),
                self.size.height(),
                self.pixels.y,
            )
        };
        PixelRect {
            left: x(rect.origin.x.into()),
            top: y(rect.origin.y.into()),
            right: x(rect.right()),
            bottom: y(rect.bottom()),
        }
    }

    /// The same half-open crop for input, expressed in global logical units.
    pub fn clip(self, rect: Rect) -> [f64; 4] {
        let crop = self.crop(rect);
        let scale = f64::from(self.scale.units()) / 120.;
        let x = |p: i64| f64::from(self.area.origin.x) + p as f64 / scale;
        let y = |p: i64| f64::from(self.area.origin.y) + p as f64 / scale;
        [x(crop.left), y(crop.top), x(crop.right), y(crop.bottom)]
    }
}

/// Clipping trims the result, never the slot used to compute the projection.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fit {
    geometry: Rect,
    projection: Option<Projection>,
    translation: Option<Translation>,
    slot: Rect,
    viewport: Rect,
    bounds: [f64; 4],
    radius: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Projection {
    excess: i64,
    numerator: u32,
    denominator: u32,
}

impl Projection {
    fn contained(size: Size, slot: Rect) -> Self {
        let (w, h) = (size.width(), size.height());
        let (sw, sh) = (slot.size.width(), slot.size.height());
        // A flush edge stays exact even for nonbinary aspect ratios.
        let excess = i64::from(sw) * i64::from(h) - i64::from(sh) * i64::from(w);
        let (numerator, denominator) = if excess > 0 { (sh, h) } else { (sw, w) };
        Self {
            excess,
            numerator,
            denominator,
        }
    }

    fn map(&self, origin: Point, dx: f64, dy: f64) -> (f64, f64) {
        let denominator = i64::from(self.denominator);
        // Never scale the output origin: even a flush i32 edge can shift
        // when the product exceeds f64's exact integer range. The integer
        // displacement and half the excess together fit in a signed i64
        // (at most 1.5 * 2^62). Carry the half-unit and subpixel remainder
        // separately so endpoint, popup and fractional maps share one fit.
        let project = |origin: i32, delta: f64, excess: i64| {
            let whole = delta as i32;
            let units = i64::from(whole) * i64::from(self.numerator) + excess / 2;
            let position = i64::from(origin) + units / denominator;
            let remainder = (units % denominator) as f64 + (excess % 2) as f64 * 0.5;
            let fraction = (delta - f64::from(whole)).mul_add(self.numerator as f64, remainder);
            position as f64 + fraction / self.denominator as f64
        };
        (
            project(origin.x, dx, self.excess.max(0)),
            project(origin.y, dy, (-self.excess).max(0)),
        )
    }

    fn inverse(&self, origin: Point, x: f64, y: f64) -> (f64, f64) {
        let denominator = i64::from(self.denominator);
        let unproject = |origin: i32, position: f64, excess: i64| {
            // Subtract the whole inset in logical space before expanding.
            // A large letterbox can otherwise swallow the entire content
            // fraction when the pointer is near the output's zero axis.
            let inset = excess / (2 * denominator);
            let remainder = excess % (2 * denominator);
            let displacement = position - (i64::from(origin) + inset) as f64;
            displacement.mul_add(self.denominator as f64, -(remainder as f64) / 2.)
                / self.numerator as f64
        };
        (
            unproject(origin.x, x, self.excess.max(0)),
            unproject(origin.y, y, (-self.excess).max(0)),
        )
    }
}

impl Fit {
    /// Returns `None` even for a nonempty layout clip if only bars remain.
    pub fn new(geometry: Rect, slot: Rect, clip: Rect) -> Option<Self> {
        Self::rounded(geometry, slot, clip, 0)
    }

    /// Shape passive content using the same logical radius and sampling
    /// transform as a live placement. The crop never re-centers a corner.
    pub fn rounded(geometry: Rect, slot: Rect, clip: Rect, radius: u32) -> Option<Self> {
        let fit = Self::posed(geometry, slot, clip, radius, Sizing::Contain);
        let [left, top, right, bottom] = fit.clip();
        (left < right && top < bottom).then_some(fit)
    }

    /// Preserve the sampled body even if it is currently outside the viewport.
    pub fn posed(geometry: Rect, slot: Rect, viewport: Rect, radius: u32, sizing: Sizing) -> Self {
        let (projection, bounds) = match sizing {
            Sizing::Contain => {
                let projection = Projection::contained(geometry.size, slot);
                let (x, y) = projection.map(slot.origin, 0., 0.);
                let (r, b) = projection.map(
                    slot.origin,
                    geometry.size.width().into(),
                    geometry.size.height().into(),
                );
                (Some(projection), [x, y, r, b])
            }
            Sizing::Stretch(body) => (None, body.0),
        };
        let [x, y, r, b] = bounds;
        Self {
            geometry,
            projection,
            translation: None,
            slot,
            viewport,
            bounds,
            radius: f64::from(radius).min((r - x).min(b - y) * 0.5),
        }
    }

    /// Apply an absolute offset, never accumulate a previous frame's rounding.
    pub fn translated(mut self, by: Translation) -> Self {
        self.translation = Some(by);
        self
    }

    pub fn translation(&self) -> Option<Translation> {
        self.translation
    }

    pub fn untranslated(mut self) -> Self {
        self.translation = None;
        self
    }

    pub fn body(&self) -> Body {
        Body(self.bounds())
    }

    /// Logical placement at this animation sample, before fitting content.
    /// The target layout may already have moved to a different rectangle.
    pub fn slot(&self) -> Rect {
        self.translation
            .map_or(self.slot, |by| by.placement(self.slot))
    }

    /// Full fitted body before clipping, in global logical coordinates.
    pub fn bounds(&self) -> [f64; 4] {
        self.translation
            .map_or(self.bounds, |by| by.contour(self.bounds))
    }

    /// Logical crop before intersection with the body, including any room
    /// available for effects outside its silhouette.
    pub fn viewport(&self) -> Rect {
        self.translation.map_or(self.viewport, |by| {
            let moved = by.placement(self.viewport);
            moved.intersection(by.area).unwrap_or(moved)
        })
    }

    /// Visible half-open logical bounds: left, top, right, bottom. A posed
    /// frame can have an empty body even if its popup is still on screen.
    pub fn clip(&self) -> [f64; 4] {
        let [x, y, end_x, end_y] = self.bounds();
        let [l, t, r, b] = match self.translation {
            Some(by) => by.clip(self.viewport),
            None => Body::from(self.viewport).0,
        };
        let left = x.max(l);
        let top = y.max(t);
        let right = end_x.min(r);
        let bottom = end_y.min(b);
        if left < right && top < bottom {
            [left, top, right, bottom]
        } else {
            [left, top, left, top]
        }
    }

    pub fn radius(&self) -> f64 {
        self.radius
    }

    /// Uniform scale of a workspace projection. For a moving window use
    /// `map` and `unmap`: this returns the smaller of its two scales.
    pub fn scale(&self) -> f64 {
        if let Some(p) = self.projection {
            return p.numerator as f64 / p.denominator as f64;
        }
        let [l, t, r, b] = self.bounds;
        ((r - l) / f64::from(self.geometry.size.width()))
            .min((b - t) / f64::from(self.geometry.size.height()))
    }

    /// Signed logical distance to the unclipped rounded body (negative
    /// inside). Sampling uses this for antialiasing, rings and falloff.
    pub fn distance(&self, x: f64, y: f64) -> f64 {
        let [left, top, right, bottom] = self.bounds();
        let dx = (left - x).max(x - right);
        let dy = (top - y).max(y - bottom);
        if dx <= -self.radius || dy <= -self.radius {
            return dx.max(dy);
        }
        let a = dx + self.radius;
        let b = dy + self.radius;
        a.mul_add(a, b * b).sqrt() - self.radius
    }

    /// New body hits test the same contour as the painted window, not its
    /// shadow, transparent corners or letterboxing. Distinct menus and active
    /// grabs use the unbounded transform instead.
    pub fn contains(&self, x: f64, y: f64) -> bool {
        let [left, top, right, bottom] = self.clip();
        left <= x
            && x < right
            && top <= y
            && y < bottom
            && (self.radius == 0. || self.distance(x, y) <= 0.)
    }

    /// Conservative head-local pixel extent. Damage both the displayed and
    /// replacement fit, each at its own effect outset in logical units. An
    /// unknown outset invalidates the entire target. Popups own their bounds.
    pub fn damage(&self, head: Rect, scale: Scale, extra: Option<u32>) -> Option<PixelRect> {
        let full = scale.pixels(Rect {
            origin: Point { x: 0, y: 0 },
            size: head.size,
        });
        if full.right == 0 || full.bottom == 0 {
            return None;
        }
        let Some(extra) = extra else {
            return Some(full);
        };
        if let Some(by) = self.translation {
            if head != by.area || scale != by.scale {
                return Some(full);
            }
            let local = self.untranslated().damage(head, scale, Some(extra))?;
            let x = i64::from(by.pixels.x);
            let y = i64::from(by.pixels.y);
            let left = (local.left + x).max(0);
            let top = (local.top + y).max(0);
            let right = (local.right + x).min(full.right);
            let bottom = (local.bottom + y).min(full.bottom);
            return (left < right && top < bottom).then_some(PixelRect {
                left,
                top,
                right,
                bottom,
            });
        }
        let crop = head.intersection(self.viewport)?;
        let [left, top, right, bottom] = self.bounds;
        // A moving body can have subpixel edges on both axes. Round only
        // damage outwards; neither paint nor hits use that rounded box.
        let (x, y, r, b, excess, divisor) = if let Some(p) = self.projection {
            let slot = self.slot;
            (
                i64::from(slot.origin.x),
                i64::from(slot.origin.y),
                slot.right(),
                slot.bottom(),
                p.excess,
                p.denominator,
            )
        } else {
            (
                left.floor() as i64,
                top.floor() as i64,
                right.ceil() as i64,
                bottom.ceil() as i64,
                0,
                1,
            )
        };
        // Keep the letterbox inset rational until the outward pixel rounding.
        // At the largest logical origin and u32 scale, even f64 can round
        // inward by several pixels. Products below use fewer than 99 bits.
        let denominator = 2 * i128::from(divisor);
        let pixel = denominator * 120;
        let axis =
            |origin: i32, start: i64, end: i64, inset: i64, low: i32, high: i64, limit: i64| {
                let local = |edge: i64| (i128::from(edge) - i128::from(origin)) * denominator;
                let pad = i128::from(extra) * denominator - i128::from(inset.max(0));
                let a = (local(start) - pad).max(local(low.into()));
                let b = (local(end) + pad).min(local(high));
                if a >= b {
                    return None;
                }
                let units = i128::from(scale.units());
                let left = (a * units / pixel) as i64;
                let right = (((b * units + pixel - 1) / pixel) as i64).min(limit);
                (left < right).then_some((left, right))
            };
        let (left, right) = axis(
            head.origin.x,
            x,
            r,
            excess,
            crop.origin.x,
            crop.right(),
            full.right,
        )?;
        let (top, bottom) = axis(
            head.origin.y,
            y,
            b,
            -excess,
            crop.origin.y,
            crop.bottom(),
            full.bottom,
        )?;
        Some(PixelRect {
            left,
            top,
            right,
            bottom,
        })
    }

    /// Map a surface-local point into output space without clipping it.
    pub fn map(&self, x: f64, y: f64) -> (f64, f64) {
        let origin = self.geometry.origin;
        let dx = x - f64::from(origin.x);
        let dy = y - f64::from(origin.y);
        let (x, y) = if let Some(p) = self.projection {
            p.map(self.slot.origin, dx, dy)
        } else {
            let [l, t, r, b] = self.bounds;
            let w = f64::from(self.geometry.size.width());
            let h = f64::from(self.geometry.size.height());
            ((dx / w).mul_add(r - l, l), (dy / h).mul_add(b - t, t))
        };
        self.translation.map_or((x, y), |by| {
            let (dx, dy) = by.logical();
            (x + dx, y + dy)
        })
    }

    /// Undo [`Self::map`] without clipping or clamping. Popup offsets and
    /// active grabs can extend outside the parent; use [`Surface::hit`] to
    /// admit a new pointer target against the displayed clip.
    pub fn unmap(&self, x: f64, y: f64) -> (f64, f64) {
        let (x, y) = match self.translation {
            Some(by) => {
                let (dx, dy) = by.logical();
                (x - dx, y - dy)
            }
            None => (x, y),
        };
        let (dx, dy) = if let Some(p) = self.projection {
            p.inverse(self.slot.origin, x, y)
        } else {
            let [l, t, r, b] = self.bounds;
            (
                (x - l) * f64::from(self.geometry.size.width()) / (r - l),
                (y - t) * f64::from(self.geometry.size.height()) / (b - t),
            )
        };
        let origin = self.geometry.origin;
        (f64::from(origin.x) + dx, f64::from(origin.y) + dy)
    }

    fn inverse(&self, x: f64, y: f64) -> (f64, f64) {
        let (local_x, local_y) = self.unmap(x, y);
        let origin = self.geometry.origin;
        // The displayed clip has already admitted the point. Rounding the
        // inverse at a distant origin must not escape the half-open source.
        (
            local_x.clamp(
                f64::from(origin.x),
                (self.geometry.right() as f64).next_down(),
            ),
            local_y.clamp(
                f64::from(origin.y),
                (self.geometry.bottom() as f64).next_down(),
            ),
        )
    }
}

/// The controller's last issued request. An acknowledgment is not a commit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Request {
    pub serial: u32,
    pub feedback: Feedback,
    pub expansion: Option<Expansion>,
    pub deadline: Duration,
}

/// Content latched together at commit, irrespective of the current controller.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Commit {
    pub id: u64,
    pub geometry: Rect,
    pub serial: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    WrongWindow,
    TimeReversed,
    InvalidSerial,
    Backpressure,
    MissingAck,
    StaleCommit,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::WrongWindow => "event for a different window generation",
            Self::TimeReversed => "monotonic time went backwards",
            Self::InvalidSerial => "unknown, consumed or out-of-order configure serial",
            Self::Backpressure => "too many unacknowledged configures",
            Self::MissingAck => "initial content before configure acknowledgment",
            Self::StaleCommit => "duplicate or out-of-order surface commit",
        })
    }
}

impl std::error::Error for Error {}

/// Snapshot for one placement. Keep the very same frame through submission
/// and flip completion; never reconstruct it from newer layout or commits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    ticket: u64,
    lifetime: Lifetime,
    canonical: [Rect; 2],
    commit: Commit,
    fit: Fit,
}

impl Frame {
    pub fn target(&self) -> Target {
        self.lifetime.target()
    }

    pub(crate) fn matches(&self, view: View, lifetime: Lifetime) -> bool {
        self.lifetime == lifetime && self.canonical == [view.slot, view.clip]
    }

    pub fn commit(&self) -> Commit {
        self.commit
    }

    pub fn fit(&self) -> Fit {
        self.fit
    }
}

/// Only the owner can receive surface-local coordinates. A preview hit goes
/// through control's transfer path, never directly to the client.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hit {
    Owner { x: f64, y: f64 },
    Preview,
}

/// The output's submitted scene does not contain this window.
#[derive(Clone, Copy, Debug)]
pub struct Exclusion {
    window: WindowId,
    output: OutputId,
    ticket: u64,
}

#[derive(Clone, Copy, Debug)]
pub enum Submission {
    Visible(Frame),
    Absent(Exclusion),
}

impl From<Frame> for Submission {
    fn from(frame: Frame) -> Self {
        Self::Visible(frame)
    }
}

impl From<Exclusion> for Submission {
    fn from(exclusion: Exclusion) -> Self {
        Self::Absent(exclusion)
    }
}

#[derive(Debug)]
struct Plan {
    ticket: u64,
    view: View,
    role: Role,
}

impl Plan {
    fn current(&self, control: &Control) -> bool {
        control.view(self.view.target) == Some(self.view)
            && control.role(self.view.target) == Some(self.role)
    }
}

#[derive(Debug, Default)]
struct Output {
    planned: Option<Plan>,
    submitted: VecDeque<(u64, Option<Role>)>,
    displayed: Option<(Frame, Role)>,
}

// Never evict a legal acknowledgment to make room for another request.
const MAX_CONFIGURES: usize = 64;

/// One XDG toplevel's configure and commit history, even while it is a
/// parented dialog without workspace membership. Start fresh on unmap.
#[derive(Debug, Default)]
pub struct Configures {
    now: Duration,
    unacked: VecDeque<u32>,
    acked: Option<u32>,
    committed: Option<Commit>,
}

impl Configures {
    /// Promote to an independent, fresh window generation. The existing
    /// buffer retains its original ack; nothing is displayed until a flip.
    pub fn into_surface(self, window: WindowId, timeout: Duration) -> Surface {
        Surface {
            window,
            timeout,
            configures: self,
            layout: Layout::None,
            ticket: 0,
            outputs: BTreeMap::new(),
        }
    }

    fn advance(&mut self, now: Duration) -> Result<(), Error> {
        if now < self.now {
            return Err(Error::TimeReversed);
        }
        self.now = now;
        Ok(())
    }

    /// Send only after clock and queue admission. Return the actual issued
    /// serial, advancing by less than half the wrapping serial space.
    pub fn configure_with(
        &mut self,
        now: Duration,
        send: impl FnOnce() -> u32,
    ) -> Result<u32, Error> {
        self.advance(now)?;
        self.issue(send)
    }

    fn issue(&mut self, send: impl FnOnce() -> u32) -> Result<u32, Error> {
        if self.unacked.len() == MAX_CONFIGURES {
            return Err(Error::Backpressure);
        }
        let serial = send();
        let previous = self.unacked.back().copied().or(self.acked);
        if previous.is_some_and(|last| serial.wrapping_sub(last) as i32 <= 0)
            || self.unacked.contains(&serial)
        {
            return Err(Error::InvalidSerial);
        }
        self.unacked.push_back(serial);
        Ok(serial)
    }

    /// XDG consumes the referenced configure and all earlier ones in send
    /// order. Only an outstanding serial issued on this toplevel is valid.
    pub fn ack(&mut self, serial: u32) -> Result<(), Error> {
        let index = self
            .unacked
            .iter()
            .position(|&sent| sent == serial)
            .ok_or(Error::InvalidSerial)?;
        self.unacked.drain(..=index);
        self.acked = Some(serial);
        Ok(())
    }

    pub fn committed(&self) -> Option<Commit> {
        self.committed
    }

    /// Refresh implicit window bounds after a desynchronized child commit.
    /// This does not latch the parent's pending state or a later ack.
    pub fn update_geometry(&mut self, geometry: Rect) -> Option<Commit> {
        let committed = self.committed.as_mut()?;
        committed.geometry = geometry;
        Some(*committed)
    }

    /// Commit IDs increase across changes of parent, independently of acks.
    pub fn commit(&mut self, id: u64, geometry: Rect) -> Result<Commit, Error> {
        if self.committed.is_some_and(|c| id <= c.id) {
            return Err(Error::StaleCommit);
        }
        let serial = self.acked.ok_or(Error::MissingAck)?;
        let commit = Commit {
            id,
            geometry,
            serial,
        };
        self.committed = Some(commit);
        Ok(commit)
    }
}

#[derive(Debug)]
enum Layout {
    None,
    // A replacement couldn't be sent. Preserve the bound, not the old serial.
    Blocked { target: Target, deadline: Duration },
    Waiting(Request),
    Ready(Request),
    // Only a placement answered before losing its controller can be reused.
    Hidden(Request),
}

impl Layout {
    fn last(&self) -> Option<&Request> {
        match self {
            Self::None | Self::Blocked { .. } => None,
            Self::Waiting(r) | Self::Ready(r) | Self::Hidden(r) => Some(r),
        }
    }

    fn pending(&self) -> Option<(Target, Duration)> {
        match *self {
            Self::Blocked { target, deadline } => Some((target, deadline)),
            Self::Waiting(r) => Some((r.feedback.target, r.deadline)),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub struct Surface {
    window: WindowId,
    timeout: Duration,
    configures: Configures,
    layout: Layout,
    ticket: u64,
    outputs: BTreeMap<OutputId, Output>,
}

impl Surface {
    pub fn new(window: WindowId, timeout: Duration) -> Self {
        Configures::default().into_surface(window, timeout)
    }

    /// Demote to a dialog, dropping all independent placement and flip state.
    pub fn into_configures(self) -> Configures {
        self.configures
    }

    pub fn requested(&self) -> Option<Request> {
        match self.layout {
            Layout::Waiting(r) | Layout::Ready(r) => Some(r),
            Layout::None | Layout::Blocked { .. } | Layout::Hidden(_) => None,
        }
    }

    pub fn committed(&self) -> Option<Commit> {
        self.configures.committed()
    }

    /// Track a non-placement configure, such as activation alone, without
    /// starting a new layout wait or extending an existing deadline.
    pub fn configure_with(
        &mut self,
        now: Duration,
        send: impl FnOnce() -> u32,
    ) -> Result<u32, Error> {
        self.configures.configure_with(now, send)
    }

    /// Issue only changed owner feedback for an unexpanded window, not moves,
    /// clipping or preview changes. Supply wrapping serials less than
    /// half the serial space apart. Unused serials are not consumed.
    ///
    /// On backpressure, retry with the latest layout after an acknowledgment.
    /// Hidden windows retain their content and XDG acknowledgment history.
    pub fn sync(
        &mut self,
        control: &Control,
        serial: u32,
        now: Duration,
    ) -> Result<Option<Request>, Error> {
        self.sync_with(control, now, None, |_| serial)
    }

    /// Send only after clock and queue admission. A change to fullscreen or
    /// maximized state requires a new response even at the same dimensions.
    /// Any simultaneous activation change belongs in that same configure.
    pub fn sync_with(
        &mut self,
        control: &Control,
        now: Duration,
        expansion: Option<Expansion>,
        send: impl FnOnce(Feedback) -> u32,
    ) -> Result<Option<Request>, Error> {
        self.configures.advance(now)?;
        self.outputs.retain(|_, output| {
            if output
                .planned
                .as_ref()
                .is_some_and(|plan| !plan.current(control))
            {
                output.planned = None;
            }
            output.planned.is_some() || !output.submitted.is_empty() || output.displayed.is_some()
        });
        let Some(feedback) = control.feedback(self.window) else {
            // A late reply to a withdrawn resize may still supply pixels,
            // but cannot satisfy the next placement.
            self.layout = match self.layout {
                Layout::Ready(r) | Layout::Hidden(r) if r.expansion == expansion => {
                    Layout::Hidden(r)
                }
                _ => Layout::None,
            };
            return Ok(None);
        };
        if self
            .layout
            .last()
            .is_some_and(|r| r.feedback == feedback && r.expansion == expansion)
        {
            if let Layout::Hidden(r) = self.layout {
                self.layout = Layout::Ready(r);
            }
            return Ok(None);
        }
        // Replacing a request in the same layout barrier must not restart
        // the clock. Once the barrier opens, the next one gets its own bound.
        let bound = self.barrier(now);
        let serial = self.configures.issue(|| send(feedback)).inspect_err(|_| {
            // The old serial remains legal in Configures, not as an answer.
            self.layout = match bound {
                Some(deadline) => Layout::Blocked {
                    target: feedback.target,
                    deadline,
                },
                None => Layout::None,
            };
        })?;
        let request = Request {
            serial,
            feedback,
            expansion,
            deadline: bound.unwrap_or_else(|| now.saturating_add(self.timeout)),
        };
        self.layout = Layout::Waiting(request);
        Ok(Some(request))
    }

    /// Observe the layout barrier, not a buffer readiness fence. A timeout
    /// permits presenting a fit of the previous commit; it never fakes an ack.
    pub fn barrier(&mut self, now: Duration) -> Option<Duration> {
        self.configures.now = self.configures.now.max(now);
        let (_, deadline) = self.layout.pending()?;
        (self.configures.now < deadline).then_some(deadline)
    }

    /// A timeout permits drawing the previous buffer but does not acknowledge
    /// the requested size. Only a commit covering that configure does.
    pub fn awaiting_size(&self, target: Target) -> bool {
        self.layout
            .pending()
            .is_some_and(|(owner, _)| owner == target)
    }

    /// XDG consumes the referenced configure and all earlier ones in send
    /// order. A still-outstanding previous owner's serial is legal.
    pub fn ack(&mut self, window: WindowId, serial: u32) -> Result<(), Error> {
        if window != self.window {
            return Err(Error::WrongWindow);
        }
        self.configures.ack(serial)
    }

    /// Latch actual geometry under the last acknowledgment. Further commits
    /// without a new acknowledgment continue using that configuration.
    pub fn commit(&mut self, window: WindowId, id: u64, geometry: Rect) -> Result<Commit, Error> {
        if window != self.window {
            return Err(Error::WrongWindow);
        }
        let commit = self.configures.commit(id, geometry)?;
        // A later activation ack covers the placement too. Conversely, an
        // outstanding activation cannot delay a committed placement response.
        if let Layout::Waiting(r) = self.layout
            && !self.configures.unacked.contains(&r.serial)
        {
            self.layout = Layout::Ready(r);
        }
        Ok(commit)
    }

    /// Apply a change to implicit surface-tree bounds, not a parent commit.
    /// Already submitted and displayed frames keep their original fits.
    pub fn update_geometry(
        &mut self,
        window: WindowId,
        geometry: Rect,
    ) -> Result<Option<Commit>, Error> {
        if window != self.window {
            return Err(Error::WrongWindow);
        }
        let previous = self.committed();
        let current = self.configures.update_geometry(geometry);
        if current != previous {
            for output in self.outputs.values_mut() {
                output.planned = None;
            }
        }
        Ok(current)
    }

    /// Prepare the latest committed content for this output. The layout
    /// scheduler may hold a transaction via `waiting` or reuse content now.
    pub fn plan(&mut self, control: &Control, target: Target) -> Option<Frame> {
        self.plan_with(control, target, |geometry, view| {
            Fit::new(geometry, view.slot, view.clip)
        })
    }

    /// Sample an intermediate logical pose without changing control, client
    /// feedback or displayed input. Use the actual viewport rather than the
    /// final slot's intersected clip. Keep even a fully cropped body for an
    /// independently visible popup or a validated `submit_culled` receipt.
    pub fn plan_at(
        &mut self,
        control: &Control,
        target: Target,
        slot: Rect,
        clip: Rect,
        radius: u32,
        sizing: Sizing,
    ) -> Option<Frame> {
        self.plan_with(control, target, |geometry, _| {
            Some(Fit::posed(geometry, slot, clip, radius, sizing))
        })
    }

    /// Bind a sampled transform to this commit and placement before issuing
    /// its ticket. A queued or displayed frame can no longer be repositioned.
    pub fn plan_with(
        &mut self,
        control: &Control,
        target: Target,
        project: impl FnOnce(Rect, View) -> Option<Fit>,
    ) -> Option<Frame> {
        if target.placement.window != self.window {
            return None;
        }
        let commit = self.committed()?;
        let view = control.view(target)?;
        let role = control.role(target)?;
        let lifetime = control.lifetime(target)?;
        let fit = project(commit.geometry, view)?;
        if fit.geometry != commit.geometry {
            return None;
        }
        self.ticket = self.ticket.checked_add(1)?;
        self.outputs.entry(target.output).or_default().planned = Some(Plan {
            ticket: self.ticket,
            view,
            role,
        });
        Some(Frame {
            ticket: self.ticket,
            lifetime,
            canonical: [view.slot, view.clip],
            commit,
            fit,
        })
    }

    /// Admit the latest unsent work only. A later commit or layout change
    /// cannot rewrite a submission that is already on its way to scanout.
    pub fn submit(&mut self, control: &Control, frame: &Frame) -> bool {
        self.admit(control, frame, frame.ticket)
    }

    /// An accepted scene may contain no drawable pixels for a planned view.
    /// Only confirmation of this exclusion removes the old image. A failed
    /// output submission is not a cull.
    pub fn submit_culled(&mut self, control: &Control, frame: &Frame) -> Option<Exclusion> {
        // Never let the retained frame confirm an exclusion as visible.
        let ticket = self.ticket.checked_add(1)?;
        if !self.admit(control, frame, ticket) {
            return None;
        }
        self.ticket = ticket;
        Some(Exclusion {
            window: self.window,
            output: frame.target().output,
            ticket,
        })
    }

    fn admit(&mut self, control: &Control, frame: &Frame, ticket: u64) -> bool {
        let Some(output) = self.outputs.get_mut(&frame.target().output) else {
            return false;
        };
        let Some(plan) = &output.planned else {
            return false;
        };
        if plan.ticket != frame.ticket
            || control.lifetime(plan.view.target) != Some(frame.lifetime)
            || self.configures.committed() != Some(frame.commit)
            || !plan.current(control)
        {
            return false;
        }
        // Keep the admitted role with its ticket. A transfer can change the
        // controller between submission and the flip on either head.
        output.submitted.push_back((ticket, Some(plan.role)));
        output.planned = None;
        true
    }

    /// Queue an output scene with this window omitted. Losing a layout view
    /// alone does not prove that old content has left the screen.
    pub fn submit_exclusion(&mut self, control: &Control, output: OutputId) -> Option<Exclusion> {
        let state = self.outputs.get_mut(&output)?;
        if control.outputs(self.window).any(|id| id == output)
            || (state.displayed.is_none() && state.submitted.is_empty())
        {
            return None;
        }
        self.ticket = self.ticket.checked_add(1)?;
        state.planned = None;
        state.submitted.push_back((self.ticket, None));
        Some(Exclusion {
            window: self.window,
            output,
            ticket: self.ticket,
        })
    }

    /// Permanently drop work for a disconnected output generation. Reconcile
    /// control with the new topology before planning more work.
    pub fn retire(&mut self, output: OutputId) {
        self.outputs.remove(&output);
        let owner = match self.layout {
            Layout::Blocked { target, .. } => Some(target),
            _ => self.layout.last().map(|r| r.feedback.target),
        };
        if owner.is_some_and(|target| target.output == output) {
            self.layout = Layout::None;
        }
    }

    /// Resolve a failed submission without changing displayed geometry.
    pub fn discard(&mut self, work: impl Into<Submission>) -> bool {
        self.finish(work.into(), false)
    }

    /// Record a confirmed flip once. Neither unsent plans nor newer control
    /// decisions can suppress an actual presentation on a still-live output.
    pub fn present(&mut self, work: impl Into<Submission>) -> bool {
        self.finish(work.into(), true)
    }

    fn finish(&mut self, work: Submission, presented: bool) -> bool {
        let (window, output, ticket, frame) = match work {
            Submission::Visible(frame) => (
                frame.target().placement.window,
                frame.target().output,
                frame.ticket,
                Some(frame),
            ),
            Submission::Absent(exclusion) => {
                (exclusion.window, exclusion.output, exclusion.ticket, None)
            }
        };
        if window != self.window {
            return false;
        }
        let Some(state) = self.outputs.get_mut(&output) else {
            return false;
        };
        let Ok(index) = state.submitted.binary_search_by_key(&ticket, |&(id, _)| id) else {
            return false;
        };
        if presented {
            state.displayed = frame.zip(state.submitted[index].1);
            state.submitted.drain(..=index);
        } else {
            state.submitted.remove(index);
        }
        true
    }

    pub fn displayed(&self, output: OutputId) -> Option<&Frame> {
        Some(&self.outputs.get(&output)?.displayed.as_ref()?.0)
    }

    /// Identity of the keyboard-capable role in the last accepted frame.
    /// Unlike `displayed_role`, this is historical evidence only. A later
    /// solve may already have withdrawn the placement before an unplug.
    pub fn last_presented_owner(&self, output: OutputId) -> Option<Lifetime> {
        let (frame, role) = self.outputs.get(&output)?.displayed.as_ref()?;
        (*role == Role::Owner).then_some(frame.lifetime)
    }

    /// Report a still-live placement's last presentation, not a planned
    /// transfer. Keep the old image as a preview until replacement, but
    /// never grant ownership without both a receipt and current authority.
    pub fn displayed_role(
        &self,
        desktop: &Desktop,
        control: &Control,
        target: Target,
    ) -> Option<Role> {
        let (frame, role) = self.outputs.get(&target.output)?.displayed.as_ref()?;
        if frame.target() != target || !frame.lifetime.member(desktop) {
            return None;
        }
        // A menu can retain its parent's transform after the parent itself
        // has moved entirely outside the output.
        let [left, top, right, bottom] = frame.fit.clip();
        if left >= right || top >= bottom {
            return None;
        }
        Some(
            if *role == Role::Owner
                && desktop.is_visible(target.placement)
                && control.lifetime(target) == Some(frame.lifetime)
                && control.owner(target.placement.window) == Some(target)
            {
                Role::Owner
            } else {
                Role::Preview
            },
        )
    }

    pub fn hit(&self, control: &Control, target: Target, x: f64, y: f64) -> Option<Hit> {
        let frame = self.displayed(target.output)?;
        if frame.lifetime != control.lifetime(target)? || !frame.fit.contains(x, y) {
            return None;
        }
        match control.role(target)? {
            Role::Preview => Some(Hit::Preview),
            Role::Owner => {
                let (x, y) = frame.fit.inverse(x, y);
                Some(Hit::Owner { x, y })
            }
        }
    }

    /// XDG popup offsets start at the parent's window geometry origin, not
    /// its surface origin. A menu may extend beyond the parent's clip.
    pub fn popup(&self, control: &Control, offset: Point) -> Option<(Target, f64, f64)> {
        let target = control.owner(self.window)?;
        let frame = self.displayed(target.output)?;
        if frame.lifetime != control.lifetime(target)? {
            return None;
        }
        let origin = frame.commit.geometry.origin;
        let (x, y) = frame.fit.map(
            f64::from(origin.x) + f64::from(offset.x),
            f64::from(origin.y) + f64::from(offset.y),
        );
        Some((target, x, y))
    }
}

#[cfg(test)]
mod tests;
