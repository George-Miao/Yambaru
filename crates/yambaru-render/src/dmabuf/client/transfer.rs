//! Import the acquired allocation as bytes, never a client-described VkImage.
//! Only our private destination has a format, tiling, view and descriptor.

use std::cell::Cell;
use std::mem::ManuallyDrop;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use ash::khr::external_memory_fd;
use ash::vk::{self, AccessFlags as Access, ImageLayout, PipelineStageFlags as Stage};

use super::{ClientPlane, MAX_BUFFER, REAPING, Source, Status, TRANSFER};
use crate::device::{Copier, Device, Gpu, RGB, RGB10};
use crate::dmabuf::{DMA, LINEAR};
use crate::image::{Backing, HOST, Image, color, image_info};
use crate::lease::{Commit, Read};
use crate::{Error, Layout, Renderer, Texture};

const SHARED: vk::ExternalMemoryHandleTypeFlags = vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD;
const USAGE: vk::ImageUsageFlags = vk::ImageUsageFlags::from_raw(
    vk::ImageUsageFlags::SAMPLED.as_raw() | vk::ImageUsageFlags::TRANSFER_DST.as_raw(),
);

pub(crate) struct Detach {
    max: u64,
    rgb: Option<vk::Extent3D>,
    rgb10: Option<vk::Extent3D>,
}

impl Detach {
    pub(in crate::dmabuf) fn probe(
        instance: &ash::Instance,
        physical: vk::PhysicalDevice,
    ) -> Result<Option<Self>, Error> {
        let info = vk::PhysicalDeviceExternalBufferInfo::default()
            .usage(vk::BufferUsageFlags::TRANSFER_SRC)
            .handle_type(DMA);
        let mut buffer = vk::ExternalBufferProperties::default();
        let mut limits = vk::PhysicalDeviceVulkan13Properties::default();
        let mut driver = vk::PhysicalDeviceDriverProperties::default();
        let mut props = vk::PhysicalDeviceProperties2::default()
            .push_next(&mut limits)
            .push_next(&mut driver);
        // SAFETY: The enumerated physical device supports Vulkan 1.3 and the
        // DMA-BUF extension. Query the buffer independently of image imports.
        unsafe {
            instance.get_physical_device_external_buffer_properties(physical, &info, &mut buffer);
            instance.get_physical_device_properties2(physical, &mut props);
        }
        // The uncompressed source type below is an ANV guarantee. The
        // isolated roundtrip fixture instead supplies its own native export.
        if driver.driver_id != vk::DriverId::INTEL_OPEN_SOURCE_MESA
            && !(cfg!(test) && driver.driver_id == vk::DriverId::MESA_LLVMPIPE)
        {
            return Ok(None);
        }
        let memory = buffer.external_memory_properties;
        if !memory
            .external_memory_features
            .contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE)
            || !memory.compatible_handle_types.contains(DMA)
        {
            return Ok(None);
        }
        let extent = |format| {
            let mut external =
                vk::PhysicalDeviceExternalImageFormatInfo::default().handle_type(SHARED);
            let query = vk::PhysicalDeviceImageFormatInfo2::default()
                .format(format)
                .ty(vk::ImageType::TYPE_2D)
                .tiling(vk::ImageTiling::OPTIMAL)
                .usage(USAGE)
                .push_next(&mut external);
            let mut properties = vk::ExternalImageFormatProperties::default();
            let mut result = vk::ImageFormatProperties2::default().push_next(&mut properties);
            // SAFETY: Exact matching creation parameters on two logical
            // devices of this one physical device. No client image metadata.
            match unsafe {
                instance.get_physical_device_image_format_properties2(physical, &query, &mut result)
            } {
                Err(vk::Result::ERROR_FORMAT_NOT_SUPPORTED) => Ok(None),
                Err(error) => Err(error),
                Ok(()) => {
                    let max = result.image_format_properties.max_extent;
                    let memory = properties.external_memory_properties;
                    let required = vk::ExternalMemoryFeatureFlags::IMPORTABLE
                        | vk::ExternalMemoryFeatureFlags::EXPORTABLE;
                    Ok((memory.external_memory_features.contains(required)
                        && memory.compatible_handle_types.contains(SHARED))
                    .then_some(max))
                }
            }
        };
        let rgb = extent(RGB)?;
        let rgb10 = extent(RGB10)?;
        Ok((rgb.is_some() || rgb10.is_some()).then_some(Self {
            max: limits.max_buffer_size,
            rgb,
            rgb10,
        }))
    }

    fn supports(&self, layout: Layout, bytes: u64) -> bool {
        let extent = if layout.format.vk() == RGB {
            self.rgb
        } else {
            self.rgb10
        };
        bytes <= self.max
            && extent.is_some_and(|max| layout.size[0] <= max.width && layout.size[1] <= max.height)
    }
}

/// Completion of a copy on a separate logical device. Dropping this ticket
/// can cancel an unsent read, but never releases a submitted one early.
#[must_use]
pub struct Transfer {
    commit: Commit,
    state: Arc<Status>,
    texture: Option<Texture>,
}

