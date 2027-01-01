mod upload;

use std::cell::Cell;
use std::fmt;
use std::rc::Rc;

use ash::vk;
pub use upload::Upload;
use yambaru_color::Calibration;

use crate::device::{Gpu, Mapped, WORKING};
use crate::dmabuf::Allocation;
use crate::frame::Slot;
use crate::lease::Read;
use crate::{Error, Format};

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

pub(crate) enum Memory {
    Device(vk::DeviceMemory),
    Upload(Mapped),
}

impl From<vk::DeviceMemory> for Memory {
    fn from(memory: vk::DeviceMemory) -> Self {
        Self::Device(memory)
    }
}

pub(crate) struct Image {
    pub gpu: Rc<Gpu>,
    pub handle: vk::Image,
    pub view: vk::ImageView,
    pub descriptor: vk::DescriptorSet,
    pub size: [u32; 2],
    memory: Option<Memory>,
}

impl Image {
    pub fn create<M: Into<Memory>>(
        gpu: &Rc<Gpu>,
        info: &vk::ImageCreateInfo<'_>,
        opaque: bool,
        allocate: impl FnOnce(vk::Image, vk::MemoryRequirements) -> Result<M, Error>,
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
            memory: None,
        };
        // SAFETY: A live image on this device, not yet bound.
        let requirements = unsafe { raw.get_image_memory_requirements(handle) };
        let memory = match image.memory.insert(allocate(handle, requirements)?.into()) {
            Memory::Device(memory) => *memory,
            Memory::Upload(map) => map.memory,
        };
        // SAFETY: The allocator uses this image's requirements.
        unsafe { raw.bind_image_memory(handle, memory, 0)? };
        image.with_view(info.format, opaque)
    }

    /// # Safety
    /// Take exclusive ownership of a bound image and its allocation on this
    /// device, with no pending commands and the specified format and extent.
    pub unsafe fn from_bound(
        gpu: &Rc<Gpu>,
        handle: vk::Image,
        memory: vk::DeviceMemory,
        size: [u32; 2],
        format: Format,
    ) -> Result<Self, Error> {
        Self {
            gpu: gpu.clone(),
            handle,
            memory: Some(Memory::Device(memory)),
            view: vk::ImageView::null(),
            descriptor: vk::DescriptorSet::null(),
            size,
        }
        .with_view(format.vk(), format.opaque())
    }

    fn with_view(mut self, format: vk::Format, opaque: bool) -> Result<Self, Error> {
        let mut view = vk::ImageViewCreateInfo::default()
            .image(self.handle)
            .format(format)
            .view_type(vk::ImageViewType::TYPE_2D)
            .subresource_range(color());
        if opaque {
            view = view.components(vk::ComponentMapping::default().a(vk::ComponentSwizzle::ONE));
        }
        // SAFETY: Only the sampled XRGB view needs a non-identity component
        // mapping. The image is already bound and has this exact format.
        self.view = unsafe { self.gpu.raw.create_image_view(&view, None)? };
        Ok(self)
    }

    pub fn target(
        gpu: &Rc<Gpu>,
        size: [u32; 2],
        format: vk::Format,
        sampled: bool,
    ) -> Result<Self, Error> {
        Self::attachment(gpu, size, format, sampled, |info, bits| {
            gpu.allocate(info, bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
        })
    }

    /// Try optional space without reclaiming cached client uploads. A full
    /// heap or allocation table must still allow a smaller live attachment.
    pub fn spare(gpu: &Rc<Gpu>, size: [u32; 2]) -> Result<Option<Self>, Error> {
        let result = Self::attachment(gpu, size, WORKING, true, |info, bits| {
            gpu.device
                .allocate(info, bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
        });
        match result {
            Ok(image) => Ok(Some(image)),
            Err(
                Error::Busy
                | Error::NoMemoryType
                | Error::Vulkan(
                    vk::Result::ERROR_OUT_OF_DEVICE_MEMORY | vk::Result::ERROR_OUT_OF_HOST_MEMORY,
                ),
            ) => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn attachment(
        gpu: &Rc<Gpu>,
        size: [u32; 2],
        format: vk::Format,
        sampled: bool,
        allocate: impl FnOnce(vk::MemoryAllocateInfo<'_>, u32) -> Result<vk::DeviceMemory, Error>,
    ) -> Result<Self, Error> {
        let mut usage = vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC;
        if sampled {
            usage |= vk::ImageUsageFlags::SAMPLED;
        }
        let info = image_info(size, format).usage(usage);
        let mut image = Self::create(gpu, &info, false, |_, req| {
            allocate(
                vk::MemoryAllocateInfo::default().allocation_size(req.size),
                req.memory_type_bits,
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

    pub fn area(&self) -> vk::Rect2D {
        let [width, height] = self.size;
        vk::Rect2D::default().extent(vk::Extent2D { width, height })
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
        // No view, image or outstanding GPU read can alias a new binding.
        match self.memory.take() {
            Some(Memory::Device(memory)) => self.gpu.free(memory),
            Some(Memory::Upload(map)) => self.gpu.recycle(map),
            None => {}
        }
    }
}

/// An SDR display transform prepared for one renderer. Clones share the
/// immutable profile and its device-code thresholds.
#[derive(Clone, Debug)]
pub struct DisplayCalibration {
    profile: Calibration,
    pub(crate) table: Texture,
}

impl DisplayCalibration {
    pub fn profile(&self) -> &Calibration {
        &self.profile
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

pub(crate) enum Source {
    Encoded {
        image: Image,
        format: Format,
        backing: Backing,
    },

    // Keep the slot pinned through the last consuming flight. Its working
    // image is already sampled and has no client format or ownership lease.
    Page(Rc<Slot>),
}

impl Source {
    pub fn image(&self) -> &Image {
        match self {
            Self::Encoded { image, .. } => image,
            Self::Page(slot) => slot.working(),
        }
    }

    pub fn format(&self) -> Option<Format> {
        match self {
            Self::Encoded { format, .. } => Some(*format),
            Self::Page(_) => None,
        }
    }

    pub fn backing(&self) -> Option<&Backing> {
        match self {
            Self::Encoded { backing, .. } => Some(backing),
            Self::Page(_) => None,
        }
    }
}

pub(crate) enum Backing {
    Detached {
        acquired: Cell<bool>,
    },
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
        self.0.image().size
    }

    pub(crate) fn new(mut image: Image, format: Format, backing: Backing) -> Result<Self, Error> {
        image.bind_sampled()?;
        Ok(Self(Rc::new(Source::Encoded {
            image,
            format,
            backing,
        })))
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        if let Self::Encoded {
            image,
            backing: Backing::DmaBuf { allocation, .. },
            ..
        } = self
        {
            // No live texture or submission remains. Remove before dropping
            // the read, whose release callback may immediately reuse the
            // buffer.
            image
                .gpu
                .imports
                .as_ref()
                .expect("imported image")
                .remove(*allocation);
        }
    }
}
