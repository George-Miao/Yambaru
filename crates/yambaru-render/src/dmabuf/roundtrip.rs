use std::cell::Cell;
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use super::*;
use crate::image::HOST;
use crate::lease::{Commit, Flip, Lease, Output, Scanout};
use crate::{Draw, Plan, Target};

pub(super) fn export(renderer: &Renderer) -> Result<(OwnedFd, Layout), Error> {
    export_format(renderer, Format::Xrgb8888)
}

fn export_format(renderer: &Renderer, format: Format) -> Result<(OwnedFd, Layout), Error> {
    let gpu = &renderer.gpu;
    let imports = gpu
        .imports
        .as_ref()
        .expect("Lavapipe DMA-BUF import support");
    assert!(
        imports.support.get(format).unwrap().exportable,
        "Lavapipe DMA-BUF export unavailable"
    );
    let size = [16, 16];
    let mut list =
        vk::ImageDrmFormatModifierListCreateInfoEXT::default().drm_format_modifiers(&[LINEAR]);
    let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(DMA);
    let info = image_info(size, format.vk())
        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
        .push_next(&mut list)
        .push_next(&mut external);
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
    })?;
    let subresource =
        vk::ImageSubresource::default().aspect_mask(vk::ImageAspectFlags::MEMORY_PLANE_0_EXT);
    let get = vk::MemoryGetFdInfoKHR::default()
        .memory(memory)
        .handle_type(DMA);
    // SAFETY: Explicit linear single-plane image in a private, coherent
    // allocation. Only the host writes, using the driver's layout, before
    // handing off the FD.
    let (fd, plane) = unsafe {
        let plane = gpu
            .raw
            .get_image_subresource_layout(image.handle, subresource);
        let map = gpu
            .raw
            .map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())?;
        for y in 0..size[1] {
            let offset = plane.offset + u64::from(y) * plane.row_pitch;
            let pixel = map.cast::<u8>().add(offset as usize);
            if format == Format::Argb2101010 {
                let word = 520_u32 | (594 << 10) | (769 << 20) | ((y % 4) << 30);
                for x in 0..size[0] {
                    pixel
                        .cast::<u32>()
                        .add(x as usize)
                        .write_unaligned(word.to_le());
                }
            } else {
                pixel.write_bytes(if y == 15 { 255 } else { 0 }, size[0] as usize * 4);
            }
        }
        gpu.raw.unmap_memory(memory);
        (imports.fd.get_memory_fd(&get)?, plane)
    };
    // SAFETY: vkGetMemoryFdKHR transferred ownership of this descriptor.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    Ok((
        fd,
        Layout {
            size,
            format,
            offset: plane.offset.try_into().unwrap(),
            stride: plane.row_pitch.try_into().unwrap(),
        },
    ))
}

