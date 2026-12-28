use std::cell::Cell;
use std::rc::Rc;
use std::{fmt, ptr};

use ash::vk;

use crate::device::Gpu;
use crate::dmabuf::Allocation;
use crate::lease::Read;
use crate::{Error, Format, Layout, Renderer};

pub(crate) const HOST: vk::MemoryPropertyFlags = vk::MemoryPropertyFlags::from_raw(
    vk::MemoryPropertyFlags::HOST_VISIBLE.as_raw()
        | vk::MemoryPropertyFlags::HOST_COHERENT.as_raw(),
);

pub(crate) fn color() -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange::default()
        .aspect_mask(vk::ImageAspectFlags::COLOR)
        .level_count(1)
        .layer_count(1)
}

pub(crate) fn image_info(size: [u32; 2], format: vk::Format) -> vk::ImageCreateInfo<'static> {
    vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .extent(vk::Extent3D {
            width: size[0],
            height: size[1],
            depth: 1,
        })
        .format(format)
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .usage(vk::ImageUsageFlags::SAMPLED)
}

pub(crate) struct Image {
    pub gpu: Rc<Gpu>,
    pub handle: vk::Image,
    pub view: vk::ImageView,
    pub descriptor: vk::DescriptorSet,
    pub size: [u32; 2],
    memory: vk::DeviceMemory,
}

impl Image {
    pub fn create(
        gpu: &Rc<Gpu>,
        info: &vk::ImageCreateInfo<'_>,
        opaque: bool,
        allocate: impl FnOnce(vk::Image, vk::MemoryRequirements) -> Result<vk::DeviceMemory, Error>,
    ) -> Result<Self, Error> {
        let raw = &gpu.raw;
        let size = [info.extent.width, info.extent.height];
        gpu.check_size(size)?;
        // SAFETY: Callers use a supported format, single mip/layer and checked
        // extent.
        let handle = unsafe { raw.create_image(info, None)? };
        let mut image = Self {
            gpu: Rc::clone(gpu),
            handle,
            view: vk::ImageView::null(),
            descriptor: vk::DescriptorSet::null(),
            size,
            memory: vk::DeviceMemory::null(),
        };
        // SAFETY: A live image on this device, not yet bound.
        let requirements = unsafe { raw.get_image_memory_requirements(handle) };
        image.memory = allocate(handle, requirements)?;
        let mut view = vk::ImageViewCreateInfo::default()
            .image(handle)
            .format(info.format)
            .view_type(vk::ImageViewType::TYPE_2D)
            .subresource_range(color());
        if opaque {
            view = view.components(vk::ComponentMapping::default().a(vk::ComponentSwizzle::ONE));
        }
        // SAFETY: The allocator uses this image's requirements. Only the
        // sampled XRGB view needs a non-identity component mapping.
        unsafe {
            raw.bind_image_memory(handle, image.memory, 0)?;
            image.view = raw.create_image_view(&view, None)?;
        }
        Ok(image)
    }

    pub fn target(
        gpu: &Rc<Gpu>,
        size: [u32; 2],
        format: vk::Format,
        sampled: bool,
    ) -> Result<Self, Error> {
        let mut usage = vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC;
        if sampled {
            usage |= vk::ImageUsageFlags::SAMPLED;
        }
        let info = image_info(size, format).usage(usage);
        let mut image = Self::create(gpu, &info, false, |_, req| {
            gpu.allocate(
                vk::MemoryAllocateInfo::default().allocation_size(req.size),
                req.memory_type_bits,
                vk::MemoryPropertyFlags::DEVICE_LOCAL,
            )
        })?;
        if sampled {
            image.bind_sampled()?;
        }
        Ok(image)
    }

