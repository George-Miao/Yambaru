use std::fs::File;
use std::io::{self, Write};
use std::os::fd::AsFd;

use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::QueueHandle;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_shm::{Format, WlShm};
use wayland_client::protocol::wl_surface::WlSurface;

use super::wire::State;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Frame {
    Base,
    Small,
    Full,
}

pub(super) struct Buffers {
    frames: [WlBuffer; 3],
    width: i32,
    height: i32,
    cell: [i32; 4],
    current: Option<Frame>,
}

impl Buffers {
    pub fn new(shm: &WlShm, qh: &QueueHandle<State>, width: i32, height: i32) -> io::Result<Self> {
        let invalid = || io::Error::other("invalid cadence buffer size");
        let stride = width.checked_mul(4).ok_or_else(invalid)?;
        let size = stride.checked_mul(height).ok_or_else(invalid)?;
        let total = size.checked_mul(3).ok_or_else(invalid)?;
        let (w, h) = (16, 32);
        if width <= w || height <= h {
            return Err(invalid());
        }
        let (x, y) = ((width - w) / 2, (height - h) / 2);
        let mut file = File::from(memfd_create("cadence", MemfdFlags::CLOEXEC)?);
        file.set_len(total as u64)?;
        let mut row = vec![0; stride as usize];
        let frames = [Frame::Base, Frame::Small, Frame::Full];
        // Alternate two dark row patterns, or change just one cell. All three
        // images stay immutable, including while the compositor holds a lease.
        for frame in frames {
            for line in 0..height {
                let bright = (line / h % 2 == 0) ^ (frame == Frame::Full);
                row.fill(if bright { 0x26 } else { 0x20 });
                if frame == Frame::Small && (y..y + h).contains(&line) {
                    row[(x * 4) as usize..((x + w) * 4) as usize].fill(0x70);
                }
                file.write_all(&row)?;
            }
        }
        let pool = shm.create_pool(file.as_fd(), total, qh, ());
        let frames = frames.map(|frame| {
            pool.create_buffer(
                size * frame as i32,
                width,
                height,
                stride,
                Format::Xrgb8888,
                qh,
                frame,
            )
        });
        pool.destroy();
        Ok(Self {
            frames,
            width,
            height,
            cell: [x, y, w, h],
            current: None,
        })
    }

    pub fn attach(&mut self, surface: &WlSurface, frame: Frame) {
        surface.attach(Some(&self.frames[frame as usize]), 0, 0);
        let [x, y, w, h] = match (self.current.replace(frame), frame) {
            (Some(Frame::Base), Frame::Small) | (Some(Frame::Small), Frame::Base) => self.cell,
            _ => [0, 0, self.width, self.height],
        };
        surface.damage_buffer(x, y, w, h);
    }
}
