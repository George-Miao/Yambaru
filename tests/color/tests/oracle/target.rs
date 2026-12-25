use super::{SRGB, Triple, WHITE, WIDE, convert, pq_code};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Destination {
    Hdr,
    Display,
    Capture,
}

impl Destination {
    pub fn codes(self, [r, g, b]: Triple) -> Triple {
        let y = 0.2627 * r + 0.6780 * g + 0.0593 * b;
        if y <= 0.0 {
            return [0.0; 3];
        }
        let (knee, peak) = match self {
            Self::Hdr => (1800.0, 2000.0),
            Self::Display => (0.99 * WHITE, WHITE),
            Self::Capture => (WHITE, 1.1 * WHITE),
        };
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
        let mapped = fit(rgb.map(|c| c * gray / y), gray, peak);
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

    pub fn quantize(self, nits: Triple, [x, y]: [u32; 2], seed: u32) -> [u16; 3] {
        // Recurse from a 2x2 Bayer tile, using the low bits first.
        let x = x + (seed & 3);
        let y = y + ((seed >> 2) & 3);
        let tile = |x, y| [[0, 2], [3, 1]][(y % 2) as usize][(x % 2) as usize];
        let rank = tile(x, y) * 4 + tile(x / 2, y / 2);
        let threshold = (f64::from(rank) + 0.5) / 16.0;
        self.codes(nits).map(|c| (c + threshold).floor() as u16)
    }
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
