use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::thread;
use std::time::{Duration, Instant};

use super::*;
use crate::image::HOST;
use crate::{Draw, Plan, Target};

fn export(renderer: &Renderer) -> Result<(OwnedFd, Layout), Error> {
    let gpu = &renderer.gpu;
    let imports = gpu
        .imports
        .as_ref()
        .expect("Lavapipe DMA-BUF import support");
    assert!(
        imports.support.exportable,
        "Lavapipe DMA-BUF export unavailable"
    );
    let size = [16, 16];
    let mut list =
        vk::ImageDrmFormatModifierListCreateInfoEXT::default().drm_format_modifiers(&[LINEAR]);
    let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(DMA);
    let info = image_info(size, RGB)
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
    // SAFETY: Explicit linear single-plane image in a private, coherent allocation.
    // Only the host writes, using the driver's layout, before handing off the FD.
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
            pixel.write_bytes(if y == 15 { 255 } else { 0 }, size[0] as usize * 4);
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
            format: Format::Xrgb8888,
            offset: plane.offset.try_into().unwrap(),
            stride: plane.row_pitch.try_into().unwrap(),
        },
    ))
}

#[test]
#[ignore = "requires isolated Lavapipe with real DMA-BUF export"]
fn exported_linear_rgb_plane_is_imported_not_copied_as_shm() {
    let driver = std::env::var("VK_DRIVER_FILES").expect("pin the Lavapipe ICD");
    assert!(driver.contains("lvp_icd") && !driver.contains(':'));
    let mut renderer = Renderer::new(None).unwrap();
    assert!(renderer.device_name().contains("llvmpipe"));
    let (fd, layout) = export(&renderer).unwrap();
    let bytes = dmabuf_size(fd.as_fd()).expect("a memfd is not a DMA-BUF");
    eprintln!("Lavapipe kernel DMA-BUF: {bytes} bytes, {layout:?}");
    // SAFETY: Same device, producer finished above; no other writer exists.
    let texture = unsafe { renderer.import(layout, LINEAR, fd.as_fd()) }.unwrap();
    let draws = [Draw {
        texture: &texture,
        origin: [0, 0],
    }];
    let frame = renderer
        .submit(Plan {
            target: Target {
                epoch: 1,
                output: 1,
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
        .unwrap();
    drop(texture);
    let timeout = Instant::now() + Duration::from_secs(3);
    while !frame.is_ready().unwrap() {
        assert!(Instant::now() < timeout);
        thread::sleep(Duration::from_micros(100));
    }
    assert_eq!(renderer.retire().unwrap(), 1);
    let pixels = frame.pixels().unwrap().unwrap();
    assert_eq!(pixels[0].map(half::f16::to_f32), [0.0, 0.0, 0.0, 1.0]);
    assert!((pixels[255][0].to_f32() - 2.03).abs() < 0.002);
    assert_eq!(dmabuf_size(fd.as_fd()).unwrap(), bytes);
}
