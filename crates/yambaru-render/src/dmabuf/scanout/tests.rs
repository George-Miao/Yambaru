use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};

use ash::vk;
use yambaru_color::{Calibration, Target as Output};
use yambaru_color_tests::monitor;
use yambaru_core::geometry::Zoom;

use super::{Gpu, Image, Scanout, Usage};
use crate::dmabuf::{DMA, LINEAR, VIEWS};
use crate::image::{HOST, image_info};
use crate::lease::{Commit, Lease};
use crate::{
    Damage, Draw, Error, Format, Frame, Layout, Pixels, Plan, Renderer, Target, WindowScene,
};

const SOURCE: Layout = Layout {
    size: [17, 16],
    format: Format::Xrgb8888,
    offset: 0,
    stride: 68,
};

struct Plane {
    layout: Layout,
    fd: OwnedFd,
}

impl Plane {
    // Produce an exclusive DMA-BUF of the exact format, modifier and usage
    // being tested, without a GBM device or an active display.
    fn export(renderer: &Renderer, format: Format) -> Option<Self> {
        let gpu = &renderer.gpu;
        let imports = gpu.imports.as_ref()?;
        let mut layout = Layout { format, ..SOURCE };
        let (plane, usage) = imports
            .support
            .attachment(layout, renderer.supports_xrgb_copy(layout.size))
            .ok()?;
        if !plane.exportable || !plane.fits(layout.size) || !renderer.accepts(format, LINEAR) {
            return None;
        }
        let mut list =
            vk::ImageDrmFormatModifierListCreateInfoEXT::default().drm_format_modifiers(&[LINEAR]);
        let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(DMA);
        let mut views = vk::ImageFormatListCreateInfo::default().view_formats(&VIEWS);
        let mut info = image_info(layout.size, format.vk())
            .usage(usage.usage())
            .flags(usage.flags())
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .push_next(&mut list)
            .push_next(&mut external);
        if usage == Usage::DisplayAndCopy {
            info = info.push_next(&mut views);
        }
        let mut memory = vk::DeviceMemory::null();
        let image = Image::create(gpu, &info, false, |handle, req| {
            let mut export = vk::ExportMemoryAllocateInfo::default().handle_types(DMA);
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(handle);
            let allocation = vk::MemoryAllocateInfo::default()
                .allocation_size(req.size)
                .push_next(&mut export)
                .push_next(&mut dedicated);
            memory = gpu.allocate(allocation, req.memory_type_bits, HOST)?;
            Ok(memory)
        })
        .unwrap();
        let subresource =
            vk::ImageSubresource::default().aspect_mask(vk::ImageAspectFlags::MEMORY_PLANE_0_EXT);
        let get = vk::MemoryGetFdInfoKHR::default()
            .memory(memory)
            .handle_type(DMA);
        // SAFETY: Only the dedicated, exportable allocation is queried. The
        // producer image is never submitted and drops before import.
        let (fd, plane) = unsafe {
            let plane = gpu
                .raw
                .get_image_subresource_layout(image.handle, subresource);
            let raw = imports.fd.get_memory_fd(&get).unwrap();
            (OwnedFd::from_raw_fd(raw), plane)
        };
        layout.offset = plane.offset.try_into().unwrap();
        layout.stride = plane.row_pitch.try_into().unwrap();
        Some(Self { layout, fd })
    }

    fn import(&self, renderer: &Renderer) -> Scanout {
        // SAFETY: Same-device private allocation from export(), no KMS or
        // external users. Neither import gives the renderer the original FD.
        let import = |fd| unsafe { renderer.import_scanout(self.layout, fd) };
        let out = import(self.fd.as_fd()).unwrap();
        let duplicate = self.fd.try_clone().unwrap();
        assert!(matches!(import(duplicate.as_fd()), Err(Error::Busy)));
        out
    }

    fn read(&self, renderer: &Renderer, out: Scanout) -> Pixels {
        let commit = Commit {
            epoch: 1,
            generation: 1,
            surface: 1,
            serial: 1,
        };
        let lease = Lease::implicit(commit, self.fd.try_clone().unwrap(), |_, status| {
            status.unwrap()
        })
        .unwrap();
        let read = lease.read(commit).unwrap();
        let snapshot = || renderer.copy_dmabuf(self.layout, LINEAR, &read);
        assert!(matches!(snapshot(), Err(Error::Busy)));
        drop(out);
        let pixels = snapshot().unwrap().run().unwrap();
        assert_eq!(renderer.retire_copies(), 0);
        pixels
    }
}

fn wait(frame: &Frame) {
    let timeout = Instant::now() + Duration::from_secs(3);
    while !frame.is_ready().unwrap() {
        assert!(Instant::now() < timeout, "GPU timeout");
        std::thread::yield_now();
    }
}

