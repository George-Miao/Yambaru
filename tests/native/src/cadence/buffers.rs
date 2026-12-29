use std::fs::File;
use std::io::{self, Write};
use std::mem::MaybeUninit;
use std::ops::Range;
use std::os::fd::AsFd;
use std::time::Instant;

use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::QueueHandle;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_shm::{Format, WlShm};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_buffer_params_v1 as params;
use wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_dmabuf_v1::ZwpLinuxDmabufV1;

use super::gbm::{RenderNode, XRGB8888};
use super::wire::State;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Frame {
    Base,
    Small,
    Full,
}

pub(super) struct Buffers {
    frames: [WlBuffer; 3],
    pattern: Pattern,
    current: Option<Frame>,
}

pub(super) struct Pattern {
    width: i32,
    height: i32,
    stride: i32,
    size: i32,
    cell: [i32; 4],
}

impl Pattern {
    pub fn new(width: i32, height: i32) -> io::Result<Self> {
        let invalid = || io::Error::other("invalid cadence buffer size");
        let (w, h) = (16, 32);
        if width <= w || height <= h {
            return Err(invalid());
        }
        let stride = width.checked_mul(4).ok_or_else(invalid)?;
        let size = stride.checked_mul(height).ok_or_else(invalid)?;
        if size > i32::MAX / 3 {
            return Err(invalid());
        }
        Ok(Self {
            width,
            height,
            stride,
            size,
            cell: [(width - w) / 2, (height - h) / 2, w, h],
        })
    }

    // Alternate two dark row patterns, or change just one cell. Only write
    // visible pixels, regardless of the pitch returned by the allocator.
    fn paint(&self, frame: Frame, line: i32, mut fill: impl FnMut(Range<usize>, u8)) {
        let [x, y, w, h] = self.cell;
        let bright = (line / h % 2 == 0) ^ (frame == Frame::Full);
        fill(0..self.stride as usize, if bright { 0x26 } else { 0x20 });
        if frame == Frame::Small && (y..y + h).contains(&line) {
            fill((x * 4) as usize..((x + w) * 4) as usize, 0x70);
        }
    }

    pub fn shm(self, shm: &WlShm, qh: &QueueHandle<State>) -> io::Result<Buffers> {
        let total = self.size * 3;
        let mut file = File::from(memfd_create("cadence", MemfdFlags::CLOEXEC)?);
        file.set_len(total as u64)?;
        let mut row = vec![0; self.stride as usize];
        let frames = [Frame::Base, Frame::Small, Frame::Full];
        for frame in frames {
            for line in 0..self.height {
                self.paint(frame, line, |range, value| row[range].fill(value));
                file.write_all(&row)?;
            }
        }
        let pool = shm.create_pool(file.as_fd(), total, qh, ());
        let frames = frames.map(|frame| {
            pool.create_buffer(
                self.size * frame as i32,
                self.width,
                self.height,
                self.stride,
                Format::Xrgb8888,
                qh,
                frame,
            )
        });
        pool.destroy();
        Ok(self.buffers(frames))
    }

    pub fn dmabuf(
        self,
        dma: &ZwpLinuxDmabufV1,
        qh: &QueueHandle<State>,
        node: RenderNode<'_>,
        deadline: Instant,
    ) -> io::Result<Buffers> {
        let device = node.open()?;
        let allocate = |frame| -> io::Result<_> {
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let plane = device.allocate(self.width as u32, self.height as u32, |line, row| {
                self.paint(frame, line as i32, |range, value| {
                    row[range].fill(MaybeUninit::new(value));
                });
            })?;
            Ok((frame, plane))
        };
        let planes = [
            allocate(Frame::Base)?,
            allocate(Frame::Small)?,
            allocate(Frame::Full)?,
        ];
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let frames = planes.map(|(frame, plane)| {
            let params = dma.create_params(qh, ());
            params.add(plane.fd.as_fd(), 0, plane.offset, plane.stride, 0, 0);
            let buffer = params.create_immed(
                self.width,
                self.height,
                XRGB8888,
                params::Flags::empty(),
                qh,
                frame,
            );
            params.destroy();
            buffer
        });
        Ok(self.buffers(frames))
    }

    fn buffers(self, frames: [WlBuffer; 3]) -> Buffers {
        Buffers {
            frames,
            pattern: self,
            current: None,
        }
    }
}

impl Buffers {
    pub fn attach(&mut self, surface: &WlSurface, frame: Frame) {
        surface.attach(Some(&self.frames[frame as usize]), 0, 0);
        let [x, y, w, h] = match (self.current.replace(frame), frame) {
            (Some(Frame::Base), Frame::Small) | (Some(Frame::Small), Frame::Base) => {
                self.pattern.cell
            }
            _ => [0, 0, self.pattern.width, self.pattern.height],
        };
        surface.damage_buffer(x, y, w, h);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn odd_width_changes_only_visible_pixels_inside_the_damage() {
        let pattern = Pattern::new(19, 35).unwrap();
        for y in 0..35 {
            let [base, small, full] = [Frame::Base, Frame::Small, Frame::Full].map(|frame| {
                let mut row = [0xff; 80];
                pattern.paint(frame, y, |range, value| row[range].fill(value));
                assert_eq!(&row[76..], &[0xff; 4]);
                row
            });
            for x in 0..76 {
                let cell = (4..68).contains(&x) && (1..33).contains(&y);
                assert_eq!(small[x] != base[x], cell);
                assert_ne!(full[x], base[x]);
            }
        }
    }
}