fn renderer() -> Renderer {
    let driver = std::env::var("VK_DRIVER_FILES").expect("pin the Lavapipe ICD");
    assert!(driver.contains("lvp_icd") && !driver.contains(':'));
    let renderer = Renderer::new(None).unwrap();
    assert!(renderer.device_name().contains("llvmpipe"));
    renderer
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn terminal_shutdown_loss_invalidates_retained_frame_readback() {
    unsafe extern "system" fn lost(_: vk::Device) -> vk::Result {
        vk::Result::ERROR_DEVICE_LOST
    }
    unsafe extern "system" fn oom(_: vk::Device) -> vk::Result {
        vk::Result::ERROR_OUT_OF_HOST_MEMORY
    }
    unsafe extern "system" fn lost_wait(
        _: vk::Device,
        _: u32,
        _: *const vk::Fence,
        _: vk::Bool32,
        _: u64,
    ) -> vk::Result {
        vk::Result::ERROR_DEVICE_LOST
    }
    for fallback in [false, true] {
        let mut renderer = renderer();
        let gpu = Rc::get_mut(&mut renderer.gpu).unwrap();
        let raw = gpu.raw.clone();
        let mut dispatch = raw.fp_v1_0().clone();
        dispatch.device_wait_idle = if fallback { oom } else { lost };
        dispatch.wait_for_fences = lost_wait;
        gpu.raw = ash::Device::from_parts_1_3(
            raw.handle(),
            dispatch,
            raw.fp_v1_1().clone(),
            raw.fp_v1_2().clone(),
            raw.fp_v1_3().clone(),
        );
        let frame = renderer
            .submit_sdr(Plan {
                target: Target {
                    epoch: 1,
                    output: 1,
                    generation: 1,
                    frame: 1,
                    revision: 1,
                },
                size: [1, 1],
                deadline: Instant::now(),
                draws: &[],
                cursor: None,
                readback: true,
            })
            .unwrap();
        // SAFETY: Complete the real submission before injecting shutdown loss.
        // The next driver fence query would return success, not device loss.
        unsafe { raw.device_wait_idle() }.unwrap();
        assert!(frame.is_ready().unwrap());
        drop(renderer);
        assert!(matches!(
            frame.pixels(),
            Err(Error::Vulkan(vk::Result::ERROR_DEVICE_LOST))
        ));
        let mut dst = [42; 4];
        assert!(matches!(
            frame.xrgb8888(),
            Err(Error::Vulkan(vk::Result::ERROR_DEVICE_LOST))
        ));
        assert!(matches!(
            frame.copy_xrgb8888(&mut dst, 4),
            Err(Error::Vulkan(vk::Result::ERROR_DEVICE_LOST))
        ));
        assert_eq!(dst, [42; 4]);
        assert!(matches!(
            frame.gpu_time(),
            Err(Error::Vulkan(vk::Result::ERROR_DEVICE_LOST))
        ));
    }
}

#[test]
#[ignore = "requires isolated Lavapipe with real DMA-BUF export"]
fn submission_failure_releases_only_unsubmitted_reads() {
    // Fault the real device's dispatch on this test thread only. Report OOM
    // before the driver sees work, then device loss after a real submission.
    thread_local! {
        static FORWARD: Cell<Option<vk::PFN_vkQueueSubmit>> = const { Cell::new(None) };
    }
    unsafe extern "system" fn submit(
        queue: vk::Queue,
        count: u32,
        submits: *const vk::SubmitInfo<'_>,
        fence: vk::Fence,
    ) -> vk::Result {
        let Some(forward) = FORWARD.get() else {
            return vk::Result::ERROR_OUT_OF_DEVICE_MEMORY;
        };
        // SAFETY: The dispatch arguments and PFN belong to this same device.
        let result = unsafe { forward(queue, count, submits, fence) };
        if result == vk::Result::SUCCESS {
            vk::Result::ERROR_DEVICE_LOST
        } else {
            result
        }
    }
    let mut renderer = renderer();
    let gpu = Rc::get_mut(&mut renderer.gpu).unwrap();
    let raw = &gpu.raw;
    let mut dispatch = raw.fp_v1_0().clone();
    let original = dispatch.queue_submit;
    dispatch.queue_submit = submit;
    gpu.raw = ash::Device::from_parts_1_3(
        raw.handle(),
        dispatch,
        raw.fp_v1_1().clone(),
        raw.fp_v1_2().clone(),
        raw.fp_v1_3().clone(),
    );
    let (fd, layout) = export(&renderer).unwrap();
    let releases = Rc::new(Cell::new(0));
    for serial in 1..=2 {
        let commit = Commit {
            epoch: 1,
            generation: 1,
            surface: 1,
            serial,
        };
        let count = releases.clone();
        let lease = Lease::implicit(commit, fd.try_clone().unwrap(), move |_, result| {
            result.unwrap();
            count.set(count.get() + 1);
        })
        .unwrap();
        // SAFETY: Same device, producer finished before export and no writers.
        let texture =
            unsafe { renderer.import(layout, LINEAR, lease.read(commit).unwrap()) }.unwrap();
        drop(lease);
        let draws = [Draw::new(&texture, [0, 0])];
        let plan = Plan {
            target: Target {
                epoch: 1,
                output: 1,
                generation: 1,
                frame: serial,
                revision: 1,
            },
            size: layout.size,
            deadline: Instant::now() + Duration::from_millis(16),
            draws: &draws,
            cursor: None,
            readback: false,
        };
        if serial == 1 {
            assert!(matches!(
                renderer.submit(plan),
                Err(Error::Vulkan(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY))
            ));
            FORWARD.set(Some(original));
        } else {
            assert!(matches!(
                renderer.submit(plan),
                Err(Error::Vulkan(vk::Result::ERROR_DEVICE_LOST))
            ));
            FORWARD.set(None);
            assert!(matches!(
                renderer.submit(plan),
                Err(Error::Vulkan(vk::Result::ERROR_DEVICE_LOST))
            ));
            assert!(matches!(
                renderer.retire(),
                Err(Error::Vulkan(vk::Result::ERROR_DEVICE_LOST))
            ));
        }
        drop(texture);
        assert_eq!(releases.get(), 1);
    }
    drop(renderer);
    assert_eq!(releases.get(), 2);
}

#[test]
#[ignore = "requires isolated Lavapipe with real DMA-BUF export"]
fn exported_linear_rgb_plane_is_imported_not_copied_as_shm() {
    let mut renderer = renderer();
    let (fd, layout) = export(&renderer).unwrap();
    let bytes = dmabuf_info(fd.as_fd())
        .map(|(_, bytes)| bytes)
        .expect("a memfd is not a DMA-BUF");
    eprintln!("Lavapipe kernel DMA-BUF: {bytes} bytes, {layout:?}");
    let commit = Commit {
        epoch: 1,
        generation: 9,
        surface: 8,
        serial: 1,
    };
    let released = Rc::new(Cell::new(false));
    let observed = released.clone();
    let lease = Lease::implicit(commit, fd.try_clone().unwrap(), move |id, result| {
        assert_eq!(commit, id);
        result.unwrap();
        assert!(!observed.replace(true));
    })
    .unwrap();
    // SAFETY: Same device, producer finished above; no other writer exists.
    let texture = unsafe { renderer.import(layout, LINEAR, lease.read(commit).unwrap()) }.unwrap();
    drop(lease);
    let draws = [Draw::new(&texture, [0, 0])];
    // Submit two displays against the same imported image without a CPU
    // wait between its FOREIGN_EXT release and the subsequent reacquire.
    let frames = [1, 2].map(|output| {
        renderer
            .submit(Plan {
                target: Target {
                    epoch: 1,
                    output,
                    generation: 1,
                    frame: 1,
                    revision: 1,
                },
                size: layout.size,
                draws: &draws,
                cursor: None,
                deadline: Instant::now() + Duration::from_millis(16),
                readback: true,
            })
            .unwrap()
    });
    drop(texture);
    assert!(!released.get());
    let timeout = Instant::now() + Duration::from_secs(3);
    for frame in frames.iter().rev() {
        assert_eq!(frame.commits(), &[commit]);
        while !frame.is_ready().unwrap() {
            assert!(Instant::now() < timeout);
            thread::sleep(Duration::from_micros(100));
        }
        let pixels = frame.pixels().unwrap().unwrap();
        assert_eq!(pixels[0].map(half::f16::to_f32), [0.0, 0.0, 0.0, 1.0]);
        assert!((pixels[255][0].to_f32() - 2.03).abs() < 0.002);
    }
    renderer.retire().unwrap();
    assert!(released.get());
    assert_eq!(
        dmabuf_info(fd.as_fd()).map(|(_, bytes)| bytes).unwrap(),
        bytes
    );
}

#[test]
#[ignore = "requires isolated Lavapipe with real DMA-BUF export"]
fn protected_import_fully_releases_before_capture_retires() {
    use crate::effects::Panel;

    let mut renderer = renderer();
    let (fd, layout) = export(&renderer).unwrap();
    let commit = Commit {
        epoch: 1,
        generation: 1,
        surface: 9,
        serial: 8,
    };
    let released = Rc::new(Cell::new(false));
    let observed = released.clone();
    let lease = Lease::implicit(commit, fd, move |_, status| {
        status.unwrap();
        assert!(!observed.replace(true));
    })
    .unwrap();
    // SAFETY: Same device, immutable source from the matching export.
    let texture = unsafe { renderer.import(layout, LINEAR, lease.read(commit).unwrap()) }.unwrap();
    let mut draw = Draw::new(&texture, [0, 0]);
    draw.privacy.private = true;
    let frame = renderer
        .panel(
            Plan {
                target: Target {
                    epoch: 1,
                    output: 1,
                    generation: 1,
                    frame: 1,
                    revision: 1,
                },
                size: layout.size,
                draws: &[draw],
                cursor: Some(draw),
                deadline: Instant::now(),
                readback: true,
            },
            yambaru_color::Target::CAPTURE,
            0,
            Panel {
                origin: [0, 0],
                size: layout.size,
                seconds: 0.,
                progress: 0.,
            },
        )
        .unwrap();
    drop(lease);
    drop(texture);
    assert!(released.get());
    assert!(frame.commits().is_empty());
    let timeout = Instant::now() + Duration::from_secs(3);
    while !frame.is_ready().unwrap() {
        assert!(Instant::now() < timeout);
        thread::sleep(Duration::from_micros(100));
    }
    for pixel in frame.pixels().unwrap().unwrap() {
        assert_eq!(pixel.map(half::f16::to_f32), [0., 0., 0., 1.]);
    }
}

#[test]
#[ignore = "requires isolated Lavapipe with real DMA-BUF export"]
fn ar30_linear_dma_import_and_client_snapshot_preserve_pq_and_two_bit_alpha() {
    use yambaru_color::{Alpha, Color};

    let mut renderer = renderer();
    let (fd, layout) = export_format(&renderer, Format::Argb2101010).unwrap();
    assert!(renderer.accepts(layout.format, LINEAR));
    renderer
        .validate_dmabuf(layout, LINEAR, fd.as_fd())
        .unwrap();
    let commit = Commit {
        epoch: 1,
        generation: 1,
        surface: 7,
        serial: 9,
    };
    let lease = Lease::implicit(commit, fd, |_, status| status.unwrap()).unwrap();
    let read = lease.read(commit).unwrap();
    let job = renderer.copy_dmabuf(layout, LINEAR, &read).unwrap();
    let copy = thread::spawn(move || job.run()).join().unwrap().unwrap();
    assert_eq!(renderer.retire_copies(), 0);
    let snapshot = renderer.upload(copy.layout(), copy.bytes()).unwrap();
    // SAFETY: We own this immutable DMA-BUF and its exact export layout.
    let imported = unsafe { renderer.import(layout, LINEAR, read) }.unwrap();
    let draws = [&snapshot, &imported]
        .into_iter()
        .enumerate()
        .map(|(i, texture)| Draw {
            color: Color::PQ.with_alpha(Alpha::Straight),
            ..Draw::new(texture, [16 * i as i32, 0])
        })
        .collect::<Vec<_>>();
    let frame = renderer
        .submit(Plan {
            target: Target {
                epoch: 1,
                output: 1,
                generation: 1,
                frame: 1,
                revision: 1,
            },
            size: [32, 4],
            deadline: Instant::now(),
            draws: &draws,
            cursor: None,
            readback: true,
        })
        .unwrap();
    let timeout = Instant::now() + Duration::from_secs(3);
    while !frame.is_ready().unwrap() {
        assert!(Instant::now() < timeout);
        thread::sleep(Duration::from_micros(100));
    }
    let pixels = frame.pixels().unwrap().unwrap();
    for y in 0..4 {
        let pixel = pixels[y * 32];
        assert_eq!(pixel, pixels[y * 32 + 16]);
        let alpha = y as f32 / 3.0;
        for (value, expected) in pixel
            .map(half::f16::to_f32)
            .into_iter()
            .zip([10., 2.03, 1., 1.])
        {
            assert!((value - expected * alpha).abs() < 0.006 * expected);
        }
    }
}

#[test]
#[ignore = "requires isolated Lavapipe with real DMA-BUF export"]
fn duplicate_allocations_cannot_bypass_a_pending_release() {
    let mut renderer = renderer();
    let (fd, layout) = export(&renderer).unwrap();
    let commit = Commit {
        epoch: 1,
        surface: 2,
        generation: 1,
        serial: 1,
    };
    let released = Rc::new(Cell::new(false));
    let count = released.clone();
    let lease = Lease::implicit(commit, fd.try_clone().unwrap(), move |_, status| {
        status.unwrap();
        assert!(!count.replace(true));
    })
    .unwrap();
    let read = lease.read(commit).unwrap();
    // SAFETY: All imports in this test use the same immutable plane exported
    // on this device. Each acquired read pins its own duplicate.
    let import = |renderer: &Renderer, read| unsafe { renderer.import(layout, LINEAR, read) };
    let texture = import(&renderer, read.clone()).unwrap();
    let other = Commit {
        serial: 2,
        ..commit
    };
    let independent =
        Lease::implicit(other, fd.try_clone().unwrap(), |_, status| status.unwrap()).unwrap();
    let alias = independent.read(other).unwrap();
    drop(lease);
    assert!(matches!(
        renderer.copy_dmabuf(layout, LINEAR, &alias),
        Err(Error::Busy)
    ));

    // Hold the real GPU queue behind an unsignalled timeline value. Capture
    // outcomes before asserting so a regression cannot strand the queue.
    let gpu = renderer.gpu.clone();
    let mut kind =
        vk::SemaphoreTypeCreateInfo::default().semaphore_type(vk::SemaphoreType::TIMELINE);
    let info = vk::SemaphoreCreateInfo::default().push_next(&mut kind);
    // SAFETY: Timeline support is enabled for DMA-BUF imports.
    let gate = unsafe { gpu.raw.create_semaphore(&info, None) }.unwrap();
    let waits = [gate];
    let mut timeline = vk::TimelineSemaphoreSubmitInfo::default().wait_semaphore_values(&[1]);
    let hold = vk::SubmitInfo::default()
        .wait_semaphores(&waits)
        .wait_dst_stage_mask(&[vk::PipelineStageFlags::ALL_COMMANDS])
        .push_next(&mut timeline);
    // SAFETY: This queue is exclusively owned by the test. Signal below.
    unsafe { gpu.raw.queue_submit(gpu.queue, &[hold], vk::Fence::null()) }.unwrap();
    let draws = [Draw::new(&texture, [0, 0])];
    let frame = renderer.submit_sdr(Plan {
        target: Target {
            epoch: 1,
            output: 1,
            generation: 1,
            frame: 1,
            revision: 1,
        },
        size: layout.size,
        deadline: Instant::now() + Duration::from_millis(16),
        draws: &draws,
        cursor: None,
        readback: false,
    });
    drop(texture);
    let mut dst = vec![42; (layout.stride * layout.size[1]) as usize];
    let pending = frame.as_ref().is_ok_and(|frame| {
        matches!(frame.is_ready(), Ok(false))
            && matches!(frame.xrgb8888(), Ok(None))
            && matches!(frame.copy_xrgb8888(&mut dst, layout.stride), Ok(false))
            && matches!(frame.gpu_time(), Ok(None))
    });
    let repeated = import(&renderer, read);
    let duplicated = import(&renderer, alias.clone());
    let early = released.get();
    let signal = vk::SemaphoreSignalInfo::default().semaphore(gate).value(1);
    // SAFETY: The host satisfies the gate's only wait; drain before teardown.
    unsafe {
        gpu.raw.signal_semaphore(&signal).unwrap();
        gpu.raw.queue_wait_idle(gpu.queue).unwrap();
        gpu.raw.destroy_semaphore(gate, None);
    }
    assert!(pending);
    assert!(dst.iter().all(|byte| *byte == 42));
    let frame = frame.unwrap();
    assert!(frame.copy_xrgb8888(&mut dst, layout.stride).unwrap());
    assert_eq!(dst[3], 255);
    assert!(matches!(repeated, Err(Error::Busy)));
    assert!(matches!(duplicated, Err(Error::Busy)));
    assert!(!early);
    assert_eq!(renderer.retire().unwrap(), 1);
    assert!(released.get());
    let job = renderer.copy_dmabuf(layout, LINEAR, &alias).unwrap();
    assert!(matches!(import(&renderer, alias.clone()), Err(Error::Busy)));
    let copied = job.run().unwrap();
    assert_eq!(copied.commit(), other);
    assert_eq!(&copied.bytes()[15 * 16 * 4..], &[255; 64]);
    assert_eq!(renderer.retire_copies(), 0);
    let replacement = import(&renderer, alias).unwrap();
    assert_eq!(replacement.size(), layout.size);
}

#[test]
#[ignore = "requires isolated Lavapipe with real DMA-BUF export"]
fn thousand_frames_retire_after_the_last_gpu_and_scanout_use() {
    let mut renderer = renderer();
    let (fd, layout) = export(&renderer).unwrap();
    let output = Output {
        epoch: 7,
        connector: 1,
        generation: 8,
    };
    let mut scanout = Scanout::new(output);
    let releases = Rc::new(Cell::new(0));
    let mut submitted = 0;
    for serial in 1..=250 {
        let commit = Commit {
            epoch: output.epoch,
            surface: 2,
            generation: 1,
            serial,
        };
        let count = releases.clone();
        let lease = Lease::implicit(commit, fd.try_clone().unwrap(), move |id, result| {
            assert_eq!(id, commit);
            result.unwrap();
            assert_eq!(count.replace(serial), serial - 1);
        })
        .unwrap();
        let read = lease.read(commit).unwrap();
        let flip = |step| Flip {
            output,
            serial: 3 * serial + step,
        };
        scanout.submit(flip(0), Some(read.clone())).unwrap();
        scanout.flipped(flip(0)).unwrap();

        // SAFETY: The immutable plane is exported on this device; the lease
        // above has acquired it and all consumers from the last turn retired.
        let texture = unsafe { renderer.import(layout, LINEAR, read) }.unwrap();
        drop(lease);
        let draws = [Draw::new(&texture, [0, 0])];
        let mut plan = Plan {
            target: Target {
                epoch: 0,
                output: 1,
                generation: 8,
                frame: serial,
                revision: serial,
            },
            size: layout.size,
            deadline: Instant::now() + Duration::from_millis(16),
            draws: &draws,
            cursor: None,
            readback: false,
        };
        assert!(matches!(renderer.submit(plan), Err(Error::StaleCommit)));
        plan.target.epoch = output.epoch;
        // Two displays, an obsolete submitted frame and a retained capture.
        let mut capture = None;
        for target in [1, 2, 1, 3] {
            submitted += 1;
            plan.target.frame = submitted;
            plan.target.output = target;
            plan.readback = target == 3;
            let frame = renderer.submit(plan).unwrap();
            assert_eq!(frame.commits(), &[commit]);
            if plan.readback {
                capture = Some(frame);
            }
        }
        let capture = capture.unwrap();
        drop(texture);
        scanout.submit(flip(1), None).unwrap();
        scanout.failed(flip(1)).unwrap();
        scanout.submit(flip(2), None).unwrap();
        if serial % 2 == 0 {
            scanout.flipped(flip(2)).unwrap();
        }
        assert_eq!(releases.get(), serial - 1);
        let timeout = Instant::now() + Duration::from_secs(3);
        while !capture.is_ready().unwrap() {
            assert!(Instant::now() < timeout);
            thread::sleep(Duration::from_micros(100));
        }
        renderer.retire().unwrap();
        if serial % 2 != 0 {
            assert_eq!(releases.get(), serial - 1);
            scanout.flipped(flip(2)).unwrap();
        }
        assert_eq!(releases.get(), serial);
        let pixels = capture.pixels().unwrap().unwrap();
        assert!((pixels[255][1].to_f32() - 2.03).abs() < 0.002);
    }
    assert_eq!(renderer.retire().unwrap(), 0);
    eprintln!("{submitted} submissions, {} final releases", releases.get());
}
