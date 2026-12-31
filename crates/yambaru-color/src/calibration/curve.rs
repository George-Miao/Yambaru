//! Quantize against forward TRC boundaries. Sampling a uniformly spaced
//! inverse table would interpolate across the jump at a flat stretch of
//! the device curve. There are only 255 output transitions for each of the
//! 16 ordered rounding offsets, so all thresholds fit in one small texture.

use InvalidProfile::Curve;

use super::{InvalidProfile, fixed};

const RANKS: usize = 16;
const STEPS: usize = u8::MAX as usize;
type Row = [[u8; 4]; STEPS];

#[derive(PartialEq)]
pub(super) struct Thresholds {
    pub bayer: Vec<Row>,
    pub nearest: [[f32; STEPS]; 3],
}

pub(super) fn prepare(tags: [&[u8]; 3]) -> Result<Thresholds, InvalidProfile> {
    let mut tables = Thresholds {
        bayer: Vec::with_capacity(3 * RANKS),
        nearest: [[0.; STEPS]; 3],
    };
    for (channel, tag) in tags.into_iter().enumerate() {
        if let Some(shared) = tags[..channel]
            .iter()
            .position(|&other| std::ptr::eq(tag, other))
        {
            tables.nearest[channel] = tables.nearest[shared];
            let start = shared * RANKS;
            tables.bayer.extend_from_within(start..start + RANKS);
            continue;
        }
        let (&[kind, _, spec], _) = tag
            .as_chunks::<4>()
            .0
            .split_first_chunk::<3>()
            .ok_or(Curve)?;
        let bytes = &tag[12..];
        let params = match &kind {
            b"curv" => {
                let count = u32::from_be_bytes(spec) as usize;
                let (values, tail) = bytes.as_chunks::<2>();
                if count > 65536 || count != values.len() || !tail.is_empty() {
                    return Err(Curve);
                }
                match values {
                    [] => gamma(1.),
                    &[word] => gamma(f64::from(u16::from_be_bytes(word)) / 256.),
                    _ => {
                        tables.fill(channel, sampled(values)?);
                        continue;
                    }
                }
            }
            b"para" => parameters(spec, bytes)?,
            _ => return Err(Curve),
        };
        tables.fill(channel, power(params)?);
    }
    Ok(tables)
}

impl Thresholds {
    fn fill(&mut self, channel: usize, transfer: impl Fn(f64) -> f32) {
        // floor(code * 255 + bias) >= k iff linear light crosses the
        // forward response at (k - bias) / 255. No inversion on the hot path.
        let row = |bias: f64| -> [f32; STEPS] {
            std::array::from_fn(|i| transfer((i as f64 + 1. - bias) / STEPS as f64))
        };
        self.nearest[channel] = row(0.5);
        for rank in 0..RANKS {
            let bias = (rank as f64 + 0.5) / RANKS as f64;
            self.bayer.push(row(bias).map(f32::to_le_bytes));
        }
    }
}

// The inverse chooses the first code on a plateau, except at white. Later
// codes must wait for strictly greater light, including at a constant toe.
fn boundary(light: f64, strict: bool) -> f32 {
    // Round up to the least representable light that passes the original
    // comparison. Do not clamp the curve: a threshold above unit light
    // must stay unreachable, including after a strict plateau at 1.
    let value = light as f32;
    let rounded = f64::from(value);
    if rounded < light || (strict && rounded == light) {
        value.next_up()
    } else {
        value
    }
}

fn sampled(values: &[[u8; 2]]) -> Result<impl Fn(f64) -> f32 + '_, InvalidProfile> {
    let value = move |i: usize| f64::from(u16::from_be_bytes(values[i]));
    let last = values.len() - 1;
    let white = value(last);
    if !values.is_sorted() || white - value(0) < 0.5 * f64::from(u16::MAX) {
        return Err(Curve);
    }
    Ok(move |code: f64| {
        let position = code * last as f64;
        // All quantization boundaries are strictly inside (0,1). Include
        // the left segment when the boundary lands exactly on a sample.
        let right = position.ceil() as usize;
        let a = value(right - 1);
        let b = value(right);
        let light = b - (b - a) * (right as f64 - position);
        boundary(light / f64::from(u16::MAX), a == b && b != white)
    })
}

fn gamma(g: f64) -> [f64; 7] {
    [g, 1., 0., 0., 0., 0., 0.]
}

// Normalize ICC functions 0-4 to type 4: (a*x+b)^g+e above d, c*x+f below.
fn parameters(spec: [u8; 4], bytes: &[u8]) -> Result<[f64; 7], InvalidProfile> {
    let [0, function, 0, 0] = spec else {
        return Err(Curve);
    };
    let (words, tail) = bytes.as_chunks::<4>();
    let mut p = [0.; 7];
    if !tail.is_empty() || words.len() > p.len() {
        return Err(Curve);
    }
    for (value, &word) in p.iter_mut().zip(words) {
        *value = fixed(word);
    }
    Ok(match (function, &p[..words.len()]) {
        (0, &[g]) => gamma(g),
        (1, &[g, a, b]) if a > 0. => [g, a, b, 0., (-b / a).max(0.), 0., 0.],
        (2, &[g, a, b, c]) if a > 0. => [g, a, b, 0., (-b / a).max(0.), c, c],
        (3, &[g, a, b, c, d]) => [g, a, b, c, d, 0., 0.],
        (4, &[g, a, b, c, d, e, f]) => [g, a, b, c, d, e, f],
        _ => return Err(Curve),
    })
}

fn power([g, a, b, c, d, e, f]: [f64; 7]) -> Result<impl Fn(f64) -> f32, InvalidProfile> {
    // Check both branches analytically, including joins narrower than one LUT
    // cell. Allow fixed-point rounding at the join and at unit white.
    const ROUNDING: f64 = 2. / 65536.;
    if !(0.125..=8.).contains(&g) || a <= 0. || c < 0. || !(0.0..=1.0).contains(&d) || d < -b / a {
        return Err(Curve);
    }
    let high = (a * d + b).max(0.).powf(g) + e;
    let low = c * d + f;
    let black = if d == 0. { high } else { f };
    let white = (a + b).powf(g) + e;
    if high < 0.
        || black < 0.
        || white > 1. + ROUNDING
        || white - black < 0.5
        || (d > 0. && (high - low).abs() > ROUNDING)
    {
        return Err(Curve);
    }

    Ok(move |x: f64| {
        // At an ascending discontinuity d itself is the inverse of the
        // whole gap. The left limit sets the transition at that boundary.
        if x <= d {
            return boundary(c * x + f, c == 0.);
        }
        let value = (a * x + b).max(0.).powf(g) + e;
        // Repair a descending join with a plateau. Interior codes wait
        // for greater light unless the plateau extends through white.
        if d > 0. && value <= low {
            boundary(low, low < white)
        } else {
            boundary(value, value == black)
        }
    })
}
