use std::cell::Cell;
use std::ffi::CStr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use ash::{Entry, ext, khr, vk};

use crate::image::HOST;
use crate::pipeline::Pipeline;
use crate::{Error, Format, dmabuf};

/// Major and minor of the requested DRM primary or render node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrmNode {
    pub major: u32,
    pub minor: u32,
}

impl DrmNode {
    fn matches(self, drm: &vk::PhysicalDeviceDrmPropertiesEXT<'_>) -> bool {
        let pair = (i64::from(self.major), i64::from(self.minor));
        (drm.has_primary != 0 && pair == (drm.primary_major, drm.primary_minor))
            || (drm.has_render != 0 && pair == (drm.render_major, drm.render_minor))
    }
}

pub(crate) const RGB: vk::Format = vk::Format::B8G8R8A8_UNORM;
pub(crate) const BYTES: vk::Format = vk::Format::R8G8B8A8_UINT;
pub(crate) const WORKING: vk::Format = vk::Format::R16G16B16A16_SFLOAT;
pub(crate) const RGB10: vk::Format = vk::Format::A2R10G10B10_UNORM_PACK32;
pub(crate) const SYNC: vk::ExternalSemaphoreHandleTypeFlags =
    vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD;

struct Instance(ash::Instance);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Identity {
    device: [u8; vk::UUID_SIZE],
    driver: [u8; vk::UUID_SIZE],
}

impl Instance {
    fn new() -> Result<Self, Error> {
        let entry = Entry::linked();
        let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_3);
        let info = vk::InstanceCreateInfo::default().application_info(&app);
        // SAFETY: The statically linked loader outlives the instance. No WSI.
        Ok(Self(unsafe { entry.create_instance(&info, None)? }))
    }

    fn identity(
        &self,
        physical: vk::PhysicalDevice,
        extensions: &[vk::ExtensionProperties],
        node: DrmNode,
    ) -> Option<Identity> {
        if !extensions
            .iter()
            .any(|e| e.extension_name_as_c_str() == Ok(ext::physical_device_drm::NAME))
        {
            return None;
        }
        let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default();
        let mut id = vk::PhysicalDeviceIDProperties::default();
        let mut props = vk::PhysicalDeviceProperties2::default()
            .push_next(&mut drm)
            .push_next(&mut id);
        // SAFETY: Enumerated by this instance; EXT_physical_device_drm is
        // advertised and the UUID query is core since Vulkan 1.1.
        unsafe { self.0.get_physical_device_properties2(physical, &mut props) };
        if props.properties.device_type == vk::PhysicalDeviceType::CPU || !node.matches(&drm) {
            return None;
        }
        Some(Identity {
            device: id.device_uuid,
            driver: id.driver_uuid,
        })
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: Device destroys the logical device first, including on
        // initialization failure.
        unsafe { self.0.destroy_instance(None) };
    }
}

// Neither linear sampling nor external-memory support follows from support
// for rendering into an optimally tiled image of the same format.
#[derive(Clone, Copy)]
pub(crate) struct Extents {
    pub rgb: vk::Extent3D,
    pub rgb10: Option<vk::Extent3D>,
    pub bytes: Option<vk::Extent3D>,
}

impl Extents {
    fn query(
        instance: &ash::Instance,
        physical: vk::PhysicalDevice,
        tiling: vk::ImageTiling,
        usage: vk::ImageUsageFlags,
    ) -> Result<Option<Self>, Error> {
        let max = |format| {
            // SAFETY: Core format query on an enumerated physical device.
            match unsafe {
                instance.get_physical_device_image_format_properties(
                    physical,
                    format,
                    vk::ImageType::TYPE_2D,
                    tiling,
                    usage,
                    vk::ImageCreateFlags::empty(),
                )
            } {
                Err(vk::Result::ERROR_FORMAT_NOT_SUPPORTED) => Ok(None),
                result => result.map(|props| Some(props.max_extent)),
            }
        };
        let Some(rgb) = max(RGB)? else {
            return Ok(None);
        };
        Ok(Some(Self {
            rgb,
            rgb10: max(RGB10)?,
            bytes: if usage.contains(vk::ImageUsageFlags::COLOR_ATTACHMENT) {
                max(BYTES)?
            } else {
                None
            },
        }))
    }

    pub fn get(self, format: Format) -> Option<vk::Extent3D> {
        match format.vk() {
            RGB => Some(self.rgb),
            _ => self.rgb10,
        }
    }

