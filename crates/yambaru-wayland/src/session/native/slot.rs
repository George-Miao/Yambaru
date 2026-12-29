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
    ) -> io::Result<()> {
        let size = transform.transform_size(self.size);
        if frame.size() != [size.w as u32, size.h as u32] {
            return Err(io::Error::other("frame and scanout have different sizes"));
        }
        if transform == Transform::Normal {
            let copied = match encoding {
                Encoding::Sdr => frame.copy_xrgb8888(self.bytes, self.stride as u32),
                Encoding::Pq => frame.copy_xrgb2101010(self.bytes, self.stride as u32),
            };
            if !copied.map_err(io::Error::other)? {
                return Err(io::Error::other("incomplete frame at scanout"));
            }
        } else {
            let bytes = match encoding {
                Encoding::Sdr => frame.xrgb8888(),
                Encoding::Pq => frame.xrgb2101010(),
            }
            .map_err(io::Error::other)?
            .ok_or_else(|| io::Error::other("incomplete frame at scanout"))?;
            self.rotate(transform, bytes.as_chunks::<4>().0);
        }
        Ok(())
    }

    // Invert the surface transform to map scene pixels to the panel. Work
    // in strips for quarter turns: reuse source cache lines while keeping
    // writes contiguous, including the last partial strip on padded modes.
    fn rotate(self, transform: Transform, src: &[[u8; 4]]) {
        const STRIP: usize = 32;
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
