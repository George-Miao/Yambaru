use std::io;
use std::os::fd::AsFd;

use memmap2::MmapMut;
use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, ftruncate, memfd_create};
use wayland_client::protocol::{wl_buffer, wl_shm, wl_shm_pool};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};

use super::State;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Size {
    pub width: i32,
    pub height: i32,
    len: i32,
}

impl Size {
    pub fn new(width: i32, height: i32) -> io::Result<Self> {
        let len = width
            .checked_mul(4)
            .and_then(|stride| stride.checked_mul(height));
        if let Some(len) = len
            && width > 0
            && height > 0
        {
            return Ok(Self { width, height, len });
        }
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid nested SHM extent",
        ))
    }

    // A zero component leaves that dimension to us. Decline suggestions
    // which cannot be represented by a Wayland SHM pool.
    pub fn configured(self, (width, height): (i32, i32)) -> Self {
        let width = if width == 0 { self.width } else { width };
        let height = if height == 0 { self.height } else { height };
        Self::new(width, height).unwrap_or(self)
    }
}

struct Buffer {
    proxy: wl_buffer::WlBuffer,
    pixels: MmapMut,
    size: Size,
}

impl Buffer {
    fn new(
        shm: &wl_shm::WlShm,
        qh: &QueueHandle<State>,
        size: Size,
        index: usize,
    ) -> io::Result<Self> {
        let fd = memfd_create(
            "yambaru-frame",
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
        )?;
        ftruncate(&fd, size.len as u64)?;
        fcntl_add_seals(&fd, SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL)?;
        // SAFETY: This fresh, size-sealed memfd has no other local mapping.
        // The parent only reads committed pixels, and we never expose a
        // mutable slice again until the corresponding wl_buffer.release.
        let pixels = unsafe { MmapMut::map_mut(&fd)? };
        let pool = shm.create_pool(fd.as_fd(), size.len, qh, ());
        let proxy = pool.create_buffer(
            0,
            size.width,
            size.height,
            size.width * 4,
            wl_shm::Format::Xrgb8888,
            qh,
            index,
        );
        pool.destroy();
        Ok(Self {
            proxy,
            pixels,
            size,
        })
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        self.proxy.destroy();
    }
}

#[derive(Default, PartialEq)]
enum Phase {
    #[default]
    Unconfigured,
    Ready,
    AwaitFrame,
}

#[derive(Default)]
pub(super) struct Buffers {
    phase: Phase,
    busy: [bool; 2],
    slots: [Option<Buffer>; 2],
}

impl Buffers {
    pub fn configure(&mut self) -> bool {
        if self.phase == Phase::Unconfigured {
            self.phase = Phase::Ready;
            return true;
        }
        false
    }

    pub fn frame_done(&mut self) {
        self.phase = Phase::Ready;
    }

    fn try_reserve<'a, T>(
        &'a mut self,
        prepare: impl FnOnce(usize, &'a mut Option<Buffer>) -> io::Result<T>,
    ) -> io::Result<Option<T>> {
        if self.phase != Phase::Ready {
            return Ok(None);
        }
        let Some(index) = self.busy.iter().position(|busy| !busy) else {
            return Ok(None);
        };
        // Failed allocation or rendering cannot generate a release or frame
        // callback.
        let frame = prepare(index, &mut self.slots[index])?;
        self.phase = Phase::AwaitFrame;
        self.busy[index] = true;
        Ok(Some(frame))
    }

    pub fn draw(
        &mut self,
        shm: &wl_shm::WlShm,
        qh: &QueueHandle<State>,
        size: Size,
        draw: impl FnOnce(&mut [u8], i32, i32) -> io::Result<()>,
    ) -> io::Result<Option<&wl_buffer::WlBuffer>> {
        self.try_reserve(|index, slot| {
            let buffer = if slot.as_ref().is_none_or(|buffer| buffer.size != size) {
                slot.insert(Buffer::new(shm, qh, size, index)?)
            } else {
                slot.as_mut().expect("matching buffer")
            };
            draw(&mut buffer.pixels, size.width, size.height)?;
            Ok(&buffer.proxy)
        })
    }
}

impl Dispatch<wl_buffer::WlBuffer, usize> for State {
    fn event(
        state: &mut Self,
        _: &wl_buffer::WlBuffer,
        _: wl_buffer::Event,
        &index: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // Index alone identifies the lease: a slot cannot be replaced on
        // resize until this event has been dispatched for its old buffer.
        state.buffers.busy[index] = false;
    }
}

delegate_noop!(State: ignore wl_shm_pool::WlShmPool);

#[cfg(test)]
mod tests {
    use super::*;

    fn reserve(buffers: &mut Buffers) -> Option<usize> {
        buffers.try_reserve(|index, _| Ok(index)).unwrap()
    }

    #[test]
    fn resizing_cannot_unpace_or_reclaim_an_unreleased_slot() {
        let mut buffers = Buffers::default();
        assert_eq!(reserve(&mut buffers), None);
        buffers.configure();
        let first = reserve(&mut buffers).unwrap();
        buffers.configure();
        assert_eq!(reserve(&mut buffers), None);
        buffers.frame_done();
        let second = reserve(&mut buffers).unwrap();
        assert_ne!(first, second);
        buffers.frame_done();
        assert_eq!(reserve(&mut buffers), None);
        buffers.busy[second] = false;
        assert_eq!(reserve(&mut buffers), Some(second));
        buffers.busy[first] = false;
        assert_eq!(reserve(&mut buffers), None);
        buffers.frame_done();
        assert_eq!(reserve(&mut buffers), Some(first));
    }

    #[test]
    fn failed_frame_keeps_the_last_free_slot_ready_without_a_callback() {
        let mut buffers = Buffers::default();
        buffers.configure();
        let held = reserve(&mut buffers).unwrap();
        buffers.frame_done();
        let err = buffers
            .try_reserve(|_, _| Size::new(i32::MAX, 480))
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        let free = reserve(&mut buffers).unwrap();
        assert_ne!(held, free);
    }

    #[test]
    fn only_representable_resize_suggestions_change_the_extent() {
        let size = Size::new(640, 480).unwrap();
        let wider = size.configured((800, 0));
        assert_eq!(wider.len, 800 * 480 * 4);
        assert_eq!(wider.configured((0, 960)).width, 800);
        assert_eq!(size.configured((65536, 65536)), size);
        assert_eq!(size.configured((i32::MAX, 1)), size);
    }
}