impl Drop for Transfer {
    fn drop(&mut self) {
        self.state.sealed.store(true, Ordering::Release);
    }
}

impl Transfer {
    pub fn commit(&self) -> Commit {
        self.commit
    }

    /// Join the matching blocking task. `None` means the snapshot was not
    /// usable: fall back to the CPU while the original lease is held.
    /// Always retire reads via [`Renderer::retire_copies`], even on error.
    pub async fn wait(
        mut self,
        worker: impl Future<Output = Result<(), Error>>,
    ) -> Result<Option<Texture>, Error> {
        worker.await?;
        Ok(if self.state.copied.load(Ordering::Acquire) {
            self.texture.take()
        } else {
            None
        })
    }
}

// Only a blank compositor-owned allocation crosses the device boundary.
// The session never imports an FD or binds a producer's memory on this path.
struct Destination {
    device: Arc<Device>,
    layout: Layout,
    handle: vk::Image,
    memory: vk::DeviceMemory,
}

impl Destination {
    fn new(
        device: Arc<Device>,
        layout: Layout,
        requirements: vk::MemoryRequirements,
        fd: Option<OwnedFd>,
    ) -> Result<Self, Error> {
        let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(SHARED);
        let info = image_info(layout.size, layout.format.vk())
            .usage(USAGE)
            .push_next(&mut external);
        // SAFETY: Identical to the image requirements query at admission.
        let handle = unsafe { device.raw.create_image(&info, None)? };
        let mut image = Self {
            device,
            layout,
            handle,
            memory: vk::DeviceMemory::null(),
        };
        // SAFETY: Both devices use the same physical device, extensions and
        // image description. Validate the requirements on both sides. The
        // same mask and deterministic first fit select the same type index.
        let req = unsafe { image.device.raw.get_image_memory_requirements(handle) };
        if req.size != requirements.size || req.memory_type_bits != requirements.memory_type_bits {
            return Err(Error::NoMemoryType);
        }
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(handle);
        let allocate = vk::MemoryAllocateInfo::default()
            .allocation_size(req.size)
            .push_next(&mut dedicated);
        let flags = vk::MemoryPropertyFlags::DEVICE_LOCAL;
        image.memory = if let Some(fd) = fd {
            let mut import = vk::ImportMemoryFdInfoKHR::default()
                .handle_type(SHARED)
                .fd(fd.as_raw_fd());
            let memory = image.device.allocate(
                allocate.push_next(&mut import),
                req.memory_type_bits,
                flags,
            )?;
            let _ = fd.into_raw_fd();
            memory
        } else {
            let mut export = vk::ExportMemoryAllocateInfo::default().handle_types(SHARED);
            image
                .device
                .allocate(allocate.push_next(&mut export), req.memory_type_bits, flags)?
        };
        // SAFETY: Dedicated memory sized and typed for this exact image.
        unsafe {
            image
                .device
                .raw
                .bind_image_memory(handle, image.memory, 0)?
        };
        Ok(image)
    }

    fn texture(mut self, gpu: &Rc<Gpu>) -> Result<Texture, Error> {
        // SAFETY: Only used on the exporting device. Transfer keeps the
        // texture private until the remote write fence has completed.
        // Image takes ownership of both resources even on view failure.
        let image = unsafe {
            Image::from_bound(
                gpu,
                std::mem::take(&mut self.handle),
                std::mem::take(&mut self.memory),
                self.layout.size,
                self.layout.format,
            )?
        };
        Texture::new(
            image,
            self.layout.format,
            Backing::Detached {
                acquired: Cell::new(false),
            },
        )
    }
}

impl Drop for Destination {
    fn drop(&mut self) {
        // SAFETY: An unsubmitted or drained image, unless already transferred.
        unsafe { self.device.raw.destroy_image(self.handle, None) };
        self.device.free(self.memory);
    }
}

struct Commands {
    device: Arc<Device>,
    family: u32,
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    pool: vk::CommandPool,
    fence: vk::Fence,
}

impl Drop for Commands {
    fn drop(&mut self) {
        // SAFETY: Worker only. Never reached with a pending submission.
        unsafe {
            self.device.raw.destroy_command_pool(self.pool, None);
            self.device.raw.destroy_fence(self.fence, None);
            self.device.raw.destroy_buffer(self.buffer, None);
        }
        self.device.free(self.memory);
    }
}