    pub fn check(self, format: Format, [w, h]: [u32; 2]) -> Result<(), Error> {
        let max = self.get(format).ok_or(Error::UnsupportedFormat)?;
        if w > max.width || h > max.height {
            return Err(Error::InvalidLayout);
        }
        Ok(())
    }
}

// Two retired uploads can keep a changing client and a small overlay warm.
// Do not retain unusually large client allocations between commits.
const MAX_SPARE_SIZE: u64 = 32 << 20;

pub(crate) struct Mapped {
    pub memory: vk::DeviceMemory,
    pub base: *mut u8,
    size: u64,
    types: u32,
}

// ANV can hold its per-device VM bind lock across a blocking Xe import.
// Never make the session's queue share that lock with a client import.
#[derive(Clone)]
pub(crate) struct Copier {
    pub lost: Arc<AtomicBool>,
    pub device: Arc<Device>,
    pub queue: Arc<Mutex<vk::Queue>>,
    pub fd: khr::external_memory_fd::Device,
}

// A timed-out importer can outlive the session. The last owner releases
// the logical device before dropping its reference to the Vulkan instance.
pub(crate) struct Device {
    _instance: Arc<Instance>,
    pub raw: ash::Device,
    memory: vk::PhysicalDeviceMemoryProperties,
    limit: u32,
    allocated: AtomicU32,
}

pub(crate) struct Gpu {
    pub device: Arc<Device>,
    identity: Option<Identity>,
    pub raw: ash::Device,
    pub family: u32,
    pub queue: vk::Queue,
    pub pipeline: Pipeline,
    pub upload: Extents,
    pub output: Extents,
    pub imports: Option<dmabuf::Imports>,
    pub copier: Option<Copier>,
    pub export: Option<khr::external_semaphore_fd::Device>,
    #[cfg(test)]
    pub fail_export: Cell<bool>,
    pub ownership: vk::Semaphore,
    pub released: Cell<u64>,
    lost: Cell<bool>,
    pub timestamp_bits: u32,
    pub limits: vk::PhysicalDeviceLimits,
    pub name: String,
    spares: [Cell<Option<Mapped>>; 2],
}

