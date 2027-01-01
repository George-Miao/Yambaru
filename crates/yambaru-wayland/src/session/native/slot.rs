//! The workspace scene stays upright, including private overlays. Rotate only
//! the last copy into the KMS slot. Never rotate shared or captured pixels.

use std::{io, slice};

use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::output::Output;
use smithay::reexports::pixman::{FormatCode, Image};
use smithay::utils::{Physical, Size, Transform};
use yambaru_kms::Encoding;
use yambaru_render::Frame;

use super::State;

mod mirror;

const STRIP: usize = 32;

// The next KMS back buffer is the previous front, not the latest one.
// Repair what it missed as well as the compositor's new repaint. The first
// two writes of each uninterrupted pair must initialize both buffers.
#[derive(Clone, Copy)]
pub(in crate::session) struct Damage {
    encoding: Encoding,
    repaint: [i32; 4],
}

impl Damage {
    fn advance(
        previous: Option<Self>,
        encoding: Encoding,
        repaint: [i32; 4],
        full: [i32; 4],
    ) -> (Self, [i32; 4]) {
        let Some(old) = previous.filter(|old| old.encoding == encoding) else {
            return (
                Self {
                    encoding,
                    repaint: full,
                },
                full,
            );
        };
        let [l, t, r, b] = repaint;
        let [x, y, right, bottom] = old.repaint;
        let area = if l == r || t == b {
            old.repaint
        } else if x == right || y == bottom {
            repaint
        } else {
            [l.min(x), t.min(y), r.max(right), b.max(bottom)]
        };
        (Self { encoding, repaint }, area)
    }
}

pub(in crate::session) struct Slot<'a> {
    bytes: &'a mut [u8],
    size: Size<i32, Physical>,
    stride: usize,
}

