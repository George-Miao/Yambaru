mod curve;
mod icc;

use std::fmt;
use std::sync::Arc;

/// The monitor profile cannot be represented by an SDR matrix and three curves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvalidProfile {
    Header,
    Directory,
    UnsupportedTransform,
    Matrix,
    Curve,
}

impl fmt::Display for InvalidProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Header => "expected a v2 or v4 RGB monitor profile with an XYZ D50 PCS",
            Self::Directory => "invalid ICC tag directory or missing monitor tag",
            Self::UnsupportedTransform => {
                "ICC lookup tables and video card gamma tables are unsupported"
            }
            Self::Matrix => "invalid ICC monitor white point or colorants",
            Self::Curve => "invalid or unsupported ICC tone reproduction curve",
        })
    }
}

impl std::error::Error for InvalidProfile {}

/// An immutable output transform for an SDR display, not for capture or HDR.
/// Equality compares the effective transform, not profile metadata.
#[derive(Clone, PartialEq, Eq)]
pub struct Calibration(Arc<Transform>);

#[derive(PartialEq)]
struct Transform {
    matrix: [[f32; 3]; 3],
    thresholds: curve::Thresholds,
}

// Admission bounds every matrix component and threshold to a finite value.
impl Eq for Transform {}

impl fmt::Debug for Calibration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Calibration")
            .field("matrix", &self.0.matrix)
            .finish_non_exhaustive()
    }
}

impl Calibration {
    pub const MAX_BYTES: usize = 4 * 1024 * 1024;

    /// Validates a complete ICC v2/v4 RGB monitor profile. Only matrix/TRC
    /// transforms are supported. No profile bytes are kept after admission.
    ///
    /// Rejects profiles over [`Self::MAX_BYTES`] or 1024 tags, including
    /// sampled curves over 65536 entries. The SDR path requires monotone
    /// curves spanning at least half the linear range and power exponents
    /// between 1/8 and 8.
    pub fn from_icc(bytes: &[u8]) -> Result<Self, InvalidProfile> {
        let profile = icc::Profile::parse(bytes)?;
        Ok(Self(Arc::new(Transform {
            matrix: profile.matrix,
            thresholds: curve::prepare(profile.trcs)?,
        })))
    }

    /// Row-major matrix mapping a linear sRGB column vector to linear device
    /// RGB.
    pub fn matrix(&self) -> [[f32; 3]; 3] {
        self.0.matrix
    }

    /// Monitor response at the 255 quantization boundaries for each of
    /// the 16 Bayer ranks, grouped first by channel (R, G, B) then rank.
    /// Each texel contains one little-endian f32 light level.
    pub fn bayer_thresholds(&self) -> &[[[u8; 4]; 255]] {
        &self.0.thresholds.bayer
    }

    /// Nearest 8-bit device codes for normalized linear sRGB, after
    /// tone mapping and temperature. The software path does not dither.
    pub fn encode(&self, [r, g, b]: [f32; 3]) -> [u8; 3] {
        std::array::from_fn(|channel| {
            let [x, y, z] = self.0.matrix[channel];
            let light = (x * r + y * g + z * b).clamp(0., 1.);
            self.0.thresholds.nearest[channel].partition_point(|&cutoff| cutoff <= light) as u8
        })
    }
}

fn fixed(word: [u8; 4]) -> f64 {
    f64::from(i32::from_be_bytes(word)) / 65536.
}