impl Gpu {
    pub fn new(node: Option<DrmNode>, allow_blocking_export: bool) -> Result<Self, Error> {
        let instance = Arc::new(Instance::new()?);
        let vk = &instance.0;
        // SAFETY: Physical device handles remain valid for this instance's
        // lifetime.
        for physical in unsafe { vk.enumerate_physical_devices()? } {
            // SAFETY: Queries use the enumerated device and local output
            // storage.
            let (props, families, extensions) = unsafe {
                (
                    vk.get_physical_device_properties(physical),
                    vk.get_physical_device_queue_family_properties(physical),
                    vk.enumerate_device_extension_properties(physical)?,
                )
            };
            let supports = |name: &CStr| {
                extensions
                    .iter()
                    .any(|e| e.extension_name_as_c_str() == Ok(name))
            };
            if props.api_version < vk::API_VERSION_1_3 {
                continue;
            }
            let identity = if let Some(node) = node {
                let Some(id) = instance.identity(physical, &extensions, node) else {
                    continue;
                };
                Some(id)
            } else {
                None
            };
            let Some(index) = families
                .iter()
                .position(|q| q.queue_flags.contains(vk::QueueFlags::GRAPHICS))
            else {
                continue;
            };
            let mut dynamic = vk::PhysicalDeviceDynamicRenderingFeatures::default();
            let mut timeline = vk::PhysicalDeviceTimelineSemaphoreFeatures::default();
            let mut features = vk::PhysicalDeviceFeatures2::default()
                .push_next(&mut dynamic)
                .push_next(&mut timeline);
            // SAFETY: The device supports core 1.3 feature and format queries.
            let (target, memory) = unsafe {
                vk.get_physical_device_features2(physical, &mut features);
                (
                    vk.get_physical_device_format_properties(physical, WORKING)
                        .optimal_tiling_features,
                    vk.get_physical_device_memory_properties(physical),
                )
            };
            if dynamic.dynamic_rendering == 0
                || !target.contains(
                    vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND
                        | vk::FormatFeatureFlags::COLOR_ATTACHMENT
                        | vk::FormatFeatureFlags::SAMPLED_IMAGE
                        | vk::FormatFeatureFlags::TRANSFER_SRC,
                )
            {
                continue;
            }
            let Some(upload) = Extents::query(
                vk,
                physical,
                vk::ImageTiling::LINEAR,
                vk::ImageUsageFlags::SAMPLED,
            )?
            else {
                continue;
            };
            let Some(output) = Extents::query(
                vk,
                physical,
                vk::ImageTiling::OPTIMAL,
                vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC,
            )?
            else {
                continue;
            };
            let mut names = Vec::new();
            let mut export = vk::ExternalSemaphoreProperties::default();
            let query = vk::PhysicalDeviceExternalSemaphoreInfo::default().handle_type(SYNC);
            // SAFETY: Core 1.1 query for the binary semaphore handle type.
            unsafe {
                vk.get_physical_device_external_semaphore_properties(physical, &query, &mut export)
            };
            // Lavapipe drains its device to export a sync file. Only the
            // isolated external-image test may opt into that blocking path.
            let can_export = (props.device_type != vk::PhysicalDeviceType::CPU
                || (cfg!(test) && allow_blocking_export))
                && supports(khr::external_semaphore_fd::NAME)
                && export.compatible_handle_types.contains(SYNC)
                && export
                    .external_semaphore_features
                    .contains(vk::ExternalSemaphoreFeatureFlags::EXPORTABLE);
            if can_export {
                names.push(khr::external_semaphore_fd::NAME.as_ptr());
            }
            let import = if timeline.timeline_semaphore != 0
                && dmabuf::EXTENSIONS.into_iter().all(supports)
            {
                dmabuf::probe(vk, physical, can_export)?
            } else {
                None
            };
            if import.is_some() {
                names.extend(dmabuf::EXTENSIONS.map(CStr::as_ptr));
            }
            let family = index as u32;
            let queues = [vk::DeviceQueueCreateInfo::default()
                .queue_family_index(family)
                .queue_priorities(&[1.0])];
            let mut timeline = vk::PhysicalDeviceTimelineSemaphoreFeatures::default()
                .timeline_semaphore(import.is_some());
            let info = vk::DeviceCreateInfo::default()
                .queue_create_infos(&queues)
                .enabled_extension_names(&names)
                .push_next(&mut dynamic)
                .push_next(&mut timeline);
            // SAFETY: Only supported features, extensions and one advertised
            // queue requested.
            let raw = unsafe { vk.create_device(physical, &info, None)? };
            // SAFETY: The requested queue is at index zero in this family.
            let queue = unsafe { raw.get_device_queue(family, 0) };
            let device = |raw| {
                Arc::new(Device {
                    _instance: instance.clone(),
                    raw,
                    memory,
                    limit: props.limits.max_memory_allocation_count,
                    allocated: AtomicU32::new(0),
                })
            };
            let copier = if import.as_ref().is_some_and(|s| s.detach.is_some()) {
                // The same physical device and feature set allow a private
                // optimal image to cross devices via OPAQUE_FD. A driver
                // refusing the extra device leaves CPU detachment available.
                // SAFETY: Exactly the supported device create info above.
                match unsafe { vk.create_device(physical, &info, None) } {
                    Ok(copy) => Some(Copier {
                        lost: Arc::default(),
                        // SAFETY: The same queue family and index are enabled.
                        queue: Arc::new(Mutex::new(unsafe { copy.get_device_queue(family, 0) })),
                        fd: khr::external_memory_fd::Device::new(vk, &copy),
                        device: device(copy),
                    }),
                    Err(vk::Result::ERROR_DEVICE_LOST) => {
                        // SAFETY: No object or submission was created on raw.
                        unsafe { raw.destroy_device(None) };
                        return Err(vk::Result::ERROR_DEVICE_LOST.into());
                    }
                    Err(_) => None,
                }
            } else {
                None
            };
            let imports = import.map(|max| dmabuf::Imports::new(vk, &raw, max));
            let export = can_export.then(|| khr::external_semaphore_fd::Device::new(vk, &raw));
            let mut gpu = Self {
                device: device(raw.clone()),
                copier,
                identity,
                raw,
                family,
                queue,
                pipeline: Pipeline::default(),
                upload,
                output,
                imports,
                export,
                #[cfg(test)]
                fail_export: Cell::new(false),
                ownership: vk::Semaphore::null(),
                released: Cell::new(0),
                lost: Cell::new(false),
                timestamp_bits: families[index].timestamp_valid_bits,
                limits: props.limits,
                name: props
                    .device_name_as_c_str()
                    .expect("Vulkan device names are terminated")
                    .to_string_lossy()
                    .into_owned(),
                spares: Default::default(),
            };
            if gpu.imports.is_some() {
                let mut kind = vk::SemaphoreTypeCreateInfo::default()
                    .semaphore_type(vk::SemaphoreType::TIMELINE);
                let info = vk::SemaphoreCreateInfo::default().push_next(&mut kind);
                // SAFETY: DMA-BUF support requires the enabled timeline
                // feature.
                gpu.ownership = unsafe { gpu.raw.create_semaphore(&info, None)? };
            }
            gpu.pipeline.init(&gpu.raw, output)?;
            return Ok(gpu);
        }
        Err(Error::NoDevice)
    }

