use std::cell::Cell;

use ash::vk;
use yambaru_color::Calibration;

use super::{Backing, DisplayCalibration, Image, Memory, Texture, image_info};
use crate::{Error, Format, Layout, Renderer};

/// A single write to a private linear image. Only the copy runs inside the
/// caller's SHM fault guard. Neither the mapping nor old pixels are exposed.
pub struct Upload<'a> {
    layout: Layout,
    dst: *mut u8,
    pitch: usize,
    copied: &'a mut bool,
}

impl Upload<'_> {
    // SAFETY: The caller supplies a private, writable destination covering
    // every visible row at the given pitch for the duration of `read`.
    unsafe fn guarded(
        layout: Layout,
        dst: *mut u8,
        pitch: usize,
        read: impl FnOnce(Upload<'_>) -> bool,
    ) -> bool {
        let mut copied = false;
        let upload = Upload {
            layout,
            dst,
            pitch,
            copied: &mut copied,
        };
        read(upload) && copied
    }

    /// Copy all visible rows, rejecting a short pool before touching it.
    /// A rejected copy makes [`Renderer::upload_with`] return `Ok(None)`.
    ///
    /// # Safety
    /// `pool` must be the base of a separate mapping readable for `len` bytes
    /// during this call. Keep the producer's read lease and any required
    /// fault guard active. No reference to shared memory is formed.
    pub unsafe fn copy_from(self, pool: *const u8, len: usize) {
        if self.layout.validate(len as u64).is_ok() {
            // SAFETY: The supplied mapping covers every source row.
            unsafe { self.write(pool) };
        }
    }

    // The caller has validated the layout against this pool's current length.
    unsafe fn write(self, pool: *const u8) {
        let [width, height] = self.layout.size.map(|v| v as usize);
        let stride = self.layout.stride as usize;
        let row = width * 4;
        // SAFETY: The checked source and the freshly bound coherent image
        // are disjoint. Both pitches cover every visible row. Do not read
        // padding, even on the last row, or sample bytes from an old upload.
        unsafe {
            let src = pool.add(self.layout.offset as usize);
            if stride == row && self.pitch == row {
                src.copy_to_nonoverlapping(self.dst, row * height);
            } else {
                for y in 0..height {
                    src.add(y * stride)
                        .copy_to_nonoverlapping(self.dst.add(y * self.pitch), row);
                }
            }
        }
        *self.copied = true;
    }
}

impl Renderer {
    /// Linear sampled-image support, independent of DRM import and output.
    pub fn supports_shm(&self, format: Format) -> bool {
        self.gpu.upload.get(format).is_some()
    }

    /// Prepare the monitor's quantization thresholds. Each ARGB texel carries
    /// the four bytes of one f32. Preserve all four, including the alpha byte.
    pub fn prepare_calibration(&self, profile: &Calibration) -> Result<DisplayCalibration, Error> {
        let rows = profile.bayer_thresholds();
        let width = rows[0].len() as u32;
        let layout = Layout {
            size: [width, rows.len() as u32],
            format: Format::Argb8888,
            offset: 0,
            stride: width * 4,
        };
        let table = self.upload(layout, rows.as_flattened().as_flattened())?;
        Ok(DisplayCalibration {
            profile: profile.clone(),
            table,
        })
    }

    /// Copy visible SHM bytes while the producer's read lease is held. `bytes`
    /// starts at the pool base; no shared memory is referenced after this call.
    pub fn upload(&self, layout: Layout, bytes: &[u8]) -> Result<Texture, Error> {
        self.gpu.alive()?;
        layout.validate(bytes.len() as u64)?;
        self.gpu
            .track(self.upload_inner(layout, |upload| {
                // SAFETY: Validated above against this live, disjoint slice.
                unsafe { upload.write(bytes.as_ptr()) };
                true
            }))?
            .ok_or(Error::InvalidLayout)
    }

