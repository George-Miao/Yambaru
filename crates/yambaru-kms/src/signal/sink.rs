use super::SignalFailure::{self, Colorimetry, Edid, Luminance, Metadata, Pq};

// CTA-861 extended data blocks. Never merge partial HDR descriptors: the
// luminance and static metadata type must belong to the same PQ declaration.
pub(super) fn peak(edid: &[u8], white: u16) -> Result<u16, SignalFailure> {
    let (blocks, trailing) = edid.as_chunks::<128>();
    let (base, extensions) = blocks.split_first().ok_or(Edid)?;
    // HDMI 2.1 §10.3.6: the sole HF-EEODB occupies bytes 4..=6 of
    // extension 1, inside its CTA data block collection. Linux publishes
    // the larger allocation but iterates only the overridden block count.
    let declared = usize::from(base[126]);
    let (count, mut start) = match extensions.first() {
        Some([2, 3..=255, 7..=127, _, 0xe2, 0x78, count @ 1..=255, ..]) if declared != 0 => {
            (usize::from(*count), 7)
        }
        _ => (declared, 4),
    };
    if !trailing.is_empty()
        || !base.starts_with(&[0, 255, 255, 255, 255, 255, 255, 0])
        || extensions.len() != declared.max(count)
        || base[20] & 0x80 == 0
        || blocks
            .iter()
            .any(|block| block.iter().copied().fold(0_u8, u8::wrapping_add) != 0)
    {
        return Err(Edid);
    }
    let mut hdr = None;
    let mut bt2020 = false;
    for ext in &extensions[..count] {
        if ext[0] != 2 || ext[1] < 3 || ext[2] == 0 {
            continue;
        }
        let mut blocks = ext[..127].get(start..usize::from(ext[2])).ok_or(Edid)?;
        start = 4;
        while let Some((&header, rest)) = blocks.split_first() {
            let (block, tail) = rest
                .split_at_checked(usize::from(header & 31))
                .ok_or(Edid)?;
            blocks = tail;
            if header >> 5 != 7 {
                continue;
            }
            match block {
                // Linux permits both RGB and non-constant-luminance YCC on
                // a BT2020_RGB connector. Check both advertised colorimetries.
                [5, flags, _] => bt2020 |= flags & 0xc0 == 0xc0,
                [6, _, _, ..] if block.len() <= 6 && hdr.is_none() => hdr = Some(block),
                // Any further HF-EEODB is misplaced, malformed or repeated.
                [] | [5 | 6 | 0x78, ..] => return Err(Edid),
                _ => {}
            }
        }
    }
    let hdr = hdr.ok_or(Pq)?;
    if hdr[1] & 4 == 0 {
        return Err(Pq);
    }
    if hdr[2] & 1 == 0 {
        return Err(Metadata);
    }
    if !bt2020 {
        return Err(Colorimetry);
    }
    // Zero or omitted Desired Content Max Luminance means unspecified.
    let code = *hdr.get(3).filter(|&&code| code != 0).ok_or(Luminance)?;
    let peak = (50.0 * (f64::from(code) / 32.0).exp2())
        .round()
        .min(10_000.0) as u16;
    if white == 0 || 10 * u32::from(white) > 9 * u32::from(peak) {
        return Err(Luminance);
    }
    Ok(peak)
}