impl Commands {
    // SAFETY: The FD has been proven native to this GPU and the matching
    // buffer usage, handle type and size have been checked with this driver.
    unsafe fn bind(
        device: Arc<Device>,
        family: u32,
        imports: &external_memory_fd::Device,
        fd: BorrowedFd<'_>,
        bytes: u64,
    ) -> Result<Self, Error> {
        let mut commands = Self {
            device,
            family,
            buffer: vk::Buffer::null(),
            memory: vk::DeviceMemory::null(),
            pool: vk::CommandPool::null(),
            fence: vk::Fence::null(),
        };
        let mut external = vk::ExternalMemoryBufferCreateInfo::default().handle_types(DMA);
        let info = vk::BufferCreateInfo::default()
            .size(bytes)
            .usage(vk::BufferUsageFlags::TRANSFER_SRC)
            .push_next(&mut external);
        let mut properties = vk::MemoryFdPropertiesKHR::default();
        let raw = &commands.device.raw;
        // SAFETY: A live native DMA-BUF, not an opaque handle. There is no
        // client-chosen image layout in the imported resource description.
        let requirements = unsafe {
            imports.get_memory_fd_properties(DMA, fd.as_raw_fd(), &mut properties)?;
            commands.buffer = raw.create_buffer(&info, None)?;
            raw.get_buffer_memory_requirements(commands.buffer)
        };
        if requirements.size > bytes {
            return Err(Error::UnsupportedFormat);
        }
        let duplicate = fd.try_clone_to_owned()?;
        let mut import = vk::ImportMemoryFdInfoKHR::default()
            .handle_type(DMA)
            .fd(duplicate.as_raw_fd());
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().buffer(commands.buffer);
        let allocation = vk::MemoryAllocateInfo::default()
            .allocation_size(bytes)
            .push_next(&mut import)
            .push_next(&mut dedicated);
        // ANV exposes compressed Xe2 types for TRANSFER_SRC and accepts
        // every type in the FD query. Its CPU-visible coherent types are
        // uncompressed: never bind a linear BO with a compressed PAT entry.
        // No CPU mapping or CPU read is involved.
        commands.memory = commands.device.allocate(
            allocation,
            requirements.memory_type_bits & properties.memory_type_bits,
            HOST,
        )?;
        let _ = duplicate.into_raw_fd();
        // SAFETY: Dedicated allocation with the intersected type mask, bound
        // at aligned offset zero. The whole resource fits in the DMA-BUF.
        unsafe { raw.bind_buffer_memory(commands.buffer, commands.memory, 0)? };
        Ok(commands)
    }

    fn record(&mut self, layout: Layout, handle: vk::Image) -> Result<vk::CommandBuffer, Error> {
        let raw = &self.device.raw;
        let image = vk::ImageMemoryBarrier::default()
            .image(handle)
            .subresource_range(color())
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED);
        let pool = vk::CommandPoolCreateInfo::default()
            .queue_family_index(self.family)
            .flags(vk::CommandPoolCreateFlags::TRANSIENT);
        // SAFETY: The graphics queue supports transfers, and this pool and
        // its only command buffer belong to this flight until retirement.
        let cmd = unsafe {
            self.pool = raw.create_command_pool(&pool, None)?;
            let allocation = vk::CommandBufferAllocateInfo::default()
                .command_pool(self.pool)
                .command_buffer_count(1);
            let cmd = raw.allocate_command_buffers(&allocation)?[0];
            let begin = vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            raw.begin_command_buffer(cmd, &begin)?;
            self.fence = raw.create_fence(&vk::FenceCreateInfo::default(), None)?;
            cmd
        };
        let source = vk::BufferMemoryBarrier::default()
            .buffer(self.buffer)
            .size(vk::WHOLE_SIZE);
        let acquire = source
            .src_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
            .dst_queue_family_index(self.family)
            .dst_access_mask(Access::TRANSFER_READ);
        let release = source
            .src_queue_family_index(self.family)
            .dst_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
            .src_access_mask(Access::TRANSFER_READ);
        let write = image
            .old_layout(ImageLayout::UNDEFINED)
            .new_layout(ImageLayout::TRANSFER_DST_OPTIMAL)
            .dst_access_mask(Access::TRANSFER_WRITE);
        // Match the exact layout pair on the display device's first acquire.
        let sample = image
            .old_layout(ImageLayout::TRANSFER_DST_OPTIMAL)
            .new_layout(ImageLayout::SHADER_READ_ONLY_OPTIMAL)
            .src_queue_family_index(self.family)
            .dst_queue_family_index(vk::QUEUE_FAMILY_EXTERNAL)
            .src_access_mask(Access::TRANSFER_WRITE);
        let copy = region(layout);
        // SAFETY: The read already acquired the producer. Only the checked
        // visible rows are read; the private image has exactly those texels.
        // Release the producer back to FOREIGN and the private snapshot
        // to EXTERNAL before the submission fence can signal.
        unsafe {
            raw.cmd_pipeline_barrier(
                cmd,
                Stage::ALL_COMMANDS,
                Stage::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[acquire],
                &[write],
            );
            raw.cmd_copy_buffer_to_image(
                cmd,
                self.buffer,
                image.image,
                ImageLayout::TRANSFER_DST_OPTIMAL,
                &[copy],
            );
            raw.cmd_pipeline_barrier(
                cmd,
                Stage::TRANSFER,
                Stage::ALL_COMMANDS,
                vk::DependencyFlags::empty(),
                &[],
                &[release],
                &[sample],
            );
            raw.end_command_buffer(cmd)?;
        }
        Ok(cmd)
    }

    fn complete(&self) -> Result<(), vk::Result> {
        // A blocking wait normally suffices. If host allocation fails, the
        // fence remains live: establish completion separately, never infer it
        // from the error or a dropped client. Bound persistent driver failure.
        let start = Instant::now();
        loop {
            // SAFETY: Only this worker accesses the submitted fence after
            // queue submission. It is never reset.
            let result = unsafe {
                self.device
                    .raw
                    .wait_for_fences(&[self.fence], true, u64::MAX)
            };
            match result {
                Ok(()) | Err(vk::Result::ERROR_DEVICE_LOST) => return result,
                Err(_) => {
                    // SAFETY: Same fence and ownership as the wait above.
                    match unsafe { self.device.raw.get_fence_status(self.fence) } {
                        Ok(true) => return Ok(()),
                        Err(error @ vk::Result::ERROR_DEVICE_LOST) => return Err(error),
                        _ if start.elapsed() >= Duration::from_secs(1) => return result,
                        _ => std::thread::sleep(Duration::from_millis(1)),
                    }
                }
            }
        }
    }
}

