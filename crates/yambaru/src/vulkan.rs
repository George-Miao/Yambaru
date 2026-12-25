use std::ffi::CStr;

use ash::{Entry, Instance, ext, khr, vk};

use crate::{capability, pending};

pub(super) fn probe() -> Result<(), vk::Result> {
    let entry = Entry::linked();
    let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_1);
    let create = vk::InstanceCreateInfo::default().application_info(&app);
    // SAFETY: The linked loader outlives the instance and all inputs live
    // through the call.
    let instance = unsafe { entry.create_instance(&create, None)? };
    // SAFETY: The instance is live. We only query physical devices, never
    // create child objects.
    let devices = unsafe { instance.enumerate_physical_devices() };
    if let Ok(devices) = &devices {
        if devices.is_empty() {
            pending("vulkan.dmabuf_import+fences", "no Vulkan devices");
        }
        for &device in devices {
            if let Err(error) = inspect(&instance, device) {
                pending("vulkan.dmabuf_import+fences", error);
            }
        }
    }
    // SAFETY: All queries are finished, no child resources exist, and no custom
    // allocator was used.
    unsafe { instance.destroy_instance(None) };
    devices.map(|_| ())
}

fn inspect(instance: &Instance, device: vk::PhysicalDevice) -> Result<(), vk::Result> {
    // SAFETY: The handle came from this live instance's enumeration.
    let properties = unsafe { instance.get_physical_device_properties(device) };
    match properties.device_name_as_c_str() {
        Ok(name) => println!("vulkan.device={name:?}"),
        Err(error) => pending("vulkan.device", error),
    }
    if properties.api_version < vk::API_VERSION_1_1 {
        pending("vulkan.dmabuf_import+fences", "queries require Vulkan 1.1");
        return Ok(());
    }
    // SAFETY: The device belongs to the live instance.
    let extensions = unsafe { instance.enumerate_device_extension_properties(device)? };
    let has = |name: &CStr| {
        extensions
            .iter()
            .any(|ext| ext.extension_name_as_c_str() == Ok(name))
    };
    let import = [
        khr::external_memory_fd::NAME,
        ext::external_memory_dma_buf::NAME,
        ext::image_drm_format_modifier::NAME,
    ];
    let name = "vulkan.dmabuf_import.bgra8_sampled_drm_linear";
    if let Some(missing) = import.into_iter().find(|name| !has(name)) {
        println!("{name}=unsupported missing={missing:?} fallback=SHM");
    } else {
        match dmabuf(instance, device) {
            Ok(supported) => capability(name, supported, "try-other-modifiers-or-SHM"),
            Err(error) => pending(name, error),
        }
    }

    let mut fence = vk::ExternalFenceProperties::default();
    if has(khr::external_fence_fd::NAME) {
        let query = vk::PhysicalDeviceExternalFenceInfo::default()
            .handle_type(vk::ExternalFenceHandleTypeFlags::SYNC_FD);
        // SAFETY: The device supports core 1.1 and external fence FDs; the
        // output is writable.
        unsafe {
            instance.get_physical_device_external_fence_properties(device, &query, &mut fence)
        };
    }
    let features = fence.external_fence_features;
    capability(
        "vulkan.sync_fd_fence.import",
        features.contains(vk::ExternalFenceFeatureFlags::IMPORTABLE),
        "wait-before-submit",
    );
    capability(
        "vulkan.sync_fd_fence.export",
        features.contains(vk::ExternalFenceFeatureFlags::EXPORTABLE),
        "wait-before-commit",
    );
    Ok(())
}

// Test a concrete Wayland image layout, not just extension names. This is
// a capability query; successful import of a client's actual FD is S03.
fn dmabuf(instance: &Instance, device: vk::PhysicalDevice) -> Result<bool, vk::Result> {
    let mut dma = vk::PhysicalDeviceExternalImageFormatInfo::default()
        .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let mut linear = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT::default()
        .drm_format_modifier(0)
        .sharing_mode(vk::SharingMode::EXCLUSIVE);
    let query = vk::PhysicalDeviceImageFormatInfo2::default()
        .format(vk::Format::B8G8R8A8_UNORM)
        .ty(vk::ImageType::TYPE_2D)
        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
        .usage(vk::ImageUsageFlags::SAMPLED)
        .push_next(&mut dma)
        .push_next(&mut linear);
    let mut external = vk::ExternalImageFormatProperties::default();
    let mut properties = vk::ImageFormatProperties2::default().push_next(&mut external);
    // SAFETY: The GPU exposes both required extensions, and both pNext chains
    // live through the call.
    match unsafe {
        instance.get_physical_device_image_format_properties2(device, &query, &mut properties)
    } {
        Ok(()) => Ok(external
            .external_memory_properties
            .external_memory_features
            .contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE)),
        Err(vk::Result::ERROR_FORMAT_NOT_SUPPORTED) => Ok(false),
        Err(error) => Err(error),
    }
}
