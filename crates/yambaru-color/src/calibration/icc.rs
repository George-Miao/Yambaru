use InvalidProfile::{Directory, Header, Matrix, UnsupportedTransform};

use super::{Calibration, InvalidProfile, fixed};

pub(super) struct Profile<'a> {
    pub matrix: [[f32; 3]; 3],
    pub trcs: [&'a [u8]; 3],
}

struct Tag<'a> {
    name: [u8; 4],
    start: usize,
    data: &'a [u8],
}

impl<'a> Profile<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self, InvalidProfile> {
        let (words, padding) = bytes.as_chunks::<4>();
        let (header, entries) = words.split_first_chunk::<33>().ok_or(Header)?;
        let [version, revision, reserved, last] = header[2];
        if bytes.len() > Calibration::MAX_BYTES
            || !padding.is_empty()
            || u32::from_be_bytes(header[0]) as usize != bytes.len()
            || !matches!(version, 2 | 4)
            || revision >> 4 > 4
            || revision & 15 > 9
            || reserved != 0
            || last != 0
            || &header[3] != b"mntr"
            || &header[4] != b"RGB "
            || &header[5] != b"XYZ "
            || &header[9] != b"acsp"
            || u32::from_be_bytes(header[16]) > 3
            || !d50([header[17], header[18], header[19]].map(fixed))
            || header[25..32].iter().any(|word| *word != [0; 4])
        {
            return Err(Header);
        }

        let count = u32::from_be_bytes(header[32]) as usize;
        if !(7..=1024).contains(&count) {
            return Err(Directory);
        }
        let entries = entries.get(..count * 3).ok_or(Directory)?;
        let mut tags = Vec::with_capacity(count);
        for &[name, offset, size] in entries.as_chunks::<3>().0 {
            let start = u32::from_be_bytes(offset) as usize;
            let len = u32::from_be_bytes(size) as usize;
            if start < 132 + count * 12 || !start.is_multiple_of(4) || len < 8 {
                return Err(Directory);
            }
            let data = bytes
                .get(start..)
                .and_then(|tail| tail.get(..len))
                .ok_or(Directory)?;
            if data[4..8] != [0; 4] {
                return Err(Directory);
            }
            // Don't silently fall back to colorants when the profile supplies a
            // higher-priority transform or depends on video card calibration.
            if matches!(&name[..3], b"A2B" | b"B2A" | b"D2B" | b"B2D")
                || &name == b"vcgt"
                || matches!(
                    &data[..4],
                    b"mft1" | b"mft2" | b"mAB " | b"mBA " | b"mpet" | b"vcgt"
                )
            {
                return Err(UnsupportedTransform);
            }
            tags.push(Tag { name, start, data });
        }

        // The same element may serve multiple tags. No other aliasing is legal.
        tags.sort_unstable_by_key(|tag| tag.start);
        for pair in tags.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            if b.start < a.start + a.data.len()
                && (a.start != b.start || a.data.len() != b.data.len())
            {
                return Err(Directory);
            }
        }
        tags.sort_unstable_by_key(|tag| tag.name);
        if tags.windows(2).any(|pair| pair[0].name == pair[1].name) {
            return Err(Directory);
        }
        let tag = |name| -> Result<&'a [u8], InvalidProfile> {
            let index = tags
                .binary_search_by_key(name, |tag| tag.name)
                .map_err(|_| Directory)?;
            Ok(tags[index].data)
        };

        // V2 can record the actual media white. The colorants, however, are
        // already in the D50 PCS: don't adapt them a second time.
        let white = xyz(tag(b"wtpt")?)?;
        if (version == 4 && !d50(white))
            || (white[1] - 1.).abs() > 0.001
            || white.iter().any(|&value| value <= 0. || value > 2.)
        {
            return Err(Matrix);
        }
        Ok(Self {
            matrix: matrix([
                xyz(tag(b"rXYZ")?)?,
                xyz(tag(b"gXYZ")?)?,
                xyz(tag(b"bXYZ")?)?,
            ])?,
            trcs: [tag(b"rTRC")?, tag(b"gTRC")?, tag(b"bTRC")?],
        })
    }
}

fn d50(xyz: [f64; 3]) -> bool {
    xyz.into_iter()
        .zip([0.9642, 1., 0.8249])
        .all(|(a, b)| (a - b).abs() <= 0.001)
}

fn xyz(tag: &[u8]) -> Result<[f64; 3], InvalidProfile> {
    match tag.as_chunks::<4>() {
        (&[kind, _, x, y, z], []) if &kind == b"XYZ " => Ok([x, y, z].map(fixed)),
        _ => Err(Matrix),
    }
}

fn matrix(columns: [[f64; 3]; 3]) -> Result<[[f32; 3]; 3], InvalidProfile> {
    // Adapted wide-gamut primaries can have small negative XYZ components.
    let [r, g, b] = columns;
    if columns.iter().flatten().any(|v| !(-0.5..=2.).contains(v))
        || (0..3).any(|i| !(0.5..=1.5).contains(&(r[i] + g[i] + b[i])))
    {
        return Err(Matrix);
    }

    fn cross([a, b, c]: [f64; 3], [x, y, z]: [f64; 3]) -> [f64; 3] {
        [b * z - c * y, c * x - a * z, a * y - b * x]
    }
    let adjugate = [cross(g, b), cross(b, r), cross(r, g)];
    let [x, y, z] = adjugate[0];
    let det = r[0] * x + r[1] * y + r[2] * z;
    if det == 0. {
        return Err(Matrix);
    }
    let inverse = adjugate.map(|row| row.map(|v| v / det));

    // Limit amplification of the 16-bit fractional input error by bounding
    // the Frobenius condition number (invariant under transposition).
    let norm_squared = |m: &[[f64; 3]; 3]| m.iter().flatten().map(|v| v * v).sum::<f64>();
    if norm_squared(&columns) * norm_squared(&inverse) > 64. * 64. {
        return Err(Matrix);
    }

    // Linear sRGB primaries (D65 xy = 0.3127, 0.3290) Bradford-adapted
    // to the ICC PCS illuminant XYZ = 0.9642, 1, 0.8249. A generic CIE D50
    // table targets a different white, visible in near-black channels.
    const SRGB_D50: [[f64; 3]; 3] = [
        [0.436041251616, 0.385112910798, 0.143045837586],
        [0.222484540229, 0.716905078608, 0.060610381162],
        [0.013920187471, 0.097067238697, 0.713912573832],
    ];
    Ok(inverse.map(|[x, y, z]| {
        std::array::from_fn(|i| {
            (x * SRGB_D50[0][i] + y * SRGB_D50[1][i] + z * SRGB_D50[2][i]) as f32
        })
    }))
}