    fn bind_sampled(&mut self) -> Result<(), Error> {
        let gpu = &self.gpu;
        let layouts = [gpu.pipeline.descriptors];
        let allocation = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(gpu.pipeline.pool)
            .set_layouts(&layouts);
        // SAFETY: Session-local access serializes pool operations. No command
        // references this new set; its single binding matches both pipelines.
        unsafe {
            self.descriptor = gpu.raw.allocate_descriptor_sets(&allocation)?[0];
            let binding = [vk::DescriptorImageInfo::default()
                .image_view(self.view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
            let write = vk::WriteDescriptorSet::default()
                .dst_set(self.descriptor)
                .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                .image_info(&binding);
            gpu.raw.update_descriptor_sets(&[write], &[]);
        }
        Ok(())
    }

    pub fn barrier(&self) -> vk::ImageMemoryBarrier<'static> {
        vk::ImageMemoryBarrier::default()
            .image(self.handle)
            .subresource_range(color())
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        // SAFETY: The last reference is dropped after any submission completes.
        unsafe {
            if self.descriptor != vk::DescriptorSet::null() {
                let _ = self
                    .gpu
                    .raw
                    .free_descriptor_sets(self.gpu.pipeline.pool, &[self.descriptor]);
            }
            self.gpu.raw.destroy_image_view(self.view, None);
            self.gpu.raw.destroy_image(self.handle, None);
        }
        self.gpu.free(self.memory);
    }
}

/// Immutable sampled image. Clones share the GPU storage, not the input slice.
#[derive(Clone)]
pub struct Texture(pub(crate) Rc<Source>);

impl fmt::Debug for Texture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Texture")
            .field("size", &self.size())
            .finish_non_exhaustive()
    }
}

pub(crate) struct Source {
    pub image: Image,
    pub backing: Backing,
}

pub(crate) enum Backing {
    Shm {
        uploaded: Cell<bool>,
    },
    DmaBuf {
        allocation: Allocation,
        read: Read,
        released: Cell<u64>,
    },
}

impl Texture {
    pub fn size(&self) -> [u32; 2] {
        self.0.image.size
    }

    pub(crate) fn new(mut image: Image, backing: Backing) -> Result<Self, Error> {
        image.bind_sampled()?;
        Ok(Self(Rc::new(Source { image, backing })))
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        let gpu = &self.image.gpu;
        if let Backing::DmaBuf { allocation, .. } = self.backing {
            // No live texture or submission remains. Remove before dropping
            // the read, whose release callback may immediately reuse the
            // buffer.
            gpu.imports
                .as_ref()
                .expect("imported image")
                .remove(allocation);
        }
    }
}

impl Renderer {
    /// Linear sampled-image support, independent of DRM import and output.
    pub fn supports_shm(&self, format: Format) -> bool {
        self.gpu.upload.get(format).is_some()
    }

    /// Copy visible SHM bytes while the producer's read lease is held. `bytes`
    /// starts at the pool base; no shared memory is referenced after this call.
    pub fn upload(&self, layout: Layout, bytes: &[u8]) -> Result<Texture, Error> {
        self.gpu.alive()?;
        self.gpu.track(self.upload_inner(layout, bytes))
    }

    fn upload_inner(&self, layout: Layout, bytes: &[u8]) -> Result<Texture, Error> {
        layout.validate(bytes.len() as u64)?;
        let gpu = &self.gpu;
        gpu.upload.check(layout.format, layout.size)?;
        let info = image_info(layout.size, layout.format.vk())
            .tiling(vk::ImageTiling::LINEAR)
            .initial_layout(vk::ImageLayout::PREINITIALIZED);
        let image = Image::create(gpu, &info, layout.format.opaque(), |_, req| {
            gpu.allocate(
                vk::MemoryAllocateInfo::default().allocation_size(req.size),
                req.memory_type_bits,
                HOST,
            )
        })?;
        let subresource = vk::ImageSubresource::default().aspect_mask(vk::ImageAspectFlags::COLOR);
        let [width, height] = layout.size.map(|v| v as usize);
        // SAFETY: The fresh linear image is not yet visible to the queue.
        // Vulkan gives the destination offset and pitch in this coherent
        // mapping. The checked source contains every visible row, even if the
        // last is unpadded.
        unsafe {
            let plane = gpu
                .raw
                .get_image_subresource_layout(image.handle, subresource);
            let map =
                gpu.raw
                    .map_memory(image.memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())?;
            let dst = map.cast::<u8>().add(plane.offset as usize);
            let src = bytes.as_ptr().add(layout.offset as usize);
            for y in 0..height {
                ptr::copy_nonoverlapping(
                    src.add(y * layout.stride as usize),
                    dst.add(y * plane.row_pitch as usize),
                    width * 4,
                );
            }
            gpu.raw.unmap_memory(image.memory);
        }
        Texture::new(
            image,
            Backing::Shm {
                uploaded: Cell::new(false),
            },
        )
    }
}