fn region(layout: Layout) -> vk::BufferImageCopy {
    let [width, height] = layout.size;
    // Vulkan pitches count texels, not bytes. A one-row layout can legally
    // have an unused stride exceeding Vulkan's signed row-size limit.
    let pitch = if height == 1 { 0 } else { layout.stride / 4 };
    vk::BufferImageCopy::default()
        .buffer_offset(u64::from(layout.offset))
        .buffer_row_length(pitch)
        .image_subresource(
            vk::ImageSubresourceLayers::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .layer_count(1),
        )
        .image_extent(vk::Extent3D {
            width,
            height,
            depth: 1,
        })
}

struct Worker {
    destination: Option<OwnedFd>,
    family: u32,
    copier: Copier,
    layout: Layout,
    bytes: u64,
    requirements: vk::MemoryRequirements,
    source: Source,
}

impl Worker {
    fn run(mut self) -> Result<(), Error> {
        // Teardown can cancel an unstarted import. Once running, the read
        // cannot retire until all accesses and driver cleanup are complete.
        if self
            .source
            .state
            .phase
            .compare_exchange(TRANSFER, REAPING, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Ok(());
        }
        if self.source.state.sealed.load(Ordering::Acquire)
            || self.copier.lost.load(Ordering::Acquire)
        {
            return Ok(());
        }
        match self
            .prepare()
            .and_then(|(commands, image, cmd)| self.copy(commands, image, cmd))
        {
            Ok(()) => Ok(()),
            Err(error) if error.is_device_lost() => {
                // Device loss is local to the copier. Never turn preparation
                // failure into loss of the presentation device, and never
                // retry a submitted read without proof that it finished.
                self.copier.lost.store(true, Ordering::Release);
                if self.source.state.abandoned.load(Ordering::Acquire) {
                    return Err(error);
                }
                Ok(())
            }
            Err(
                Error::UnsupportedFormat
                | Error::NoMemoryType
                | Error::Io(_)
                | Error::Busy
                | Error::Vulkan(
                    vk::Result::ERROR_INVALID_EXTERNAL_HANDLE
                    | vk::Result::ERROR_OUT_OF_DEVICE_MEMORY
                    | vk::Result::ERROR_OUT_OF_HOST_MEMORY,
                ),
            ) if !self.source.state.abandoned.load(Ordering::Acquire) => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn prepare(&mut self) -> Result<(Commands, Destination, vk::CommandBuffer), Error> {
        // SAFETY: Only transfer_native constructs Worker, pinning the
        // verified descriptor, its read, the device and the admitted bounds.
        let mut commands = unsafe {
            Commands::bind(
                self.copier.device.clone(),
                self.family,
                &self.copier.fd,
                self.source.fd.as_fd(),
                self.bytes,
            )?
        };
        let image = Destination::new(
            self.copier.device.clone(),
            self.layout,
            self.requirements,
            Some(self.destination.take().expect("one import per transfer")),
        )?;
        let cmd = commands.record(self.layout, image.handle)?;
        Ok((commands, image, cmd))
    }

    fn copy(
        &self,
        commands: Commands,
        image: Destination,
        cmd: vk::CommandBuffer,
    ) -> Result<(), Error> {
        let buffers = [cmd];
        let submit = vk::SubmitInfo::default().command_buffers(&buffers);
        let status = &self.source.state;
        let submitted = {
            // Only workers submit to this queue. Check cancellation *after*
            // obtaining it, so shutdown never queues behind a stalled bind.
            let queue = self.copier.queue.lock().unwrap();
            if status.sealed.swap(true, Ordering::AcqRel)
                || self.copier.lost.load(Ordering::Acquire)
            {
                return Ok(());
            }
            // SAFETY: Exclusive access to the copy queue. Its private pool,
            // source and destination outlive all GPU access via the fence.
            let submitted = unsafe {
                self.copier
                    .device
                    .raw
                    .queue_submit(*queue, &[submit], commands.fence)
            };
            if let Err(error) = submitted
                && error != vk::Result::ERROR_DEVICE_LOST
            {
                return Err(error.into());
            }
            submitted
        };
        // An unknown fence state must never destroy an in-flight allocation
        // or signal reuse to the producer. Device loss permits destruction
        // but is not proof of completion for release purposes.
        let flight = ManuallyDrop::new((commands, image));
        status.abandoned.store(true, Ordering::Release);
        if let Err(error) = flight.0.complete() {
            if error == vk::Result::ERROR_DEVICE_LOST {
                drop(ManuallyDrop::into_inner(flight));
            }
            return Err(error.into());
        }
        let (commands, image) = ManuallyDrop::into_inner(flight);
        submitted?;
        status.abandoned.store(false, Ordering::Release);
        drop((commands, image));
        status.copied.store(true, Ordering::Release);
        Ok(())
    }
}

type Admission<W> = Result<Option<(Transfer, W)>, Error>;

impl Renderer {
    /// Start a native-plane detach. Run the closure on a blocking worker and
    /// drive [`Transfer::wait`] locally. `None` means use
    /// [`Self::copy_dmabuf`].
    pub fn transfer_dmabuf(
        &self,
        plane: &ClientPlane,
        read: &Read,
    ) -> Admission<impl FnOnce() -> Result<(), Error> + Send + use<>> {
        let fd = read.dmabuf().ok_or(Error::InvalidDmaBuf)?;
        if !self.copies.origin.verified(plane, fd) {
            return Ok(None);
        }
        // SAFETY: This exact read's file is the one verified on this renderer,
        // independent of every layout claim made by the producer.
        unsafe { self.transfer_native(plane.layout(), read) }
    }

    // SAFETY: The acquired read must reference a DMA-BUF exported by this
    // physical device. No promise about client image metadata is required.
    unsafe fn transfer_native(
        &self,
        layout: Layout,
        read: &Read,
    ) -> Admission<impl FnOnce() -> Result<(), Error> + Send + use<>> {
        let fd = read.dmabuf().ok_or(Error::InvalidDmaBuf)?;
        let (imports, allocation, bytes) = self.admit(layout, LINEAR, fd)?;
        if !imports
            .support
            .detach
            .as_ref()
            .is_some_and(|support| support.supports(layout, bytes))
        {
            return Ok(None);
        }
        let Some(copier) = self
            .gpu
            .copier
            .as_ref()
            .filter(|c| !c.lost.load(Ordering::Acquire))
        else {
            return Ok(None);
        };
        let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(SHARED);
        let info = image_info(layout.size, layout.format.vk())
            .usage(USAGE)
            .push_next(&mut external);
        let query = vk::DeviceImageMemoryRequirements::default().create_info(&info);
        let mut requirements = vk::MemoryRequirements2::default();
        // SAFETY: Core 1.3 query for the supported image and its exact usage.
        // Only trusted compositor dimensions and formats are used here.
        unsafe {
            self.gpu
                .raw
                .get_device_image_memory_requirements(&query, &mut requirements)
        };
        let requirements = requirements.memory_requirements;
        let budget = requirements.size.max(bytes);
        if budget > MAX_BUFFER || (budget > bytes && self.copies.admit(allocation, budget).is_err())
        {
            return Ok(None);
        }
        // Allocate exactly as for a private upload, then export to the
        // worker. No worker ever calls the display VkDevice, and no rebinding
        // or cross-device import is required to start displaying the result.
        let export = || -> Result<_, Error> {
            let image = Destination::new(self.gpu.device.clone(), layout, requirements, None)?;
            let info = vk::MemoryGetFdInfoKHR::default()
                .memory(image.memory)
                .handle_type(SHARED);
            // SAFETY: This dedicated allocation is exportable as OPAQUE_FD.
            // Ownership of the new descriptor transfers on success.
            let fd = unsafe { OwnedFd::from_raw_fd(imports.fd.get_memory_fd(&info)?) };
            Ok((image.texture(&self.gpu)?, fd))
        };
        let (texture, destination) = match self.gpu.track(export()) {
            Ok(pair) => pair,
            Err(
                Error::NoMemoryType
                | Error::Busy
                | Error::Vulkan(
                    vk::Result::ERROR_TOO_MANY_OBJECTS
                    | vk::Result::ERROR_OUT_OF_DEVICE_MEMORY
                    | vk::Result::ERROR_OUT_OF_HOST_MEMORY
                    | vk::Result::ERROR_OUT_OF_POOL_MEMORY,
                ),
            ) => return Ok(None),
            Err(error) => return Err(error),
        };
        let source = self.retain_worker(read, allocation, budget)?;
        // A worker can outlive the join task. Its read retires independently.
        source.state.phase.store(TRANSFER, Ordering::Release);
        let transfer = Transfer {
            commit: read.commit(),
            state: source.state.clone(),
            texture: Some(texture),
        };
        let worker = Worker {
            destination: Some(destination),
            family: self.gpu.family,
            copier: copier.clone(),
            layout,
            bytes,
            requirements,
            source,
        };
        Ok(Some((transfer, move || worker.run())))
    }
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;
    use std::pin::pin;
    use std::sync::mpsc;
    use std::task::{Context, Poll, Waker};
    use std::thread;

    use super::*;
    use crate::dmabuf::roundtrip::export;
    use crate::lease::Lease;
    use crate::{Draw, Format, Plan, Target};

    fn renderer() -> Renderer {
        let driver = std::env::var("VK_DRIVER_FILES").expect("pin the Lavapipe ICD");
        assert!(driver.contains("lvp_icd") && !driver.contains(':'));
        let renderer = Renderer::new(None).unwrap();
        assert_ne!(
            renderer.gpu.raw.handle(),
            renderer.gpu.copier.as_ref().unwrap().device.raw.handle()
        );
        assert!(renderer.device_name().contains("llvmpipe"));
        renderer
    }

    fn acquire(fd: &OwnedFd, serial: u64, releases: &Rc<Cell<u32>>) -> Read {
        let id = Commit {
            epoch: 1,
            generation: 1,
            surface: 1,
            serial,
        };
        let count = releases.clone();
        let lease = Lease::implicit(id, fd.try_clone().unwrap(), move |commit, result| {
            result.unwrap();
            assert_eq!(commit, id);
            count.set(count.get() + 1);
        })
        .unwrap();
        lease.read(id).unwrap()
    }

    fn complete(
        transfer: Transfer,
        run: impl FnOnce() -> Result<(), Error> + Send + 'static,
    ) -> Option<Texture> {
        let mut worker = Some(thread::spawn(run));
        let mut task = pin!(transfer.wait(poll_fn(|_| {
            if worker.as_ref().unwrap().is_finished() {
                Poll::Ready(worker.take().unwrap().join().unwrap())
            } else {
                Poll::Pending
            }
        })));
        let limit = Instant::now() + Duration::from_secs(3);
        loop {
            if let Poll::Ready(result) = task.as_mut().poll(&mut Context::from_waker(Waker::noop()))
            {
                return result.unwrap();
            }
            assert!(Instant::now() < limit, "GPU timeout");
            thread::yield_now();
        }
    }

    #[test]
    fn a_single_visible_row_need_not_fit_the_unused_vulkan_pitch() {
        let layout = Layout {
            size: [2, 1],
            format: Format::Argb8888,
            stride: u32::MAX - 3,
            offset: 8,
        };
        layout.validate(16).unwrap();
        let copy = region(layout);
        assert_eq!(copy.buffer_row_length, 0);
        assert_eq!(
            copy.buffer_offset + u64::from(copy.image_extent.width) * 4,
            16
        );
    }

    #[test]
    #[ignore = "requires isolated Lavapipe with real DMA-BUF export"]
    fn gpu_snapshot_survives_release_rewrite_and_another_detach() {
        let mut renderer = renderer();
        let (fd, original) = export(&renderer).unwrap();
        // Two short rows at the tail of an allocation, first black, then white.
        let layout = Layout {
            size: [3, 2],
            offset: original.offset + 14 * original.stride + 4,
            ..original
        };
        let releases = Rc::new(Cell::new(0));
        let read = acquire(&fd, 1, &releases);
        let plane = renderer
            .register_dmabuf(layout, LINEAR, fd.try_clone().unwrap())
            .unwrap();
        // Merely registering a valid DMA-BUF is never proof of device origin.
        assert!(renderer.transfer_dmabuf(&plane, &read).unwrap().is_none());
        // SAFETY: The test itself exported this DMA-BUF on this very device.
        let (transfer, run) = unsafe { renderer.transfer_native(layout, &read) }
            .unwrap()
            .unwrap();
        let scanout = read.clone();
        drop(read);
        assert!(matches!(
            renderer.copy_dmabuf(original, LINEAR, &scanout),
            Err(Error::Busy)
        ));
        let texture = complete(transfer, run).unwrap();
        assert_eq!(renderer.retire_copies(), 0);
        assert!(texture.is_owned());
        assert_eq!(releases.get(), 0);
        drop(scanout);
        assert_eq!(releases.get(), 1);

        // Reuse the exact same allocation after release. The detached
        // texture must never read the new contents.
        let sync = |flags: u64| {
            let request = libc::_IOW::<u64>(b'b' as u32, 0);
            // SAFETY: A live DMA-BUF and one initialized dma_buf_sync.
            assert_eq!(unsafe { libc::ioctl(fd.as_raw_fd(), request, &flags) }, 0);
        };
        let map = memmap2::MmapOptions::new().map_raw(fd.as_raw_fd()).unwrap();
        sync(2);
        // SAFETY: The exporter is ours, the final read retired, and the
        // writable mapping covers precisely this allocation.
        unsafe { map.as_mut_ptr().write_bytes(0, map.len()) };
        sync(2 | 4);
        drop(map);
        let next = acquire(&fd, 2, &releases);
        // SAFETY: Still the same renderer's exported allocation.
        let (discarded, run) = unsafe { renderer.transfer_native(original, &next) }
            .unwrap()
            .unwrap();
        let worker = thread::spawn(run);
        await_claim(&discarded);
        drop((next, discarded));
        assert_eq!(releases.get(), 1);
        worker.join().unwrap().unwrap();
        assert_eq!(renderer.retire_copies(), 0);
        assert_eq!(releases.get(), 2);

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
                draws: &[Draw::new(&texture, [0, 0])],
                deadline: Instant::now(),
                cursor: None,
                readback: true,
            })
            .unwrap();
        assert!(frame.commits().is_empty());
        let limit = Instant::now() + Duration::from_secs(3);
        while !frame.is_ready().unwrap() {
            assert!(Instant::now() < limit, "GPU timeout");
            thread::yield_now();
        }
        let pixels = frame.pixels().unwrap().unwrap();
        for (i, pixel) in pixels.iter().enumerate() {
            let expected = if i < 3 { 0.0 } else { 2.03 };
            assert!(
                pixel[..3]
                    .iter()
                    .all(|v| (v.to_f32() - expected).abs() < 0.002)
            );
            assert_eq!(pixel[3].to_f32(), 1.0);
        }
    }

