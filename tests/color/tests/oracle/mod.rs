//! Independent optical model. Keep absolute light and transmittance in f64;
//! working units, half precision and packed pixels only enter at comparison.

use std::array::from_fn;

mod target;
pub use target::{Destination, monitor_codes, threshold};

pub const WHITE: f64 = 203.0;
type Triple = [f64; 3];

// IEC 61966-2-1 and ITU-R BT.2100-3 table 2, in CIE 1931 xy.
const SRGB: [[f64; 2]; 3] = [[0.640, 0.330], [0.300, 0.600], [0.150, 0.060]];
const WIDE: [[f64; 2]; 3] = [[0.708, 0.292], [0.170, 0.797], [0.131, 0.046]];

fn det([x, y, z]: Triple, [a, b, c]: Triple, [d, e, f]: Triple) -> f64 {
    x * (b * f - c * e) - y * (a * f - c * d) + z * (a * e - b * d)
}

// Coefficients of v in a basis of three XYZ columns, by Cramer's rule.
fn coordinates(v: Triple, [r, g, b]: [Triple; 3]) -> Triple {
    let volume = det(r, g, b);
    [det(v, g, b), det(r, v, b), det(r, g, v)].map(|n| n / volume)
}

fn basis(primaries: [[f64; 2]; 3]) -> [Triple; 3] {
    let xyz = |[x, y]: [f64; 2]| [x / y, 1.0, (1.0 - x - y) / y];
    let columns = primaries.map(xyz);
    let scale = coordinates(xyz([0.3127, 0.3290]), columns);
    from_fn(|i| columns[i].map(|v| v * scale[i]))
}

fn convert(rgb: Triple, src: [[f64; 2]; 3], dst: [[f64; 2]; 3]) -> Triple {
    let columns = basis(src);
    let xyz = from_fn(|i| (0..3).map(|k| rgb[k] * columns[k][i]).sum());
    coordinates(xyz, basis(dst))
}

// BT.2100-3, table 4. Invert the reference EOTF numerically rather than
// sharing a pair of forward/inverse approximations with the renderer.
pub fn pq_nits(signal: f64) -> f64 {
    let root = signal.powf(32.0 / 2523.0);
    let ratio = (4096.0 * root - 3424.0).max(0.0) / (32.0 * (2413.0 - 2392.0 * root));
    10_000.0 * ratio.powf(16384.0 / 2610.0)
}

pub fn pq_code(nits: f64) -> f64 {
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..53 {
        let mid = (low + high) * 0.5;
        if pq_nits(mid) < nits {
            low = mid;
        } else {
            high = mid;
        }
    }
    low * 1023.0
}

fn srgb_nits(signal: f64) -> f64 {
    let relative = if signal <= 0.04045 {
        signal / 12.92
    } else {
        ((signal + 0.055) / 1.055).powf(2.4)
    };
    WHITE * relative
}

#[derive(Clone, Copy, Debug)]
pub enum Source {
    Untagged,
    Pq,
}

#[derive(Clone, Copy, Debug)]
pub enum Alpha {
    Encoded,
    Linear,
    Straight,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Light {
    pub nits: Triple,
    pub transmittance: f64,
}

impl Light {
    pub fn decode(source: Source, mode: Alpha, rgb: Triple, alpha: f64) -> Self {
        let nits = if alpha == 0.0 {
            [0.0; 3]
        } else {
            let signal = match mode {
                Alpha::Encoded => rgb.map(|c| c / alpha),
                _ => rgb,
            };
            let linear = match source {
                Source::Untagged => convert(signal.map(srgb_nits), SRGB, WIDE),
                Source::Pq => signal.map(pq_nits),
            };
            match mode {
                Alpha::Linear => linear,
                _ => linear.map(|v| v * alpha),
            }
        };
        Self {
            nits,
            transmittance: 1.0 - alpha,
        }
    }

    pub fn over(self, back: Self) -> Self {
        Self {
            nits: from_fn(|i| self.nits[i] + self.transmittance * back.nits[i]),
            transmittance: self.transmittance * back.transmittance,
        }
    }
}
