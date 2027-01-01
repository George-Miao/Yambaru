use std::io;

use smithay::utils::Transform;
use yambaru_kms::Encoding;

use super::{STRIP, Slot};

impl Slot<'_> {
    // The source is upright and already packed for this sink. Fit the whole
    // picture, including the bars, before applying the panel rotation.
    pub(in crate::session) fn mirror(
        self,
        encoding: Encoding,
        transform: Transform,
        image: Option<([u32; 2], &[u8])>,
    ) -> io::Result<()> {
        let black = match encoding {
            Encoding::Sdr => [0, 0, 0, 0xff],
            Encoding::Pq => [0, 0, 0, 0xc0],
        };
        let width = self.size.w as usize;
        let Some((size, bytes)) = image else {
            for row in self.bytes.chunks_exact_mut(self.stride) {
                row.as_chunks_mut::<4>().0[..width].fill(black);
            }
            return Ok(());
        };
        let [sw, sh] = size.map(u64::from);
        let (pixels, tail) = bytes.as_chunks::<4>();
        if sw == 0 || sh == 0 || !tail.is_empty() || pixels.len() as u64 != sw * sh {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid packed mirror image",
            ));
        }

        let upright = transform.transform_size(self.size);
        let (dw, dh) = (upright.w as u64, upright.h as u64);
        let (from, to) = if sw * dh >= sh * dw {
            (sw, dw)
        } else {
            (sh, dh)
        };
        // Keep the same rational scale on both axes. In units of 1/(2*from)
        // target pixels the inset and pixel centers are exact, even for odd
        // bars. Twice an i32 mode extent times a u32 source extent fits u64.
        let axis = |src: u64, dst: u64, step: usize, reverse: bool| {
            let inset = dst * from - src * to;
            let inside = inset..inset + 2 * src * to;
            move |i: usize| {
                let p = if reverse {
                    dst - 1 - i as u64
                } else {
                    i as u64
                };
                let center = (2 * p + 1) * from;
                inside
                    .contains(&center)
                    .then(|| ((center - inset) / (2 * to)) as usize * step)
            }
        };
        let x = |reverse| axis(sw, dw, 1, reverse);
        let y = |reverse| axis(sh, dh, sw as usize, reverse);
        let (column, row) = match transform {
            Transform::Normal => (x(false), y(false)),
            Transform::_90 => (y(false), x(true)),
            Transform::_180 => (x(true), y(true)),
            Transform::_270 => (y(true), x(false)),
            _ => return Err(io::ErrorKind::InvalidInput.into()),
        };
        if (sw, sh) == (dw, dh) {
            if transform == Transform::Normal {
                self.copy_area(bytes, [0, 0, upright.w, upright.h]);
            } else {
                self.rotate(transform, pixels);
            }
            return Ok(());
        }

        // Reuse the column samples over the entire strip. Only the row
        // offset changes, even when columns step down the source image.
        let mut offsets = [None; STRIP];
        for left in (0..width).step_by(STRIP) {
            let right = width.min(left + STRIP);
            let columns = &mut offsets[..right - left];
            for (offset, i) in columns.iter_mut().zip(left..right) {
                *offset = column(i);
            }
            for (i, line) in self.bytes.chunks_exact_mut(self.stride).enumerate() {
                let out = &mut line.as_chunks_mut::<4>().0[left..right];
                let Some(base) = row(i) else {
                    out.fill(black);
                    continue;
                };
                for (dst, &offset) in out.iter_mut().zip(columns.iter()) {
                    *dst = offset.map_or(black, |n| pixels[base + n]);
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[repr(align(4))]
    struct Pixels<const N: usize>([u8; N]);

    #[test]
    fn downsample_at_pixel_centers_then_rotate_the_letterboxed_picture() {
        let source: [[u8; 4]; 15] = std::array::from_fn(|i| [i as u8 + 1, 23, 42, 0xff]);
        for (transform, width, expected) in [
            (
                Transform::Normal,
                3,
                [0, 0, 0, 1, 3, 5, 11, 13, 15, 0, 0, 0],
            ),
            (Transform::_90, 4, [0, 5, 15, 0, 0, 3, 13, 0, 0, 1, 11, 0]),
            (Transform::_180, 3, [0, 0, 0, 15, 13, 11, 5, 3, 1, 0, 0, 0]),
            (Transform::_270, 4, [0, 11, 1, 0, 0, 13, 3, 0, 0, 15, 5, 0]),
        ] {
            let mut data = Pixels([0x55; 48]);
            Slot::new(&mut data.0, width, 12 / width, width as usize * 4)
                .unwrap()
                .mirror(
                    Encoding::Sdr,
                    transform,
                    Some(([5, 3], source.as_flattened())),
                )
                .unwrap();
            let picture = expected.map(|n: usize| {
                if n == 0 {
                    [0, 0, 0, 0xff]
                } else {
                    source[n - 1]
                }
            });
            assert_eq!(&data.0[..], picture.as_flattened(), "{transform:?}");
        }
    }

    #[test]
    fn pq_upscale_straddles_a_strip_and_preserves_padding_beyond_the_bars() {
        let source: [[u8; 4]; 6] = std::array::from_fn(|i| [0x56, 0x34, 0x12, 0xc1 + i as u8]);
        let mut data = Pixels([0x55; 66 * 5 * 4]);
        Slot::new(&mut data.0, 65, 5, 66 * 4)
            .unwrap()
            .mirror(
                Encoding::Pq,
                Transform::Normal,
                Some(([2, 3], source.as_flattened())),
            )
            .unwrap();
        for (row, start) in data
            .0
            .as_chunks::<4>()
            .0
            .as_chunks::<66>()
            .0
            .iter()
            .zip([0, 0, 2, 4, 4])
        {
            let mut expected = [[0, 0, 0, 0xc0]; 66];
            expected[31] = source[start];
            expected[32..34].fill(source[start + 1]);
            expected[65] = [0x55; 4];
            assert_eq!(*row, expected);
        }
    }

    #[test]
    fn withdrawing_a_full_size_mirror_clears_only_visible_pixels() {
        for (encoding, high) in [(Encoding::Sdr, 0xff), (Encoding::Pq, 0xc0)] {
            let mut data = Pixels([0x55; 24]);
            let source = [
                [1, 2, 3, high],
                [4, 5, 6, high],
                [7, 8, 9, high],
                [10, 11, 12, high],
            ];
            Slot::new(&mut data.0, 2, 2, 12)
                .unwrap()
                .mirror(
                    encoding,
                    Transform::Normal,
                    Some(([2, 2], source.as_flattened())),
                )
                .unwrap();
            for (row, input) in data
                .0
                .as_chunks::<12>()
                .0
                .iter()
                .zip(source.as_chunks::<2>().0)
            {
                assert_eq!(&row[..8], input.as_flattened());
                assert_eq!(&row[8..], &[0x55; 4]);
            }
            Slot::new(&mut data.0, 2, 2, 12)
                .unwrap()
                .mirror(encoding, Transform::_90, None)
                .unwrap();
            for row in data.0.as_chunks::<12>().0 {
                assert_eq!(*row, [0, 0, 0, high, 0, 0, 0, high, 0x55, 0x55, 0x55, 0x55]);
            }
        }
    }

    #[test]
    fn malformed_images_leave_the_entire_slot_untouched() {
        for (size, len) in [
            ([0, 1], 0),
            ([1, 0], 0),
            ([u32::MAX, u32::MAX], 4),
            ([2, 2], 12),
            ([2, 2], 17),
            ([2, 2], 20),
        ] {
            let mut data = Pixels([0x55; 24]);
            let error = Slot::new(&mut data.0, 2, 2, 12)
                .unwrap()
                .mirror(Encoding::Sdr, Transform::_90, Some((size, &[0; 20][..len])))
                .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert_eq!(data.0, [0x55; 24]);
        }
    }
}
