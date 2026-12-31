/// A power-of-two magnification level from 1× through 8×.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Zoom(u32);

impl Zoom {
    #[must_use]
    pub const fn increased(self) -> Self {
        Self(if self.0 < 3 { self.0 + 1 } else { 3 })
    }

    #[must_use]
    pub const fn decreased(self) -> Self {
        Self(self.0.saturating_sub(1))
    }

    /// Keep the anchor stationary to the nearest display pixel. Coordinates
    /// are output-local physical pixels, clamped to the output edges.
    /// Returns `None` for nonfinite anchors, empty outputs or pixel overflow.
    pub fn view(self, size: [u32; 2], anchor: [f64; 2]) -> Option<Magnification> {
        let travel = f64::from((1_u32 << self.0) - 1);
        let pan = |p: f64, extent: u32| {
            if !p.is_finite() {
                return None;
            }
            let offset = (p.clamp(0.0, f64::from(extent)) * travel).round();
            u32::try_from(offset as u64).ok()
        };
        let view = Magnification {
            zoom: self,
            pan: [pan(anchor[0], size[0])?, pan(anchor[1], size[1])?],
        };
        view.fits(size).then_some(view)
    }
}

/// An output-local viewport shared by display sampling and input mapping.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Magnification {
    zoom: Zoom,
    pan: [u32; 2],
}

impl Magnification {
    /// Right shift from magnified pixels to source texels.
    pub const fn shift(self) -> u32 {
        self.zoom.0
    }

    /// Offset of the viewport in magnified physical pixels.
    pub const fn pan(self) -> [u32; 2] {
        self.pan
    }

    /// Every destination pixel must admit a `u32` addition and map inside
    /// the source image. The exclusive edge can be one past `u32::MAX`.
    pub fn fits(self, size: [u32; 2]) -> bool {
        size.into_iter().zip(self.pan).all(|(extent, pan)| {
            let extent = u64::from(extent);
            let end = extent + u64::from(pan);
            extent != 0 && end <= 1 << 32 && end <= extent << self.shift()
        })
    }

    /// Map a continuous display position back to source pixels without
    /// snapping.
    pub fn unproject(self, pixel: [f64; 2]) -> [f64; 2] {
        let factor = f64::from(1_u32 << self.shift());
        [0, 1].map(|i| (pixel[i] + f64::from(self.pan[i])) / factor)
    }

    /// Source texel sampled by a destination pixel.
    pub fn source(self, at: [u32; 2]) -> [u32; 2] {
        [0, 1].map(|i| ((u64::from(at[i]) + u64::from(self.pan[i])) >> self.shift()) as u32)
    }
}