    /// Allocate and bind before entering a guarded SHM read. Return `true`
    /// from `read` only if the guard succeeded, including after the copy.
    /// A missing, invalid or faulted read returns `Ok(None)`, never a texture.
    pub fn upload_with(
        &self,
        layout: Layout,
        read: impl FnOnce(Upload<'_>) -> bool,
    ) -> Result<Option<Texture>, Error> {
        self.gpu.alive()?;
        // Even before entering the guarded pool, the shape must be valid
        // for image creation. The copy checks the real pool length.
        layout.validate(u64::MAX)?;
        self.gpu.track(self.upload_inner(layout, read))
    }

    fn upload_inner(
        &self,
        layout: Layout,
        read: impl FnOnce(Upload<'_>) -> bool,
    ) -> Result<Option<Texture>, Error> {
        let gpu = &self.gpu;
        gpu.upload.check(layout.format, layout.size)?;
        // Reuse memory, never a SHADER_READ_ONLY_OPTIMAL image. Each new
        // image gets its own layout query and first-submission host barrier.
        let info = image_info(layout.size, layout.format.vk())
            .tiling(vk::ImageTiling::LINEAR)
            .initial_layout(vk::ImageLayout::PREINITIALIZED);
        let image = Image::create(gpu, &info, layout.format.opaque(), |_, req| {
            gpu.map_upload(req).map(Memory::Upload)
        })?;
        let Some(Memory::Upload(map)) = &image.memory else {
            unreachable!("upload allocator returned unmapped memory")
        };
        let subresource = vk::ImageSubresource::default().aspect_mask(vk::ImageAspectFlags::COLOR);
        // SAFETY: This single-plane linear image is not visible to the queue.
        // Vulkan supplies its offset and pitch within the whole allocation.
        let plane = unsafe {
            gpu.raw
                .get_image_subresource_layout(image.handle, subresource)
        };
        // SAFETY: The private mapping covers the whole plane. No texture
        // can reference it before the guard and the copy both succeed.
        let copied = unsafe {
            let dst = map.base.add(plane.offset as usize);
            Upload::guarded(layout, dst, plane.row_pitch as usize, read)
        };
        if !copied {
            return Ok(None);
        }
        Texture::new(
            image,
            layout.format,
            Backing::Shm {
                uploaded: Cell::new(false),
            },
        )
        .map(Some)
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    use yambaru_color::Target as Output;
    use yambaru_color_tests::monitor;

    use super::*;
    use crate::{Draw, Frame, Plan, Target, WindowScene};

    const LAYOUT: Layout = Layout {
        size: [2, 2],
        format: Format::Argb8888,
        offset: 3,
        stride: 12,
    };

    #[test]
    fn failed_guard_or_incomplete_copy_never_publishes_old_pixels() {
        let mut dst = [0xff; 32];
        let src: [u8; 23] = std::array::from_fn(|i| i as u8);
        let mut read = |pool: Option<&[u8]>, success| {
            // SAFETY: Two rows of eight bytes fit at a pitch of 16. The
            // source, if supplied, is a separate live slice.
            unsafe {
                Upload::guarded(LAYOUT, dst.as_mut_ptr(), 16, |upload| {
                    if let Some(bytes) = pool {
                        upload.copy_from(bytes.as_ptr(), bytes.len());
                    }
                    success
                })
            }
        };
        assert!(!read(None, true));
        assert!(!read(Some(&src[..22]), true));
        // Smithay can report a fault even after the copy returned.
        assert!(!read(Some(&[0; 23]), false));
        assert!(read(Some(&src), true));
        assert_eq!(&dst[..8], &src[3..11]);
        assert_eq!(&dst[16..24], &src[15..23]);
        assert_eq!(&dst[8..16], &[0xff; 8]);
        assert_eq!(&dst[24..], &[0xff; 8]);
    }

    fn renderer() -> Renderer {
        let driver = std::env::var("VK_DRIVER_FILES").expect("pin the Lavapipe ICD");
        assert!(driver.contains("lvp_icd") && !driver.contains(':'));
        let renderer = Renderer::new(None).unwrap();
        assert!(renderer.device_name().contains("llvmpipe"));
        renderer
    }

    fn plan<'a>(draws: &'a [Draw<'a>]) -> Plan<'a> {
        Plan {
            target: Target {
                epoch: 1,
                output: 1,
                generation: 1,
                frame: 1,
                revision: 1,
            },
            size: LAYOUT.size,
            deadline: Instant::now(),
            draws,
            cursor: None,
            readback: true,
        }
    }

    fn submit(renderer: &mut Renderer, texture: &Texture) -> Frame {
        renderer
            .submit(plan(&[Draw::new(texture, [0; 2])]))
            .unwrap()
    }

    fn retire(renderer: &mut Renderer) {
        let timeout = Instant::now() + Duration::from_secs(3);
        while renderer.retire().unwrap() == 0 {
            assert!(Instant::now() < timeout, "GPU timeout");
            std::thread::yield_now();
        }
    }

    #[test]
    #[ignore = "requires isolated Lavapipe"]
    fn discarded_frame_pins_calibration_only_until_retirement() {
        let mut renderer = renderer();
        let profile = Calibration::from_icc(&monitor([1.; 3])).unwrap();
        let calibration = renderer.prepare_calibration(&profile).unwrap();
        let source = Rc::downgrade(&calibration.table.0);
        let frame = renderer
            .windows(
                plan(&[]),
                Output::SDR,
                0,
                WindowScene {
                    calibration: Some(&calibration),
                    ..Default::default()
                },
            )
            .unwrap();
        drop((frame, calibration));
        assert!(source.upgrade().is_some());
        retire(&mut renderer);
        assert!(source.upgrade().is_none());
    }

    fn allocation(texture: &Texture) -> vk::DeviceMemory {
        let Some(Memory::Upload(map)) = &texture.0.image().memory else {
            panic!("expected a mapped upload")
        };
        map.memory
    }

    #[test]
    #[ignore = "requires isolated Lavapipe"]
    fn only_retired_uploads_are_rebound_and_fully_rewritten() {
        let mut renderer = renderer();
        let empty = Layout {
            size: [0, 2],
            ..LAYOUT
        };
        assert!(matches!(
            renderer.upload_with(empty, |_| panic!("invalid SHM read")),
            Err(Error::InvalidLayout)
        ));
        let white = renderer.upload(LAYOUT, &[255; 23]).unwrap();
        let old = allocation(&white);
        let first = submit(&mut renderer, &white);
        drop(white);
        let live = renderer.upload(LAYOUT, &[0; 23]).unwrap();
        assert_ne!(allocation(&live), old);
        retire(&mut renderer);
        let faulted = renderer
            .upload_with(LAYOUT, |upload| {
                let pool = [0x55; 23];
                // SAFETY: The entire source is local and lives through the
                // copy.
                unsafe { upload.copy_from(pool.as_ptr(), pool.len()) };
                false
            })
            .unwrap();
        assert!(faulted.is_none());
        let mut bytes = [0; 23];
        for (i, offset) in [6, 10, 18, 22].into_iter().enumerate() {
            bytes[offset] = i as u8 * 85;
        }
        let black = renderer
            .upload_with(LAYOUT, |upload| {
                // SAFETY: This local array is live and separate from the image.
                unsafe { upload.copy_from(bytes.as_ptr(), bytes.len()) };
                true
            })
            .unwrap()
            .unwrap();
        assert_eq!(allocation(&black), old);
        let last = submit(&mut renderer, &black);
        drop(renderer);
        for pixel in first.pixels().unwrap().unwrap() {
            assert!(pixel[..3].iter().all(|c| (c.to_f32() - 2.03).abs() < 0.002));
        }
        for (i, pixel) in last.pixels().unwrap().unwrap().iter().enumerate() {
            assert!(pixel[..3].iter().all(|c| c.to_f32() == 0.0));
            assert!((pixel[3].to_f32() - i as f32 / 3.0).abs() < 0.001);
        }
    }
}
