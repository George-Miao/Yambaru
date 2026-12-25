use std::{cell::Cell, ffi::CStr};

use ash::{Entry, ext, khr, vk};

use crate::{Error, dmabuf, pipeline::Pipeline};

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
pub(crate) const WORKING: vk::Format = vk::Format::R16G16B16A16_SFLOAT;
pub(crate) const SDR: vk::Format = vk::Format::B8G8R8A8_SRGB;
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
        // SAFETY: Gpu destroys its only device first, including on initialization failure.
        unsafe { self.0.destroy_instance(None) };
    }
}

pub(crate) struct Gpu {
    _instance: Instance,
    identity: Option<Identity>,
    pub raw: ash::Device,
    pub family: u32,
    pub queue: vk::Queue,
    pub pipeline: Pipeline,
    pub imports: Option<dmabuf::Imports>,
    pub export: Option<khr::external_semaphore_fd::Device>,
    pub ownership: vk::Semaphore,
    pub released: Cell<u64>,
    lost: Cell<bool>,
    pub timestamp_bits: u32,
    pub limits: vk::PhysicalDeviceLimits,
    pub name: String,
    memory: vk::PhysicalDeviceMemoryProperties,
    allocated: Cell<u32>,
}

impl Gpu {
    pub fn new(node: Option<DrmNode>) -> Result<Self, Error> {
        let instance = Instance::new()?;
        let vk = &instance.0;
        // SAFETY: Physical device handles remain valid for this instance's lifetime.
        for physical in unsafe { vk.enumerate_physical_devices()? } {
            // SAFETY: Queries use the enumerated device and local output storage.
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
            let (source, target, sdr, memory) = unsafe {
                vk.get_physical_device_features2(physical, &mut features);
                (
                    vk.get_physical_device_format_properties(physical, RGB)
                        .linear_tiling_features,
                    vk.get_physical_device_format_properties(physical, WORKING)
                        .optimal_tiling_features,
                    vk.get_physical_device_format_properties(physical, SDR)
                        .optimal_tiling_features,
                    vk.get_physical_device_memory_properties(physical),
                )
            };
            if dynamic.dynamic_rendering == 0
                || !source.contains(vk::FormatFeatureFlags::SAMPLED_IMAGE)
                || !target.contains(
                    vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND
                        | vk::FormatFeatureFlags::COLOR_ATTACHMENT
                        | vk::FormatFeatureFlags::SAMPLED_IMAGE
                        | vk::FormatFeatureFlags::TRANSFER_SRC,
                )
                || !sdr.contains(
                    vk::FormatFeatureFlags::COLOR_ATTACHMENT | vk::FormatFeatureFlags::TRANSFER_SRC,
                )
            {
                continue;
            }
            let mut names = Vec::new();
            let import = if timeline.timeline_semaphore != 0
                && dmabuf::EXTENSIONS.into_iter().all(supports)
            {
                dmabuf::probe(vk, physical)?
            } else {
                None
            };
            if import.is_some() {
                names.extend(dmabuf::EXTENSIONS.map(CStr::as_ptr));
            }
            let mut export = vk::ExternalSemaphoreProperties::default();
            let query = vk::PhysicalDeviceExternalSemaphoreInfo::default().handle_type(SYNC);
            // SAFETY: Core 1.1 query for the binary semaphore handle type.
            unsafe {
                vk.get_physical_device_external_semaphore_properties(physical, &query, &mut export)
            };
            // Lavapipe exports SYNC_FD by draining its device. Keep software
            // drivers on nonblocking fence polling even if export is advertised.
            let can_export = props.device_type != vk::PhysicalDeviceType::CPU
                && supports(khr::external_semaphore_fd::NAME)
                && export
                    .external_semaphore_features
                    .contains(vk::ExternalSemaphoreFeatureFlags::EXPORTABLE);
            if can_export {
                names.push(khr::external_semaphore_fd::NAME.as_ptr());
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
            // SAFETY: Only supported features, extensions and one advertised queue requested.
            let raw = unsafe { vk.create_device(physical, &info, None)? };
            // SAFETY: The requested queue is at index zero in this family.
            let queue = unsafe { raw.get_device_queue(family, 0) };
            let imports = import.map(|max| dmabuf::Imports::new(vk, &raw, max));
            let export = can_export.then(|| khr::external_semaphore_fd::Device::new(vk, &raw));
            let mut gpu = Self {
                _instance: instance,
                identity,
                raw,
                family,
                queue,
                pipeline: Pipeline::default(),
                imports,
                export,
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
                memory,
                allocated: Cell::new(0),
            };
            if gpu.imports.is_some() {
                let mut kind = vk::SemaphoreTypeCreateInfo::default()
                    .semaphore_type(vk::SemaphoreType::TIMELINE);
                let info = vk::SemaphoreCreateInfo::default().push_next(&mut kind);
                // SAFETY: DMA-BUF support requires the enabled timeline feature.
                gpu.ownership = unsafe { gpu.raw.create_semaphore(&info, None)? };
            }
            gpu.pipeline.init(&gpu.raw)?;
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

    pub fn allocate(
        &self,
        info: vk::MemoryAllocateInfo<'_>,
        bits: u32,
        flags: vk::MemoryPropertyFlags,
    ) -> Result<vk::DeviceMemory, Error> {
        let n = self.allocated.get();
        if n >= self.limits.max_memory_allocation_count {
            return Err(Error::Busy);
        }
        let index = (0..self.memory.memory_type_count)
            .find(|&i| {
                bits & (1 << i) != 0
                    && self.memory.memory_types[i as usize]
                        .property_flags
                        .contains(flags)
            })
            .ok_or(Error::NoMemoryType)?;
        // SAFETY: Size and type mask are from this resource's requirements; import
        // callers also intersect the FD memory mask and own the FD until success.
        let memory = unsafe {
            self.raw
                .allocate_memory(&info.memory_type_index(index), None)?
        };
        self.allocated.set(n + 1);
        Ok(memory)
    }

    pub fn free(&self, memory: vk::DeviceMemory) {
        if memory != vk::DeviceMemory::null() {
            // SAFETY: Only called by the owner after its image/buffer was destroyed.
            unsafe { self.raw.free_memory(memory, None) };
            self.allocated.set(self.allocated.get() - 1);
        }
    }
}

impl Drop for Gpu {
    fn drop(&mut self) {
        self.pipeline.destroy(&self.raw);
        // SAFETY: All GPU resources own this device through Rc and the queue was drained.
        unsafe {
            self.raw.destroy_semaphore(self.ownership, None);
            self.raw.destroy_device(None);
        }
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
