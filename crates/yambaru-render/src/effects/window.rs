use std::io;
use std::path::Path;

use super::{compile, invalid, read_hook, validate_hook};

/// Window fragment event tags. An unconfigured hook has no snapshot at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Event {
    /// Existing redraws only: progress one, zero elapsed time and no timer.
    Stable = 0,
    Open   = 1,
    Resize = 2,
    Close  = 3,
}

/// One event snapshot for the composited window, not its individual surfaces.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Animation {
    pub event: Event,
    /// Normalized event progress, inclusive of both endpoints.
    pub progress: f32,
    /// Elapsed event time, not wall time.
    pub seconds: f32,
    /// Unclipped logical window size.
    pub extent: [f32; 2],
    /// Physical pixels per logical pixel on this output.
    pub scale: f32,
}

impl Animation {
    pub(crate) fn constants(self) -> Option<[u32; 6]> {
        if (self.event == Event::Stable && (self.progress != 1.0 || self.seconds != 0.0))
            || !(0.0..=1.0).contains(&self.progress)
            || !(0.0..=86_400.0).contains(&self.seconds)
            || !self.extent.iter().all(|&x| 0.0 < x && x <= 16_777_216.0)
            || !(0.0 < self.scale && self.scale <= 256.0)
        {
            return None;
        }
        Some([
            self.event as u32,
            self.progress.to_bits(),
            self.seconds.to_bits(),
            self.extent[0].to_bits(),
            self.extent[1].to_bits(),
            self.scale.to_bits(),
        ])
    }
}

/// A pointwise, event-time RGB transform. The compositor supplies values,
/// never texture handles, coordinates for further fetches, or output coverage.
#[derive(Debug, Eq, PartialEq)]
pub struct WindowProgram {
    words: Vec<u32>,
    backdrop: bool,
}

impl WindowProgram {
    /// Additional physical pixels beyond the compositor's draw bounds.
    pub const EXTRA_DRAW: u32 = 0;
    /// Physical pixels outside the center tap, for both source and backdrop.
    pub const SAMPLE_RADIUS: u32 = 0;
    /// Damage the window on event ticks only, never while idle.
    pub const TIME_DEPENDENT: bool = true;

    /// Load one straight-line function under the same limits as
    /// [`super::Program`].
    ///
    /// ```wgsl
    /// fn window(pixel: vec4f, backdrop: vec4f, uv: vec2f, event: u32,
    ///           progress: f32, seconds: f32, extent: vec2f, scale: f32,
    ///           white: f32) -> vec3f
    /// ```
    ///
    /// Omit the second argument to avoid copying earlier, permitted layers.
    /// `uv` is normalized within the logical window. Colors and reference
    /// white are linear BT.2020 in 100-nit units. Return premultiplied RGB;
    /// alpha, clipping, opacity and destination transfer remain
    /// compositor-owned.
    pub fn load(path: &Path) -> io::Result<Self> {
        let hook = read_hook(path)?;
        let backdrop = match validate_hook(&hook, "window")? {
            8 => false,
            9 => true,
            _ => return Err(invalid("expected a window hook with 8 or 9 inputs")),
        };
        // Only the typed adapter changes. The compositor fragment is identical
        // to the default pipeline and owns both center taps and their bounds.
        let second = if backdrop { "backdrop, " } else { "" };
        let source = format!(
            "{hook}\nfn shade_window(pixel: vec4f, backdrop: vec4f, uv: vec2f, event: \
             u32,\nprogress: f32, seconds: f32, extent: vec2f, scale: f32,\nwhite: f32) -> vec3f \
             {{\nreturn window(pixel, {second}uv, event, progress, seconds, extent, scale, \
             white);\n}}\n{}",
            include_str!("../window.wgsl"),
        );
        Ok(Self {
            words: compile(&source)?,
            backdrop,
        })
    }

    /// Whether this program requires the permitted preceding scene at this
    /// pixel.
    pub fn backdrop(&self) -> bool {
        self.backdrop
    }

    pub(crate) fn words(&self) -> &[u32] {
        &self.words
    }
}