    fn await_claim(transfer: &Transfer) {
        let limit = Instant::now() + Duration::from_secs(3);
        while !transfer.state.sealed.load(Ordering::Acquire) {
            assert!(Instant::now() < limit, "submission timeout");
            thread::yield_now();
        }
    }

    #[test]
    #[ignore = "requires isolated Lavapipe with real DMA-BUF export"]
    fn orphaned_worker_releases_only_after_recovering_from_fence_query_failure() {
        // Fail the first wait and its status check. Hold the second wait
        // before entering the driver to observe an unconfirmed submission.
        struct Fault {
            wait: vk::PFN_vkWaitForFences,
            waiting: mpsc::Sender<()>,
            resume: mpsc::Receiver<()>,
            failed: bool,
        }
        thread_local! {
            static FAULT: std::cell::RefCell<Option<Fault>> = const { std::cell::RefCell::new(None) };
        }
        unsafe extern "system" fn wait(
            device: vk::Device,
            count: u32,
            fences: *const vk::Fence,
            all: vk::Bool32,
            timeout: u64,
        ) -> vk::Result {
            FAULT.with_borrow_mut(|fault| {
                let Some(fault) = fault else {
                    return vk::Result::ERROR_DEVICE_LOST;
                };
                if !fault.failed {
                    return vk::Result::ERROR_OUT_OF_HOST_MEMORY;
                }
                let _ = fault.waiting.send(());
                if fault.resume.recv_timeout(Duration::from_secs(3)).is_err() {
                    return vk::Result::ERROR_OUT_OF_HOST_MEMORY;
                }
                // SAFETY: Forward the unchanged call to the real driver.
                unsafe { (fault.wait)(device, count, fences, all, timeout) }
            })
        }
        unsafe extern "system" fn status(_: vk::Device, _: vk::Fence) -> vk::Result {
            FAULT.with_borrow_mut(|fault| {
                if let Some(fault) = fault {
                    fault.failed = true;
                }
            });
            vk::Result::ERROR_OUT_OF_HOST_MEMORY
        }

        let mut renderer = renderer();
        let (fd, layout) = export(&renderer).unwrap();
        let gpu = Rc::get_mut(&mut renderer.gpu).unwrap();
        let device = Arc::get_mut(&mut gpu.copier.as_mut().unwrap().device).unwrap();
        let raw = &device.raw;
        let mut dispatch = raw.fp_v1_0().clone();
        let forward = dispatch.wait_for_fences;
        dispatch.wait_for_fences = wait;
        dispatch.get_fence_status = status;
        device.raw = ash::Device::from_parts_1_3(
            raw.handle(),
            dispatch,
            raw.fp_v1_1().clone(),
            raw.fp_v1_2().clone(),
            raw.fp_v1_3().clone(),
        );
        let releases = Rc::new(Cell::new(0));
        let read = acquire(&fd, 1, &releases);
        // SAFETY: The test exported this allocation on this very device.
        let (ticket, run) = unsafe { renderer.transfer_native(layout, &read) }
            .unwrap()
            .unwrap();
        drop(read);
        let (waiting, blocked) = mpsc::channel();
        let (resume, gate) = mpsc::channel();
        let worker = thread::spawn(move || {
            FAULT.set(Some(Fault {
                wait: forward,
                waiting,
                resume: gate,
                failed: false,
            }));
            run()
        });
        await_claim(&ticket);
        drop(ticket);
        blocked.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(renderer.retire_copies(), 1);
        assert_eq!(releases.get(), 0);
        resume.send(()).unwrap();
        worker.join().unwrap().unwrap();
        assert_eq!(renderer.retire_copies(), 0);
        assert_eq!(releases.get(), 1);
    }

