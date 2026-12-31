use std::array::from_fn;

use super::{SRGB, Triple, WHITE, WIDE, basis, convert, coordinates, pq_code};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Destination {
    Hdr,
    Display,
    Capture,
}

impl Destination {
    fn mapped(self, [r, g, b]: Triple) -> (Triple, f64) {
        let (knee, peak) = match self {
            Self::Hdr => (1800.0, 2000.0),
            Self::Display => (0.99 * WHITE, WHITE),
            Self::Capture => (WHITE, 1.1 * WHITE),
        };
        let y = 0.2627 * r + 0.6780 * g + 0.0593 * b;
        if y <= 0.0 {
            return ([0.0; 3], peak);
        }
        let room = peak - knee;
        let gray = if y > knee {
            peak - room / (1.0 + (y - knee) / room)
        } else {
            y
        };
        let rgb = match self {
            Self::Hdr => [r, g, b],
            _ => convert([r, g, b], WIDE, SRGB),
        };
        (fit(rgb.map(|c| c * gray / y), gray, peak), peak)
    }

    pub fn codes(self, nits: Triple) -> Triple {
        let (mapped, peak) = self.mapped(nits);
        match self {
            Self::Hdr => mapped.map(pq_code),
            _ => mapped.map(|c| {
                let relative = c / peak;
                let signal = if relative <= 0.0031308 {
                    12.92 * relative
                } else {
                    1.055 * relative.powf(1.0 / 2.4) - 0.055
                };
                signal * 255.0
            }),
        }
    }

    pub fn quantize(self, nits: Triple, pos: [u32; 2], seed: u32) -> [u16; 3] {
        let threshold = threshold(pos, seed);
        self.codes(nits).map(|c| (c + threshold).floor() as u16)
    }
}

// Bradford chromatic adaptation, derived from the sRGB primaries rather
// than a copy of the fixture's D50 colorants. Basis vectors are columns.
fn pcs(linear: Triple) -> Triple {
    let cones = [
        [0.8951, -0.7502, 0.0389],
        [0.2664, 1.7135, -0.0685],
        [-0.1614, 0.0367, 1.0296],
    ];
    let apply = |basis: [Triple; 3], value: Triple| -> Triple {
        from_fn(|i| (0..3).map(|j| basis[j][i] * value[j]).sum())
    };
    let primaries = basis(SRGB);
    let source = apply(cones, apply(primaries, [1.; 3]));
    let target = apply(cones, [0.9642, 1., 0.8249]);
    let light = apply(cones, apply(primaries, linear));
    coordinates(from_fn(|i| light[i] * target[i] / source[i]), cones)
}

// Solve for the amounts of the monitor's three D50 colorants that produce
// the requested light. The fixture stores XYZ as signed 16.16; invert the
// specified power laws directly, without sampling the renderer's curves.
pub fn monitor_codes(nits: Triple, gains: Triple, matrix: [Triple; 3], gamma: Triple) -> Triple {
    let (mapped, peak) = Destination::Display.mapped(nits);
    let xyz = pcs(from_fn(|i| mapped[i] * gains[i] / peak));
    let columns = from_fn(|i| matrix.map(|row| (row[i] * 65536.0).round() / 65536.0));
    let rgb = coordinates(xyz, columns);
    from_fn(|i| 255.0 * rgb[i].clamp(0.0, 1.0).powf(1.0 / gamma[i]))
}

pub fn threshold([x, y]: [u32; 2], seed: u32) -> f64 {
    // Recurse from a 2x2 Bayer tile, using the low bits first.
    let x = x + (seed & 3);
    let y = y + ((seed >> 2) & 3);
    let tile = |x, y| [[0, 2], [3, 1]][(y % 2) as usize][(x % 2) as usize];
    let rank = tile(x, y) * 4 + tile(x / 2, y / 2);
    (f64::from(rank) + 0.5) / 16.0
}

// Intersect the line segment from equal-light gray to the desired color
// with the destination cube by bisection, not individual channel clipping.
fn fit(rgb: Triple, gray: f64, peak: f64) -> Triple {
    let inside = |rgb: Triple| rgb.iter().all(|c| (0.0..=peak).contains(c));
    if inside(rgb) {
        return rgb;
    }
    let sample = |t| rgb.map(|c| gray + (c - gray) * t);
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..53 {
        let mid = (low + high) * 0.5;
        if inside(sample(mid)) {
            low = mid;
        } else {
            high = mid;
        }
    }
    sample(low)
}
