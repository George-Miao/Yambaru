//! The only destination is a Smithay-managed pool. Its base and length may
//! change between requesting and publishing a frame; never retain either.

use smithay::wayland::shm::{BufferData, with_buffer_contents_mut};
use wayland_server::Resource;
use wayland_server::protocol::wl_buffer::WlBuffer;
use wayland_server::protocol::wl_shm;
use yambaru_render::{Format, Layout};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Size(pub(super) [u32; 2]);

impl Size {
    // Bound each full redraw or revoke to 64 MiB of visible pixels.
    pub(super) fn new(width: i32, height: i32) -> Option<Self> {
        if !(1..=8192).contains(&width) || !(1..=8192).contains(&height) || width * height > 1 << 24
        {
            return None;
        }
        Some(Self([width as u32, height as u32]))
    }

    pub(super) fn layout(self, data: BufferData, len: usize) -> Option<Layout> {
        if data.format != wl_shm::Format::Xrgb8888
            || [data.width, data.height] != self.0.map(|n| n as i32)
            || data.offset % 4 != 0
            || data.stride % 4 != 0
        {
            return None;
        }
        let layout = Layout {
            size: self.0,
            format: Format::Xrgb8888,
            offset: data.offset.try_into().ok()?,
            stride: data.stride.try_into().ok()?,
        };
        layout.validate(len as u64).ok()?;
        Some(layout)
    }

    pub(super) fn accepts(self, buffer: &WlBuffer) -> bool {
        buffer.is_alive()
            && with_buffer_contents_mut(buffer, |_, len, data| self.layout(data, len).is_some())
                .unwrap_or(false)
    }

    // None is a revoke. Clear pixels only, never padding or other buffers in
    // the same pool. No borrowed slice may alias client-writable memory.
    pub(super) fn write(self, buffer: &WlBuffer, pixels: Option<&[u8]>) -> bool {
        let [width, height] = self.0.map(|n| n as usize);
        let row = width * 4;
        if pixels.is_some_and(|bytes| bytes.len() != row * height) {
            return false;
        }
        with_buffer_contents_mut(buffer, |base, len, data| {
            let Some(layout) = self.layout(data, len) else {
                return false;
            };
            for y in 0..height {
                let offset = layout.offset as usize + y * layout.stride as usize;
                // SAFETY: Layout::validate bounds every full row in this
                // guarded mapping. The source is a separate, tightly packed
                // compositor image of the exact validated extent. Neither
                // operation forms a reference to SHM or uses its address
                // outside the callback.
                unsafe {
                    let dst = base.add(offset);
                    if let Some(bytes) = pixels {
                        dst.copy_from_nonoverlapping(bytes.as_ptr().add(y * row), row);
                    } else {
                        for x in 0..width {
                            dst.cast::<u32>().add(x).write_unaligned(0xff00_0000);
                        }
                    }
                }
            }
            true
        })
        .unwrap_or(false)
    }
}
