//! Synthetic RGB monitor profiles for the color, output and scanout tests.

/// D50-adapted colorants, one primary per column.
pub const SRGB_D50: [[f64; 3]; 3] = [
    [0.436041, 0.385113, 0.143046],
    [0.222485, 0.716905, 0.060610],
    [0.013920, 0.097067, 0.713913],
];

pub fn monitor(gamma: [f64; 3]) -> Vec<u8> {
    matrix_profile(SRGB_D50, gamma)
}

pub fn matrix_profile(matrix: [[f64; 3]; 3], gamma: [f64; 3]) -> Vec<u8> {
    build(matrix, gamma.map(curve))
}

pub fn sampled(values: &[u16]) -> Vec<u8> {
    let mut curve = b"curv\0\0\0\0".to_vec();
    curve.extend_from_slice(&(values.len() as u32).to_be_bytes());
    curve.extend(values.iter().flat_map(|v| v.to_be_bytes()));
    build(SRGB_D50, [curve.clone(), curve.clone(), curve])
}

/// ICC parametric function 1: a constant black toe followed by a power.
pub fn black_toe(g: f64, a: f64, b: f64) -> Vec<u8> {
    let mut curve = b"para\0\0\0\0\0\x01\0\0".to_vec();
    for value in [g, a, b] {
        curve.extend_from_slice(&((value * 65536.).round() as i32).to_be_bytes());
    }
    build(SRGB_D50, [curve.clone(), curve.clone(), curve])
}

fn build(matrix: [[f64; 3]; 3], [r, g, b]: [Vec<u8>; 3]) -> Vec<u8> {
    const WHITE: [f64; 3] = [0.9642, 1., 0.8249];
    let tags = [
        (b"desc", text("Test display")),
        (b"cprt", text("Test data")),
        (b"wtpt", xyz(WHITE)),
        (b"rXYZ", xyz(matrix.map(|row| row[0]))),
        (b"gXYZ", xyz(matrix.map(|row| row[1]))),
        (b"bXYZ", xyz(matrix.map(|row| row[2]))),
        (b"rTRC", r),
        (b"gTRC", g),
        (b"bTRC", b),
    ];
    let mut file = vec![0; 132 + tags.len() * 12];
    file[8..12].copy_from_slice(&0x04300000u32.to_be_bytes());
    file[12..24].copy_from_slice(b"mntrRGB XYZ ");
    for (dst, value) in file[24..36]
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .zip([2024u16, 1, 1, 0, 0, 0])
    {
        *dst = value.to_be_bytes();
    }
    file[36..40].copy_from_slice(b"acsp");
    file[68..80].copy_from_slice(&xyz(WHITE)[8..]);
    file[128..132].copy_from_slice(&(tags.len() as u32).to_be_bytes());
    for (index, (name, tag)) in tags.into_iter().enumerate() {
        let start = 132 + 12 * index;
        let offset = file.len() as u32;
        file[start..start + 4].copy_from_slice(name);
        file[start + 4..start + 8].copy_from_slice(&offset.to_be_bytes());
        file[start + 8..start + 12].copy_from_slice(&(tag.len() as u32).to_be_bytes());
        file.extend_from_slice(&tag);
        file.resize(file.len().next_multiple_of(4), 0);
    }
    let size = file.len() as u32;
    file[..4].copy_from_slice(&size.to_be_bytes());
    file
}

fn xyz(point: [f64; 3]) -> Vec<u8> {
    let mut data = b"XYZ \0\0\0\0".to_vec();
    for value in point {
        data.extend_from_slice(&((value * 65536.).round() as i32).to_be_bytes());
    }
    data
}

fn curve(gamma: f64) -> Vec<u8> {
    let mut data = b"curv\0\0\0\0\0\0\0\x01".to_vec();
    data.extend_from_slice(&((gamma * 256.).round() as u16).to_be_bytes());
    data
}

fn text(label: &str) -> Vec<u8> {
    let mut data = b"mluc\0\0\0\0".to_vec();
    for value in [
        1u32,
        12,
        u32::from_be_bytes(*b"enUS"),
        2 * label.encode_utf16().count() as u32,
        28,
    ] {
        data.extend_from_slice(&value.to_be_bytes());
    }
    data.extend(label.encode_utf16().flat_map(u16::to_be_bytes));
    data
}