impl<'a> Slot<'a> {
    pub(in crate::session) fn new(
        bytes: &'a mut [u8],
        width: i32,
        height: i32,
        stride: usize,
    ) -> io::Result<Self> {
        if width <= 0
            || height <= 0
            || !bytes.as_ptr().cast::<u32>().is_aligned()
            || !stride.is_multiple_of(4)
            || stride > i32::MAX as usize
            || stride / 4 < width as usize
            || bytes.len() / stride < height as usize
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid 32-bit scanout layout",
            ));
        }
        Ok(Self {
            bytes: &mut bytes[..stride * height as usize],
            size: (width, height).into(),
            stride,
        })
    }

    pub(super) fn draw(
        self,
        state: &mut State,
        renderer: &mut PixmanRenderer,
        id: usize,
        output: &Output,
        canvas: &mut Option<Image<'static, 'static>>,
    ) -> io::Result<()> {
        let transform = output.current_transform();
        if transform == Transform::Normal {
            // SAFETY: KMS lends the complete writable slot exclusively through
            // this call. The checked layout fits Pixman's signed dimensions and
            // byte stride. The synchronous target and image both drop before
            // KMS can submit the slot.
            let mut image = unsafe {
                Image::from_raw_mut(
                    FormatCode::X8R8G8B8,
                    self.size.w as usize,
                    self.size.h as usize,
                    self.bytes.as_mut_ptr().cast(),
                    self.stride,
                    false,
                )
            }
            .map_err(io::Error::other)?;
            return state.draw_head(id, renderer, output, &mut image);
        }

        // Only a rotated Pixman output needs scratch storage. The physical
        // mode and transform cannot change within this connector generation.
        let size = transform.transform_size(self.size);
        let image = match canvas {
            Some(image) => image,
            None => canvas.insert(
                Image::new(FormatCode::X8R8G8B8, size.w as usize, size.h as usize, true)
                    .map_err(io::Error::other)?,
            ),
        };
        state.draw_head(id, renderer, output, image)?;
        assert_eq!(image.stride(), image.width() * 4);
        // SAFETY: The owned, initialized XR24 canvas is tightly packed, and
        // all synchronous Pixman writes finished before this read.
        let pixels = unsafe {
            slice::from_raw_parts(
                image.data().cast::<[u8; 4]>(),
                image.width() * image.height(),
            )
        };
        self.rotate(transform, pixels);
        Ok(())
    }

    pub(in crate::session) fn resolve(
        self,
        frame: &Frame,
        encoding: Encoding,
        transform: Transform,
        previous: Option<Damage>,
    ) -> io::Result<Option<Damage>> {
        let size = transform.transform_size(self.size);
        if frame.size() != [size.w as u32, size.h as u32] {
            return Err(io::Error::other("frame and scanout have different sizes"));
        }
        let bytes = match encoding {
            Encoding::Sdr => frame.xrgb8888(),
            Encoding::Pq => frame.xrgb2101010(),
        }
        .map_err(io::Error::other)?
        .ok_or_else(|| io::Error::other("incomplete frame at scanout"))?;
        if transform != Transform::Normal {
            self.rotate(transform, bytes.as_chunks::<4>().0);
            return Ok(None);
        }
        // Display resolves use a fixed dither seed. A retained pixel outside
        // Frame::repaint is therefore identical after packing, including PQ.
        let (damage, area) =
            Damage::advance(previous, encoding, frame.repaint(), [0, 0, size.w, size.h]);
        self.copy_area(bytes, area);
        Ok(Some(damage))
    }

    fn copy_area(self, src: &[u8], [left, top, right, bottom]: [i32; 4]) {
        if left >= right || top >= bottom {
            return;
        }
        let row = self.size.w as usize * 4;
        let start = left as usize * 4;
        let end = right as usize * 4;
        let rows = top as usize..bottom as usize;
        if start == 0 && end == row && row == self.stride {
            let range = rows.start * row..rows.end * row;
            self.bytes[range.clone()].copy_from_slice(&src[range]);
            return;
        }
        for y in rows {
            let out = y * self.stride;
            let input = y * row;
            self.bytes[out + start..out + end].copy_from_slice(&src[input + start..input + end]);
        }
    }

    // Invert the surface transform to map scene pixels to the panel. Work
    // in strips for quarter turns: reuse source cache lines while keeping
    // writes contiguous, including the last partial strip on padded modes.
    fn rotate(self, transform: Transform, src: &[[u8; 4]]) {
        let (width, height) = (self.size.w as usize, self.size.h as usize);
        assert_eq!(src.len(), width * height);
        if transform == Transform::_180 {
            let rows = self.bytes.chunks_exact_mut(self.stride);
            for (row, input) in rows.zip(src.rchunks_exact(width)) {
                for (dst, pixel) in row
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(input.iter().rev())
                {
                    *dst = *pixel;
                }
            }
            return;
        }
        for start in (0..width).step_by(STRIP) {
            let end = width.min(start + STRIP);
            for (y, row) in self.bytes.chunks_exact_mut(self.stride).enumerate() {
                let out = row[start * 4..end * 4].as_chunks_mut::<4>().0;
                match transform {
                    Transform::_90 => {
                        let strip = &src[start * height..end * height];
                        for (dst, input) in out.iter_mut().zip(strip.chunks_exact(height)) {
                            *dst = input[height - 1 - y];
                        }
                    }
                    Transform::_270 => {
                        let strip = &src[(width - end) * height..(width - start) * height];
                        for (dst, input) in out.iter_mut().zip(strip.rchunks_exact(height)) {
                            *dst = input[y];
                        }
                    }
                    _ => unreachable!("non-mirrored quarter turn"),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alternating_padded_buffers_restore_disappearing_pixels_and_survive_signal_changes() {
        #[repr(align(4))]
        struct Pixels([u8; 40 * 7]);
        let mut buffers = [const { Pixels([0x55; 40 * 7]) }; 2];
        let mut source = [[0; 4]; 8 * 7];
        let mut history = None;
        let full = [0, 0, 8, 7];
        let mut frame = 0;
        for encoding in [Encoding::Sdr, Encoding::Pq, Encoding::Sdr] {
            let base = if encoding == Encoding::Sdr {
                [0x22, 0x11, 0, 0xff]
            } else {
                [0x56, 0x34, 0x12, 0xc5]
            };
            source.fill(base);
            // Exercise even an initial partial receipt, then cursor motion,
            // a disappearing cursor and two control-only receipts.
            for (i, change) in [
                [1, 2, 2, 3],
                [1, 2, 4, 3],
                [3, 2, 5, 3],
                [4, 2, 5, 3],
                [0; 4],
                [0; 4],
            ]
            .into_iter()
            .enumerate()
            {
                source[16..24].fill(base);
                if i < 3 {
                    source[16 + [1, 3, 4][i]] = [0xff; 4];
                }
                let (next, area) = Damage::advance(history, encoding, change, full);
                if i == 2 {
                    assert_eq!(area, [1, 2, 5, 3]);
                }
                let out = &mut buffers[frame % 2].0;
                Slot::new(out, 8, 7, 40)
                    .unwrap()
                    .copy_area(source.as_flattened(), area);
                for (actual, expected) in out
                    .as_chunks::<40>()
                    .0
                    .iter()
                    .zip(source.as_chunks::<8>().0)
                {
                    assert_eq!(&actual[..32], expected.as_flattened());
                    assert_eq!(&actual[32..], &[0x55; 8]);
                }
                frame += 1;
                history = Some(next);
            }
        }
    }

    #[test]
    fn every_packed_channel_survives_odd_extents_and_the_last_strip() {
        const WIDTH: usize = 67;
        const HEIGHT: usize = 39;
        const PITCH: usize = WIDTH + 3;
        let mut data = vec![0xabu8; PITCH * HEIGHT * 4];
        let source = (0..(WIDTH * HEIGHT) as u32)
            .map(|n| (n.wrapping_mul(0x46bd63d7) | 0xc0000000).to_le_bytes())
            .collect::<Vec<_>>();
        for rotation in [Transform::_90, Transform::_180, Transform::_270] {
            let slot = Slot::new(&mut data, WIDTH as i32, HEIGHT as i32, PITCH * 4).unwrap();
            slot.rotate(rotation, &source);
            let actual = data.as_chunks::<4>().0;
            let span = if rotation == Transform::_180 {
                WIDTH
            } else {
                HEIGHT
            };
            for (i, pixel) in source.iter().enumerate() {
                let (x, y) = (i % span, i / span);
                let (u, v) = match rotation {
                    Transform::_90 => (y, HEIGHT - 1 - x),
                    Transform::_180 => (WIDTH - 1 - x, HEIGHT - 1 - y),
                    Transform::_270 => (WIDTH - 1 - y, x),
                    _ => unreachable!(),
                };
                assert_eq!(&actual[v * PITCH + u], pixel, "{rotation:?}: {x},{y}");
            }
            assert!(
                actual
                    .as_chunks::<PITCH>()
                    .0
                    .iter()
                    .all(|row| row[WIDTH..] == [[0xab; 4]; 3])
            );
        }
    }
}