    pub fn matches_node(&self, node: DrmNode) -> Result<bool, Error> {
        self.alive()?;
        let Some(expected) = self.identity else {
            return Ok(false);
        };
        // A Vulkan instance can cache the physical device list. Re-enumerate
        // independently rather than trusting DRM numbers reused after unplug.
        let instance = Instance::new()?;
        // SAFETY: Handles are local to this fresh instance and never escape.
        for physical in unsafe { instance.0.enumerate_physical_devices()? } {
            // SAFETY: This physical device was enumerated by the same instance.
            let extensions = unsafe { instance.0.enumerate_device_extension_properties(physical)? };
            if instance.identity(physical, &extensions, node) == Some(expected) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn alive(&self) -> Result<(), Error> {
        if self.lost.get() {
            return Err(vk::Result::ERROR_DEVICE_LOST.into());
        }
        Ok(())
    }

    pub fn track<T>(&self, result: Result<T, Error>) -> Result<T, Error> {
        if matches!(result, Err(Error::Vulkan(vk::Result::ERROR_DEVICE_LOST))) {
            self.lost.set(true);
        }
        result
    }

    pub fn check_size(&self, size: [u32; 2]) -> Result<(), Error> {
        let l = &self.limits;
        let max = l
            .max_image_dimension2_d
            .min(l.max_framebuffer_width)
            .min(l.max_framebuffer_height);
        if size.contains(&0)
            || size[0] > max
            || size[1] > max
            || size[0] > l.max_viewport_dimensions[0]
            || size[1] > l.max_viewport_dimensions[1]
        {
            return Err(Error::InvalidLayout);
        }
        Ok(())
    }

    pub fn map_upload(&self, req: vk::MemoryRequirements) -> Result<Mapped, Error> {
        for slot in &self.spares {
            let Some(map) = slot.take() else { continue };
            // Only private, non-dedicated HOST allocations enter this cache.
            // Identical type masks admit the original type; offset zero meets
            // any alignment. The previous image has already been destroyed.
            if map.size == req.size && map.types == req.memory_type_bits {
                return Ok(map);
            }
            slot.set(Some(map));
        }
        let memory = self.allocate(
            vk::MemoryAllocateInfo::default().allocation_size(req.size),
            req.memory_type_bits,
            HOST,
        )?;
        // SAFETY: This entire host-visible, coherent allocation is new and
        // unmapped. Freeing it also releases the mapping.
        match unsafe { self.map(memory) } {
            Ok(base) => Ok(Mapped {
                memory,
                base,
                size: req.size,
                types: req.memory_type_bits,
            }),
            Err(error) => {
                self.free(memory);
                Err(error)
            }
        }
    }

    /// # Safety
    /// `memory` is an unmapped, host-visible allocation on this device.
    pub unsafe fn map(&self, memory: vk::DeviceMemory) -> Result<*mut u8, Error> {
        // SAFETY: The caller owns the new allocation. Failed attempts leave it
        // unmapped. Freeing the allocation also releases the whole mapping.
        let base = self.with_reclaim(|| unsafe {
            self.raw
                .map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())
        })?;
        Ok(base.cast())
    }

    // Idle uploads must not crowd out live resources. A device allocation
    // can succeed even when there's insufficient host address space to map it.
    fn with_reclaim<T>(&self, op: impl Fn() -> Result<T, vk::Result>) -> Result<T, vk::Result> {
        match op() {
            Err(
                vk::Result::ERROR_OUT_OF_DEVICE_MEMORY
                | vk::Result::ERROR_OUT_OF_HOST_MEMORY
                | vk::Result::ERROR_MEMORY_MAP_FAILED,
            ) if self.free_spares() => op(),
            result => result,
        }
    }

    pub fn recycle(&self, mut map: Mapped) {
        if map.size <= MAX_SPARE_SIZE && !self.lost.get() {
            for slot in &self.spares {
                let Some(old) = slot.replace(Some(map)) else {
                    return;
                };
                map = old;
            }
        }
        self.free(map.memory);
    }

    fn free_spares(&self) -> bool {
        let mut freed = false;
        for slot in &self.spares {
            if let Some(map) = slot.take() {
                self.free(map.memory);
                freed = true;
            }
        }
        freed
    }

    pub fn allocate(
        &self,
        info: vk::MemoryAllocateInfo<'_>,
        bits: u32,
        flags: vk::MemoryPropertyFlags,
    ) -> Result<vk::DeviceMemory, Error> {
        self.device.reserve().or_else(|error| {
            if self.free_spares() {
                self.device.reserve()
            } else {
                Err(error)
            }
        })?;
        self.device.allocate_reserved(info, bits, flags, |info| {
            self.with_reclaim(|| {
                // SAFETY: The validated allocation and any import descriptor
                // remain live until an allocation succeeds.
                unsafe { self.raw.allocate_memory(info, None) }
            })
        })
    }

    pub fn free(&self, memory: vk::DeviceMemory) {
        self.device.free(memory);
    }
}

impl Device {
    fn reserve(&self) -> Result<(), Error> {
        // This is a count only. Access to resources is synchronized separately.
        self.allocated
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                (n < self.limit).then(|| n + 1)
            })
            .map(|_| ())
            .map_err(|_| Error::Busy)
    }

    pub fn allocate(
        &self,
        info: vk::MemoryAllocateInfo<'_>,
        bits: u32,
        flags: vk::MemoryPropertyFlags,
    ) -> Result<vk::DeviceMemory, Error> {
        self.reserve()?;
        self.allocate_reserved(info, bits, flags, |info| {
            // SAFETY: Worker-owned resources and import descriptors. A failed
            // allocation never consumes the FD.
            unsafe { self.raw.allocate_memory(info, None) }
        })
    }

    fn allocate_reserved(
        &self,
        info: vk::MemoryAllocateInfo<'_>,
        bits: u32,
        flags: vk::MemoryPropertyFlags,
        allocate: impl FnOnce(&vk::MemoryAllocateInfo<'_>) -> Result<vk::DeviceMemory, vk::Result>,
    ) -> Result<vk::DeviceMemory, Error> {
        let result = (0..self.memory.memory_type_count)
            .find(|&i| {
                bits & (1 << i) != 0
                    && self.memory.memory_types[i as usize]
                        .property_flags
                        .contains(flags)
            })
            .ok_or(Error::NoMemoryType)
            .and_then(|index| allocate(&info.memory_type_index(index)).map_err(Error::from));
        if result.is_err() {
            self.allocated.fetch_sub(1, Ordering::Relaxed);
        }
        result
    }

    pub fn free(&self, memory: vk::DeviceMemory) {
        if memory != vk::DeviceMemory::null() {
            // SAFETY: Only called by the owner after its image/buffer was
            // destroyed.
            unsafe { self.raw.free_memory(memory, None) };
            self.allocated.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        self.free_spares();
        self.pipeline.destroy(&self.raw);
        // SAFETY: Only session-owned submissions use this semaphore.
        unsafe { self.raw.destroy_semaphore(self.ownership, None) };
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: The queue owner and every worker have released their last
        // resource. A flight of unknown status retains its device instead.
        unsafe { self.raw.destroy_device(None) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn match_only_present_drm_nodes() {
        let mut drm = vk::PhysicalDeviceDrmPropertiesEXT {
            has_render: vk::TRUE,
            render_major: 226,
            render_minor: 128,
            ..Default::default()
        };
        assert!(
            DrmNode {
                major: 226,
                minor: 128
            }
            .matches(&drm)
        );
        assert!(
            !DrmNode {
                major: 227,
                minor: 128
            }
            .matches(&drm)
        );
        assert!(!DrmNode { major: 0, minor: 0 }.matches(&drm));
        drm.has_primary = vk::TRUE;
        drm.primary_major = 226;
        assert!(
            DrmNode {
                major: 226,
                minor: 0
            }
            .matches(&drm)
        );
    }
}