    #[test]
    #[ignore = "requires isolated Lavapipe with real DMA-BUF export"]
    fn shutdown_cancels_a_prepared_copy_before_the_queue_becomes_available() {
        let renderer = renderer();
        let (fd, layout) = export(&renderer).unwrap();
        let released = Rc::new(Cell::new(0));
        let read = acquire(&fd, 1, &released);
        let queue = renderer.gpu.copier.as_ref().unwrap().queue.clone();
        let guard = queue.lock().unwrap();
        // SAFETY: This exact file was exported by our own renderer.
        let (ticket, run) = unsafe { renderer.transfer_native(layout, &read) }
            .unwrap()
            .unwrap();
        drop(read);
        let worker = thread::spawn(run);
        let limit = Instant::now() + Duration::from_secs(3);
        while ticket.state.phase.load(Ordering::Acquire) == TRANSFER {
            assert!(Instant::now() < limit);
            thread::yield_now();
        }
        renderer.cancel_transfers();
        drop(guard);
        assert!(complete(ticket, move || worker.join().unwrap()).is_none());
        assert_eq!(renderer.retire_copies(), 0);
        assert_eq!(released.get(), 1);
    }

    #[test]
    #[ignore = "requires isolated Lavapipe with real DMA-BUF export"]
    fn loss_before_copy_submission_disables_only_the_import_device() {
        unsafe extern "system" fn lost(
            _: vk::Device,
            _: *const vk::BufferCreateInfo<'_>,
            _: *const vk::AllocationCallbacks<'_>,
            _: *mut vk::Buffer,
        ) -> vk::Result {
            vk::Result::ERROR_DEVICE_LOST
        }
        let mut renderer = renderer();
        let (fd, layout) = export(&renderer).unwrap();
        let gpu = Rc::get_mut(&mut renderer.gpu).unwrap();
        let device = Arc::get_mut(&mut gpu.copier.as_mut().unwrap().device).unwrap();
        let raw = &device.raw;
        let mut dispatch = raw.fp_v1_0().clone();
        dispatch.create_buffer = lost;
        device.raw = ash::Device::from_parts_1_3(
            raw.handle(),
            dispatch,
            raw.fp_v1_1().clone(),
            raw.fp_v1_2().clone(),
            raw.fp_v1_3().clone(),
        );
        let releases = Rc::new(Cell::new(0));
        let read = acquire(&fd, 1, &releases);
        // SAFETY: Both attempts use a plane exported by this renderer.
        let (ticket, run) = unsafe { renderer.transfer_native(layout, &read) }
            .unwrap()
            .unwrap();
        assert!(complete(ticket, run).is_none());
        assert_eq!(renderer.retire_copies(), 0);
        assert!(
            unsafe { renderer.transfer_native(layout, &read) }
                .unwrap()
                .is_none()
        );
        let copy = renderer.copy_dmabuf(layout, LINEAR, &read).unwrap();
        drop(read);
        let pixels = thread::spawn(move || copy.run()).join().unwrap().unwrap();
        let image = renderer.upload(pixels.layout(), pixels.bytes()).unwrap();
        assert_eq!(image.size(), layout.size);
        assert_eq!(renderer.retire_copies(), 0);
        assert_eq!(releases.get(), 1);
    }

