use std::{fmt, io, time::Instant};

use ash::vk;

use crate::Texture;

#[derive(Debug)]
pub enum Error {
    NoDevice,
    ForeignTexture,
    StaleCommit,
    InvalidLayout,
    UnsupportedModifier,
    InvalidDmaBuf,
    NoMemoryType,
    Busy,
    Io(io::Error),
    Vulkan(vk::Result),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoDevice => "no matching Vulkan graphics device",
            Self::ForeignTexture => "texture belongs to another renderer",
            Self::StaleCommit => "imported commit belongs to another session",
            Self::InvalidLayout => "invalid image size, stride, offset or plane extent",
            Self::UnsupportedModifier => "unsupported DMA-BUF format and modifier",
            Self::InvalidDmaBuf => "not a DMA-BUF",
            Self::NoMemoryType => "no compatible Vulkan memory type",
            Self::Busy => "renderer at capacity",
            Self::Io(err) => return err.fmt(f),
            Self::Vulkan(err) => return err.fmt(f),
        })
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Vulkan(err) => Some(err),
            _ => None,
        }
    }
}

impl From<vk::Result> for Error {
    fn from(err: vk::Result) -> Self {
        Self::Vulkan(err)
    }
}

impl From<io::Error> for Error {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// Single-plane, little-endian DRM RGB formats. The X byte is ignored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Argb8888,
    Xrgb8888,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub size: [u32; 2],
    pub format: Format,
    pub offset: u32,
    pub stride: u32,
}

impl Layout {
    /// Validate the visible bytes, including the last row but not its padding.
    pub fn validate(self, bytes: u64) -> Result<(), Error> {
        let [w, h] = self.size.map(u64::from);
        let stride = u64::from(self.stride);
        if w == 0 || h == 0 || w * 4 > stride {
            return Err(Error::InvalidLayout);
        }
        // offset + stride * h fits u64 because all fields are u32.
        let end = u64::from(self.offset) + stride * (h - 1) + w * 4;
        if end > bytes {
            return Err(Error::InvalidLayout);
        }
        Ok(())
    }
}

/// Transform already applied by the client, in wl_output.transform order.
/// Sampling maps a destination point to the corresponding buffer texel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Transform {
    Normal,
    Rotate90,
    Rotate180,
    Rotate270,
    Flipped,
    Flipped90,
    Flipped180,
    Flipped270,
}

#[derive(Clone, Copy, Debug)]
pub struct Draw<'a> {
    pub texture: &'a Texture,
    /// Destination in physical output pixels, before clipping to the output.
    pub origin: [i32; 2],
    pub size: [u32; 2],
    /// x, y, width, height in raw buffer texels, sampled at pixel centers.
    pub source: [f32; 4],
    pub transform: Transform,
    /// Additional opacity in [0, 1], applied after transfer decoding.
    pub opacity: f32,
}

impl<'a> Draw<'a> {
    /// Draw the entire texture at its native size, preserving source alpha.
    pub fn new(texture: &'a Texture, origin: [i32; 2]) -> Self {
        let size = texture.size();
        Self {
            texture,
            origin,
            size,
            source: [0.0, 0.0, size[0] as f32, size[1] as f32],
            transform: Transform::Normal,
            opacity: 1.0,
        }
    }

    pub(crate) fn validate(self) -> Result<(), Error> {
        let [x, y, w, h] = self.source;
        let [width, height] = self.texture.size();
        if !self.size.contains(&0)
            && (0.0..=1.0).contains(&self.opacity)
            && x >= 0.0
            && y >= 0.0
            && w > 0.0
            && h > 0.0
            && x + w <= width as f32
            && y + h <= height as f32
        {
            Ok(())
        } else {
            Err(Error::InvalidLayout)
        }
    }

    pub(crate) fn clip(self, target: [u32; 2]) -> Option<vk::Rect2D> {
        if self.opacity == 0.0 {
            return None;
        }
        let [x, y] = self.origin;
        let [w, h] = self.size;
        let [width, height] = target;
        let right = x.saturating_add_unsigned(w).min(width as i32);
        let bottom = y.saturating_add_unsigned(h).min(height as i32);
        let x = x.max(0);
        let y = y.max(0);
        (x < right && y < bottom).then(|| vk::Rect2D {
            offset: vk::Offset2D { x, y },
            extent: vk::Extent2D {
                width: (right - x) as u32,
                height: (bottom - y) as u32,
            },
        })
    }
}

/// Identity survives a hotplug or an obsolete frame finishing late.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub epoch: u64,
    pub output: u64,
    pub generation: u64,
    pub frame: u64,
    pub revision: u64,
}

/// A permitted scene in physical pixels, ordered back to front. Cursor origin
/// already accounts for its hotspot. `readback` requests linear RGBA16F pixels
/// independently of any SDR output produced by [`crate::Renderer::submit_sdr`].
#[derive(Clone, Copy, Debug)]
pub struct Plan<'a> {
    pub target: Target,
    pub size: [u32; 2],
    pub deadline: Instant,
    pub draws: &'a [Draw<'a>],
    pub cursor: Option<Draw<'a>>,
    pub readback: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_extent_includes_offset_and_final_row() {
        let layout = Layout {
            size: [2, 2],
            format: Format::Argb8888,
            offset: 7,
            stride: 12,
        };
        assert!(layout.validate(27).is_ok());
        assert!(layout.validate(26).is_err());
        assert!(
            Layout {
                stride: 7,
                ..layout
            }
            .validate(100)
            .is_err()
        );
        for size in [[0, 1], [1, 0], [u32::MAX, 1], [1, u32::MAX]] {
            assert!(Layout { size, ..layout }.validate(100).is_err());
        }
    }
}