#[test]
#[ignore = "requires isolated Lavapipe with DMA-BUF and sync-file export"]
fn scanout_preserves_display_codes_and_releases_independently_of_history() {
    let driver = std::env::var("VK_DRIVER_FILES").expect("pin the Lavapipe ICD");
    assert!(driver.contains("lvp_icd") && !driver.contains(':'));
    let mut renderer = Renderer::from_gpu(Gpu::new(None, true).unwrap());
    assert!(renderer.device_name().contains("llvmpipe"));
    if renderer.gpu.export.is_none() {
        eprintln!("scanout unavailable: no SYNC_FD export");
        return;
    }
    let pixels: [[u8; 4]; 17 * 16] = std::array::from_fn(|i| {
        let c = i as u8;
        [c, !c, c.rotate_left(3), 0]
    });
    let texture = renderer.upload(SOURCE, pixels.as_flattened()).unwrap();
    let draws = [Draw::new(&texture, [0, 0])];
    let plan = Plan {
        target: Target {
            epoch: 1,
            output: 1,
            generation: 1,
            frame: 1,
            revision: 1,
        },
        size: SOURCE.size,
        deadline: Instant::now(),
        draws: &draws,
        cursor: None,
        readback: false,
    };
    let profile = Calibration::from_icc(&monitor([1.4; 3])).unwrap();
    let calibration = renderer.prepare_calibration(&profile).unwrap();
    let view = Zoom::default()
        .increased()
        .view(SOURCE.size, [17., 16.])
        .unwrap();
    for (format, target) in [
        (Format::Xrgb8888, Output::SDR),
        (Format::Xrgb2101010, Output::hdr10(203, 1000).unwrap()),
    ] {
        let Some(plane) = Plane::export(&renderer, format) else {
            eprintln!("no exportable external color attachment for {format:?}");
            continue;
        };
        let out = plane.import(&renderer);
        let plain = WindowScene::default();
        assert!(matches!(
            renderer.windows_scanout(plan, Output::CAPTURE, 0, plain, &out),
            Err(Error::InvalidLayout)
        ));
        let small = Plan {
            size: [16; 2],
            ..plan
        };
        assert!(matches!(
            renderer.windows_scanout(small, target, 0, plain, &out),
            Err(Error::InvalidLayout)
        ));
        assert!(out.available());
        // A host consumer still needs the Vulkan completion check even
        // when the same submission also resolves to a display attachment.
        let mut readback = renderer
            .windows_scanout(
                Plan {
                    readback: true,
                    ..plan
                },
                target,
                0,
                plain,
                &out,
            )
            .unwrap();
        assert!(readback.take_scanout_fence().is_none());
        wait(&readback);
        assert!(readback.pixels().unwrap().is_some());
        drop(readback);
        renderer.retire().unwrap();

        // Lose the export after queue_submit, then lose the display before
        // repaint. The returned frame drives retirement without another draw.
        renderer.gpu.fail_export.set(true);
        let mut orphan = renderer
            .windows_scanout(plan, target, 0, plain, &out)
            .unwrap();
        assert!(!renderer.gpu.fail_export.get());
        assert!(orphan.take_scanout_fence().is_none());
        assert!(!out.available());
        wait(&orphan);
        drop(orphan);
        assert!(!out.available());
        assert_eq!(renderer.retire().unwrap(), 1);
        assert!(out.available());

        let mut first = renderer
            .windows_scanout(plan, target, 0, plain, &out)
            .unwrap();
        assert!(first.scanout().unwrap().same(&out));
        if first.sync_file().is_some() {
            let producer = first.take_scanout_fence().unwrap();
            assert!(first.sync_file().is_none());
            drop(producer);
        }
        wait(&first);
        renderer.retire().unwrap();
        assert!(!out.available());
        assert!(matches!(
            renderer.windows_scanout(plan, target, 0, plain, &out),
            Err(Error::Busy)
        ));
        let previous = first.history().unwrap();
        drop(first);
        assert!(out.available());
        // No draws on the second frame: repack retained light with a new
        // calibration and view. Compare to a complete offscreen redraw.
        let scene = WindowScene {
            calibration: Some(&calibration),
            magnification: view,
            ..plain
        };
        let retained = WindowScene {
            damage: Some(Damage {
                previous: &previous,
                rect: [0; 4],
            }),
            ..scene
        };
        let frame = renderer
            .windows_scanout(Plan { draws: &[], ..plan }, target, 7, retained, &out)
            .unwrap();
        wait(&frame);
        assert!(frame.xrgb8888().unwrap().is_none());
        assert!(frame.xrgb2101010().unwrap().is_none());
        assert!(
            frame
                .gpu_times()
                .unwrap()
                .is_none_or(|(_, readback)| readback.is_none())
        );
        let history = frame.history().unwrap();
        drop(frame);
        assert!(!out.available());
        renderer.retire().unwrap();
        assert!(out.available());
        let actual = plane.read(&renderer, out);
        drop(history);
        let reference = renderer.windows(plan, target, 7, scene).unwrap();
        wait(&reference);
        let expected = if format == Format::Xrgb8888 {
            reference.xrgb8888()
        } else {
            reference.xrgb2101010()
        };
        assert_eq!(actual.bytes(), expected.unwrap().unwrap());
        eprintln!("shared resolve verified: {format:?}");
        let out = plane.import(&renderer);
        let copy = renderer.copy_xrgb_scanout(
            plan.target,
            plan.deadline,
            &texture,
            Default::default(),
            &out,
        );
        if !out.supports_xrgb_copy() {
            assert!(matches!(copy, Err(Error::UnsupportedFormat)));
            continue;
        }
        let copy = copy.unwrap();
        wait(&copy);
        assert!(copy.history().is_none());
        assert!(copy.xrgb8888().unwrap().is_none());
        drop(copy);
        renderer.retire().unwrap();
        let actual = plane.read(&renderer, out);
        let expected = pixels.map(|[b, g, r, _]| [b, g, r, 255]);
        assert_eq!(actual.bytes(), expected.as_flattened());
    }
}