    #[test]
    #[ignore = "requires isolated Lavapipe with real DMA-BUF export"]
    fn failed_queue_admission_leaves_the_acquired_read_available_for_fallback() {
        unsafe extern "system" fn rejected(
            _: vk::Queue,
            _: u32,
            _: *const vk::SubmitInfo<'_>,
            _: vk::Fence,
        ) -> vk::Result {
            vk::Result::ERROR_OUT_OF_DEVICE_MEMORY
        }

        let mut renderer = renderer();
        let (fd, layout) = export(&renderer).unwrap();
        let gpu = Rc::get_mut(&mut renderer.gpu).unwrap();
        let device = Arc::get_mut(&mut gpu.copier.as_mut().unwrap().device).unwrap();
        let raw = &device.raw;
        let mut dispatch = raw.fp_v1_0().clone();
        dispatch.queue_submit = rejected;
        device.raw = ash::Device::from_parts_1_3(
            raw.handle(),
            dispatch,
            raw.fp_v1_1().clone(),
            raw.fp_v1_2().clone(),
            raw.fp_v1_3().clone(),
        );
        let releases = Rc::new(Cell::new(0));
        let read = acquire(&fd, 1, &releases);
        // SAFETY: The renderer exported this exact plane before the fault.
        let (transfer, run) = unsafe { renderer.transfer_native(layout, &read) }
            .unwrap()
            .unwrap();
        assert!(complete(transfer, run).is_none());
        assert_eq!(renderer.retire_copies(), 0);
        let copy = renderer.copy_dmabuf(layout, LINEAR, &read).unwrap();
        drop(read);
        assert_eq!(releases.get(), 0);
        let pixels = thread::spawn(move || copy.run()).join().unwrap().unwrap();
        assert_eq!(&pixels.bytes()[15 * 64..], &[255; 64]);
        assert_eq!(renderer.retire_copies(), 0);
        assert_eq!(releases.get(), 1);
    }
}
