use std::{ptr, rc::Rc, slice};

use ash::vk;
use half::f16;

use crate::Error;
use crate::device::Gpu;
use crate::image::{HOST, Image};

pub(crate) struct Readback {
    gpu: Rc<Gpu>,
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    map: *const [f16; 4],
    len: usize,
}

impl Readback {
    pub fn new(image: &Image) -> Result<Self, Error> {
        let gpu = &image.gpu;
        let [width, height] = image.size.map(|d| d as usize);
        let len = width * height;
        let info = vk::BufferCreateInfo::default()
            .size((len * 8) as u64)
            .usage(vk::BufferUsageFlags::TRANSFER_DST);
        // SAFETY: The validated image size is nonzero and each pixel is eight bytes.
        let buffer = unsafe { gpu.raw.create_buffer(&info, None)? };
        let mut result = Self {
            gpu: Rc::clone(gpu),
            buffer,
            memory: vk::DeviceMemory::null(),
            map: ptr::null(),
            len,
        };
        // SAFETY: The buffer is live, owned by result and not yet bound.
        let req = unsafe { gpu.raw.get_buffer_memory_requirements(buffer) };
        result.memory = gpu.allocate(
            vk::MemoryAllocateInfo::default().allocation_size(req.size),
            req.memory_type_bits,
            HOST,
        )?;
        // SAFETY: Matching host-visible, coherent storage at aligned offset zero.
        unsafe {
            gpu.raw.bind_buffer_memory(buffer, result.memory, 0)?;
            result.map = gpu
                .raw
                .map_memory(
                    result.memory,
                    0,
                    vk::WHOLE_SIZE,
                    vk::MemoryMapFlags::empty(),
                )?
                .cast();
        }
        Ok(result)
    }

    pub fn record(&self, cmd: vk::CommandBuffer, image: &Image) {
        let raw = &self.gpu.raw;
        let src = vk::ImageLayout::TRANSFER_SRC_OPTIMAL;
        let barrier = image
            .barrier()
            .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .new_layout(src)
            .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
            .dst_access_mask(vk::AccessFlags::TRANSFER_READ);
        let region = vk::BufferImageCopy::default()
            .image_subresource(
                vk::ImageSubresourceLayers::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .layer_count(1),
            )
            .image_extent(vk::Extent3D {
                width: image.size[0],
                height: image.size[1],
                depth: 1,
            });
        let host = vk::MemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .dst_access_mask(vk::AccessFlags::HOST_READ);
        // SAFETY: Rendering ended; the image and matching tightly packed buffer
        // are exclusively owned by this frame through completion of the transfer.
        unsafe {
            raw.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier],
            );
            raw.cmd_copy_image_to_buffer(cmd, image.handle, src, self.buffer, &[region]);
            raw.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::HOST,
                vk::DependencyFlags::empty(),
                &[host],
                &[],
                &[],
            );
        }
    }

    /// # Safety
    /// The frame's fence must have signalled and the slot must remain pinned.
    pub unsafe fn pixels(&self) -> &[[f16; 4]] {
        // SAFETY: The entire buffer was written and made visible by record().
        // Mapping lasts as long as this slot and all f16 bit patterns are valid.
        unsafe { slice::from_raw_parts(self.map, self.len) }
    }
}

impl Drop for Readback {
    fn drop(&mut self) {
        // SAFETY: No pending copies or frame views remain. Freeing automatically unmaps.
        unsafe { self.gpu.raw.destroy_buffer(self.buffer, None) };
        self.gpu.free(self.memory);
    }
}