// Linux hdr_output_metadata: native-endian u32 descriptor ID, 26-byte
// hdr_metadata_infoframe and two zero padding bytes. Serialize explicitly so
// no uninitialized Rust padding crosses the ioctl boundary.
pub(crate) fn metadata(peak: u16) -> [u8; 32] {
    let mut blob = [0; 32];
    blob[4] = 2; // SMPTE ST 2084, static metadata type 1 (ID zero).
    let fields: [u16; 12] = [
        // BT.2020 RGB and D65, in units of 0.00002.
        35400, 14600, 8500, 39850, 6550, 2300, 15635, 16450,
        // Mastering range .005 to target peak. No measured MaxCLL/MaxFALL.
        peak, 50, 0, 0,
    ];
    blob[6..30].copy_from_slice(fields.map(u16::to_ne_bytes).as_flattened());
    blob
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    fn checksum(block: &mut [u8]) {
        block[127] = block[..127].iter().copied().fold(0_u8, u8::wrapping_sub);
    }

    pub(in crate::signal) fn display() -> [u8; 256] {
        let mut edid = [0; 256];
        edid[1..7].fill(255);
        edid[18..21].copy_from_slice(&[1, 4, 0xb5]);
        edid[126] = 1;
        checksum(&mut edid[..128]);
        edid[128..141].copy_from_slice(&[2, 3, 13, 0, 0xe3, 5, 0xc0, 0, 0xe4, 6, 5, 1, 128]);
        checksum(&mut edid[128..]);
        edid
    }

    fn overridden() -> [u8; 384] {
        let mut edid = [0; 384];
        let ordinary = display();
        edid[..128].copy_from_slice(&ordinary[..128]);
        edid[128..135].copy_from_slice(&[2, 3, 7, 0, 0xe2, 0x78, 2]);
        checksum(&mut edid[128..256]);
        edid[256..].copy_from_slice(&ordinary[128..]);
        edid
    }

    #[test]
    fn hdmi_forum_override_controls_which_blocks_can_enable_hdr() {
        let mut edid = overridden();
        assert_eq!(peak(&edid, 203), Ok(800));
        assert_eq!(peak(&edid[..256], 203), Err(Edid));
        assert_eq!(peak(&edid[..383], 203), Err(Edid));
        edid[383] ^= 1;
        assert_eq!(peak(&edid, 203), Err(Edid));
        edid[383] ^= 1;
        edid[126] = 2;
        checksum(&mut edid[..128]);
        edid[134] = 1;
        checksum(&mut edid[128..256]);
        assert_eq!(peak(&edid, 203), Err(Pq));
    }

    #[test]
    fn reject_malformed_duplicate_or_misplaced_overrides_even_when_base_count_fits() {
        for (index, value) in [(2, 6), (4, 0xe1), (6, 0), (6, 3)] {
            let mut edid = overridden();
            edid[126] = 2;
            checksum(&mut edid[..128]);
            edid[128 + index] = value;
            checksum(&mut edid[128..256]);
            assert_eq!(peak(&edid, 203), Err(Edid));
        }
        let mut edid = overridden();
        edid[130] = 10;
        edid.copy_within(132..135, 135);
        checksum(&mut edid[128..256]);
        assert_eq!(peak(&edid, 203), Err(Edid));
        edid[126] = 2;
        checksum(&mut edid[..128]);
        edid[132..135].copy_from_slice(&[0x42, 16, 31]);
        checksum(&mut edid[128..256]);
        assert_eq!(peak(&edid, 203), Err(Edid));
    }

    #[test]
    fn require_sdr_white_headroom_and_single_valid_descriptor() {
        let mut edid = display();
        assert_eq!(peak(&edid, 720), Ok(800));
        assert_eq!(peak(&edid, 721), Err(Luminance));
        assert_eq!(peak(&edid[..128], 203), Err(Edid));
        edid[150] = 1;
        assert_eq!(peak(&edid, 203), Err(Edid));
        edid.copy_within(136..141, 141);
        edid[130] = 18;
        checksum(&mut edid[128..]);
        assert_eq!(peak(&edid, 203), Err(Edid));
    }

    #[test]
    fn never_infer_hdr_from_colorimetry_or_hlg_alone() {
        for (index, value, failure) in [
            (2, 128, Edid),
            (2, 12, Edid),
            (6, 0x80, Colorimetry),
            (6, 0x40, Colorimetry),
            (10, 9, Pq),
            (11, 0, Metadata),
            (12, 0, Luminance),
        ] {
            let mut edid = display();
            edid[128 + index] = value;
            checksum(&mut edid[128..]);
            assert_eq!(peak(&edid, 203), Err(failure));
        }
    }

    #[test]
    fn hdmi_type_one_preserves_primaries_and_luminance_units() {
        let blob = metadata(1000);
        assert_eq!(blob[..6], [0, 0, 0, 0, 2, 0]);
        let word = |i| u16::from_ne_bytes([blob[i], blob[i + 1]]);
        assert_eq!((word(6), word(8)), (35400, 14600));
        assert_eq!((word(18), word(20)), (15635, 16450));
        assert_eq!((word(22), word(24)), (1000, 50));
        assert_eq!(blob[26..], [0; 6]);
    }
}
