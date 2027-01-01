use ash::vk;
use yambaru_color::style::{Role, Style};
use yambaru_core::geometry::Magnification;

use crate::effects::{Animation, Event, Panel};
use crate::{DisplayCalibration, Error, History};

/// Rectangles are half-open head-local physical pixels before magnification,
/// left/top/right/bottom. The caller unions old and new footprints (including
/// shadows, removed layers, the cursor and changed effects) against the last
/// presented image. Omit damage on an unknown footprint or a permission change.
#[derive(Clone, Copy)]
pub struct Damage<'a> {
    pub previous: &'a History,
    pub rect: [i32; 4],
}

/// Groups index contiguous runs of `Plan::draws`, back to front. Gaps are
/// ordinary surface draws. The panel still precedes all overlays and cursor.
#[derive(Default, Clone, Copy)]
pub struct WindowScene<'a> {
    pub panel: Option<Panel>,
    pub windows: &'a [Window],
    pub damage: Option<Damage<'a>>,

    /// Applied only at display resolve, after the cursor. Captures and mirrors
    /// require the identity view. Linear readback and history remain unscaled.
    pub magnification: Magnification,

    /// Replaces the final sRGB encoding only on an SDR display. HDR and
    /// capture ignore this profile, including its renderer ownership.
    pub calibration: Option<&'a DisplayCalibration>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Window {
    pub first: usize,
    pub count: usize,
    /// Fitted body and independent hard viewport in physical LTRB pixels.
    pub bounds: [f32; 4],
    pub clip: [f32; 4],
    pub style: Style,
    pub role: Role,
    /// Physical pixels per logical pixel for optical distances.
    pub scale: f32,
    /// Motion opacity, multiplied once by the style opacity.
    pub opacity: f32,
    pub animation: Option<Animation>,
}

impl Window {
    /// A clipped popup or auxiliary surface without window optics.
    pub fn plain(first: usize, count: usize, clip: [f32; 4]) -> Self {
        Self {
            first,
            count,
            bounds: clip,
            clip,
            style: Style {
                radius: 0,
                ring: 0,
                shadow: 0,
                ..Style::default()
            },
            role: Role::Active,
            scale: 1.,
            opacity: 1.,
            animation: None,
        }
    }

    /// Whether drawing the individual surfaces produces the same pixels
    /// without an intermediate window pass. This does not check scanout
    /// geometry, source color, the cursor or other scene content.
    pub fn direct(self) -> bool {
        let s = self.style;
        self.animation.is_none()
            && self.bounds == self.clip
            && self.opacity == 1.
            && s.radius == 0
            && s.ring == 0
            && s.shadow == 0
            && s.opacity == 255
            && s.backdrop_dim == 0
            && s.gain(self.role) == 1.
    }

    pub(crate) fn closing(self) -> bool {
        self.animation.is_some_and(|a| a.event == Event::Close)
    }

    pub(crate) fn validate(self) -> Result<(), Error> {
        for [x, y, r, b] in [self.bounds, self.clip] {
            if !(r > x
                && b > y
                && [x, y, r, b].iter().all(|v| v.is_finite())
                && (r - x).is_finite()
                && (b - y).is_finite())
            {
                return Err(Error::InvalidLayout);
            }
        }
        if !(self.scale > 0. && self.scale <= 256. && (0.0..=1.0).contains(&self.opacity))
            || self
                .animation
                .is_some_and(|a| a.scale != self.scale || a.constants().is_none())
        {
            return Err(Error::InvalidLayout);
        }
        Ok(())
    }

    /// Whether this pixel center inside the viewport can sample the subtree.
    /// Ring and shadow pixels alone reveal nothing about its contents. Match
    /// `window_fragment` and keep ambiguous antialiased fragments protected.
    pub fn samples_at(&self, [x, y]: [f32; 2]) -> bool {
        let [l, t, r, b] = self.bounds;
        let (w, h) = (0.5 * (r - l), 0.5 * (b - t));
        let radius = (f32::from(self.style.radius) * self.scale).min(w.min(h));
        let ring = f32::from(self.style.ring) * self.scale;
        let qx = ((x - l) - w).abs() - w + radius;
        let qy = ((y - t) - h).abs() - h + radius;
        if qx <= 0. || qy <= 0. {
            return 0.5 - (qx.max(qy) - radius) > ring;
        }
        // Allow for rounding of length() at the arc, not a hard cutoff
        // at the geometric outline (which would drop the outer half pixel).
        let length = (qx * qx + qy * qy).sqrt();
        0.5 - (length - radius) + 8. * f32::EPSILON * length >= ring
    }

    /// Solid clear for a protected group on a public target. Direct draws
    /// instead mask their individual rectangles, and clipped groups draw
    /// nothing.
    pub fn redaction_rect(self, size: [u32; 2]) -> Option<[i32; 4]> {
        if self.direct() {
            return None;
        }
        let frame = vk::Rect2D::default().extent(vk::Extent2D {
            width: size[0],
            height: size[1],
        });
        self.area(frame, true).map(edges)
    }

    pub(crate) fn area(self, repaint: vk::Rect2D, denied: bool) -> Option<vk::Rect2D> {
        let [x, y, r, b] = self.clip.map(|v| (v - 0.5).ceil() as i32);
        let viewport = intersect(repaint, [x, y, r, b])?;
        if !denied && (self.opacity == 0. || self.style.opacity == 0) {
            return None;
        }
        if self.direct() {
            return Some(viewport);
        }
        let [x, y, r, b] = self.bounds;
        let halo = if denied {
            0.
        } else {
            (self.scale * f32::from(self.style.shadow)).max(0.5)
        };
        intersect(
            viewport,
            [
                (x - halo).floor() as i32,
                (y - halo).floor() as i32,
                (r + halo).ceil() as i32,
                (b + halo).ceil() as i32,
            ],
        )
    }

    pub(crate) fn constants(self, offset: vk::Offset2D, white: u16, backdrop: bool) -> [u32; 24] {
        let style = self.style;
        let mut values = [0; 24];
        values[..4].copy_from_slice(&self.bounds.map(f32::to_bits));
        values[4] = offset.x as u32;
        values[5] = offset.y as u32;
        values[6] = (f32::from(style.radius) * self.scale).to_bits();
        values[7] = (f32::from(style.ring) * self.scale).to_bits();
        if style.ring != 0 {
            values[8..11].copy_from_slice(&self.role.linear(white).map(f32::to_bits));
        }
        values[11] = (f32::from(style.shadow) * self.scale).to_bits();
        values[12] = (f32::from(style.shadow_alpha) / 255.).to_bits();
        values[13] = (f32::from(style.backdrop_dim) / 255.).to_bits();
        values[14] = style.gain(self.role).to_bits();
        values[15] = (self.opacity * f32::from(style.opacity) / 255.).to_bits();
        values[16] = (f32::from(white) / 100.).to_bits();
        if let Some(animation) = self.animation {
            values[17] = u32::from(backdrop);
            values[18..].copy_from_slice(&animation.constants().expect("validated animation"));
        }
        values
    }
}

pub(crate) fn edges(rect: vk::Rect2D) -> [i32; 4] {
    let vk::Offset2D { x, y } = rect.offset;
    [
        x,
        y,
        x + rect.extent.width as i32,
        y + rect.extent.height as i32,
    ]
}

pub(crate) fn intersect(rect: vk::Rect2D, [l, t, r, b]: [i32; 4]) -> Option<vk::Rect2D> {
    let [x, y, right, bottom] = edges(rect);
    let (x, y) = (x.max(l), y.max(t));
    let (r, b) = (r.min(right), b.min(bottom));
    (r > x && b > y).then(|| vk::Rect2D {
        offset: vk::Offset2D { x, y },
        extent: vk::Extent2D {
            width: (r - x) as u32,
            height: (b - y) as u32,
        },
    })
}
