mod client;
mod snapshot;

use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::CStr;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, BorrowedFd, IntoRawFd};

use ash::{ext, khr, vk};
pub(crate) use client::Copies;
pub use client::{CopyJob, Pixels};

use crate::device::{RGB, RGB10};
use crate::image::{Backing, Image, image_info};
use crate::lease::Read;
use crate::{Error, Format, Layout, Renderer, Texture};

pub(crate) const EXTENSIONS: [&CStr; 4] = [
    khr::external_memory_fd::NAME,
    ext::external_memory_dma_buf::NAME,
    ext::image_drm_format_modifier::NAME,
    ext::queue_family_foreign::NAME,
];
const DMA: vk::ExternalMemoryHandleTypeFlags = vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT;
const LINEAR: u64 = 0;

// Only explicit, single-plane linear RGB has a byte extent we can validate
// without vendor-specific compression metadata. Never assume implicit = linear.
fn supports_rgb(properties: &[vk::DrmFormatModifierPropertiesEXT]) -> bool {
    properties.iter().any(|p| {
        p.drm_format_modifier == LINEAR
            && p.drm_format_modifier_plane_count == 1
            && p.drm_format_modifier_tiling_features
                .contains(vk::FormatFeatureFlags::SAMPLED_IMAGE)
    })
}

pub(crate) fn probe(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
) -> Result<Option<Support>, Error> {
    let Some(rgb) = probe_format(instance, physical, RGB)? else {
        return Ok(None);
    };
    Ok(Some(Support {
        rgb,
        rgb10: probe_format(instance, physical, RGB10)?,
    }))
}

fn probe_format(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
    format: vk::Format,
) -> Result<Option<Plane>, Error> {
    let query = |list: &mut vk::DrmFormatModifierPropertiesListEXT<'_>| {
        let mut formats = vk::FormatProperties2::default().push_next(list);
        // SAFETY: EXT_image_drm_format_modifier is present. The first query
        // gets the count, the second fills a slice of that exact size.
        unsafe { instance.get_physical_device_format_properties2(physical, format, &mut formats) };
    };
    let mut list = vk::DrmFormatModifierPropertiesListEXT::default();
    query(&mut list);
    let mut modifiers = vec![
        vk::DrmFormatModifierPropertiesEXT::default();
        list.drm_format_modifier_count as usize
    ];
    query(
        &mut vk::DrmFormatModifierPropertiesListEXT::default()
            .drm_format_modifier_properties(&mut modifiers),
    );
    if !supports_rgb(&modifiers) {
        return Ok(None);
    }
    let mut external = vk::PhysicalDeviceExternalImageFormatInfo::default().handle_type(DMA);
    let mut modifier =
        vk::PhysicalDeviceImageDrmFormatModifierInfoEXT::default().drm_format_modifier(LINEAR);
    let info = vk::PhysicalDeviceImageFormatInfo2::default()
        .format(format)
        .ty(vk::ImageType::TYPE_2D)
        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
        .usage(vk::ImageUsageFlags::SAMPLED)
        .push_next(&mut external)
        .push_next(&mut modifier);
    let mut imports = vk::ExternalImageFormatProperties::default();
    let mut props = vk::ImageFormatProperties2::default().push_next(&mut imports);
    // SAFETY: Query the exact external handle, usage and modifier used at
    // import.
    match unsafe {
        instance.get_physical_device_image_format_properties2(physical, &info, &mut props)
    } {
        Err(vk::Result::ERROR_FORMAT_NOT_SUPPORTED) => return Ok(None),
        result => result?,
    }
    let max = props.image_format_properties.max_extent;
    let features = imports.external_memory_properties.external_memory_features;
    if !features.contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE) {
        return Ok(None);
    }
    Ok(Some(Plane {
        max,

        #[cfg(test)]
        exportable: features.contains(vk::ExternalMemoryFeatureFlags::EXPORTABLE),
    }))
}

pub(crate) struct Support {
    rgb: Plane,
    rgb10: Option<Plane>,
}

impl Support {
    fn get(&self, format: Format) -> Option<&Plane> {
        match format.vk() {
            RGB => Some(&self.rgb),
            _ => self.rgb10.as_ref(),
        }
    }
}

struct Plane {
    max: vk::Extent3D,

    #[cfg(test)]
    exportable: bool,
}

// A dup or a descriptor received over SCM_RIGHTS denotes the same kernel
// object. Unlike an fd number, this identity survives descriptor recycling.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Allocation(libc::dev_t, libc::ino_t);

pub(crate) struct Imports {
    fd: khr::external_memory_fd::Device,
    support: Support,
    live: RefCell<HashSet<Allocation>>,
}

impl Imports {
    pub fn new(instance: &ash::Instance, raw: &ash::Device, support: Support) -> Self {
        Self {
            fd: khr::external_memory_fd::Device::new(instance, raw),
            support,
            live: RefCell::new(HashSet::new()),
        }
    }

    pub fn remove(&self, allocation: Allocation) {
        self.live.borrow_mut().remove(&allocation);
    }
}

fn dmabuf_info(fd: BorrowedFd<'_>) -> Result<(Allocation, u64), Error> {
    const DMA_BUF_MAGIC: libc::c_long = 0x444d4142;
    let mut fs = MaybeUninit::uninit();
    let mut stat = MaybeUninit::uninit();
    // SAFETY: The descriptor is borrowed throughout. Both stat structures are
    // initialized on success; checking the kernel filesystem excludes memfds,
    // pipes and ordinary files before Vulkan sees the handle.
    unsafe {
        if libc::fstatfs(fd.as_raw_fd(), fs.as_mut_ptr()) != 0
            || libc::fstat(fd.as_raw_fd(), stat.as_mut_ptr()) != 0
        {
            return Err(std::io::Error::last_os_error().into());
        }
        if fs.assume_init().f_type != DMA_BUF_MAGIC {
            return Err(Error::InvalidDmaBuf);
        }
        let stat = stat.assume_init();
        let bytes = u64::try_from(stat.st_size).map_err(|_| Error::InvalidDmaBuf)?;
        Ok((Allocation(stat.st_dev, stat.st_ino), bytes))
    }
}

impl Renderer {
    /// Exact intersection with the producer's advertised DRM pairs. A pair
    /// still requires a valid layout and a compatible allocation at import.
    pub fn accepts(&self, format: Format, modifier: u64) -> bool {
        modifier == LINEAR
            && self.supports_shm(format)
            && self
                .gpu
                .imports
                .as_ref()
                .and_then(|i| i.support.get(format))
                .is_some()
    }

    fn plane(
        &self,
        layout: Layout,
        modifier: u64,
        fd: BorrowedFd<'_>,
    ) -> Result<(&Imports, Allocation, u64), Error> {
        let imports = self
            .gpu
            .imports
            .as_ref()
            .filter(|_| modifier == LINEAR)
            .ok_or(Error::UnsupportedModifier)?;
        let max = imports
            .support
            .get(layout.format)
            .ok_or(Error::UnsupportedModifier)?
            .max;
        let (allocation, bytes) = dmabuf_info(fd)?;
        layout.validate(bytes)?;
        if !layout.offset.is_multiple_of(4)
            || !layout.stride.is_multiple_of(4)
            || layout.size[0] > max.width
            || layout.size[1] > max.height
        {
            return Err(Error::InvalidLayout);
        }
        Ok((imports, allocation, bytes))
    }

    /// Import one explicit linear RGB plane from an acquired commit. The
    /// descriptor comes from that same read and remains owned by its lease.
    /// Drop the texture on supersession; the queue retains it through GPU use.
    /// Clone that texture for repeated draws. A second import of the same
    /// live allocation (even via a duplicate FD) returns [`Error::Busy`].
    ///
    /// # Safety
    /// The DMA-BUF must originate on this device with the indicated layout.
    /// Protocol assertions alone cannot prove this. Use [`Self::copy_dmabuf`]
    /// for untrusted clients.
    pub unsafe fn import(
        &self,
        layout: Layout,
        modifier: u64,
        read: Read,
    ) -> Result<Texture, Error> {
        self.gpu.alive()?;
        self.gpu.track(self.import_inner(layout, modifier, read))
    }

    fn import_inner(&self, layout: Layout, modifier: u64, read: Read) -> Result<Texture, Error> {
        let fd = read.dmabuf().ok_or(Error::InvalidDmaBuf)?;
        let gpu = &self.gpu;
        let (imports, allocation, bytes) = self.plane(layout, modifier, fd)?;
        if imports.live.borrow().contains(&allocation) || self.copies.contains(allocation) {
            return Err(Error::Busy);
        }
        let mut properties = vk::MemoryFdPropertiesKHR::default();
        // SAFETY: Verified DMA-BUF, compatible device per the import contract.
        unsafe {
            imports
                .fd
                .get_memory_fd_properties(DMA, fd.as_raw_fd(), &mut properties)?
        };
        let planes = [vk::SubresourceLayout::default()
            .offset(u64::from(layout.offset))
            .row_pitch(u64::from(layout.stride))];
        let mut explicit = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
            .drm_format_modifier(modifier)
            .plane_layouts(&planes);
        let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(DMA);
        let info = image_info(layout.size, layout.format.vk())
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .push_next(&mut explicit)
            .push_next(&mut external);
        let image = Image::create(gpu, &info, layout.format.opaque(), |image, req| {
            if req.size > bytes {
                return Err(Error::InvalidLayout);
            }
            let duplicate = fd.try_clone_to_owned()?;
            let mut import = vk::ImportMemoryFdInfoKHR::default()
                .handle_type(DMA)
                .fd(duplicate.as_raw_fd());
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
            let allocation = vk::MemoryAllocateInfo::default()
                .allocation_size(req.size)
                .push_next(&mut import)
                .push_next(&mut dedicated);
            let memory = gpu.allocate(
                allocation,
                req.memory_type_bits & properties.memory_type_bits,
                vk::MemoryPropertyFlags::empty(),
            )?;
            // vkAllocateMemory consumes the duplicate exactly on success. On
            // failure the owned duplicate is closed here, not the caller's FD.
            let _ = duplicate.into_raw_fd();
            Ok(memory)
        })?;
        let texture = Texture::new(
            image,
            layout.format,
            Backing::DmaBuf {
                allocation,
                read,
                released: std::cell::Cell::new(0),
            },
        )?;
        // No user callbacks or yield between validation and registration. One
        // live source per allocation bounds this set by the descriptor pool.
        imports.live.borrow_mut().insert(allocation);
        Ok(texture)
    }
}

#[cfg(test)]
mod roundtrip;
#[cfg(test)]
mod tests {
    use std::os::fd::AsFd;

    use super::*;

    #[test]
    fn sampled_and_linear_must_intersect_on_one_plane() {
        let linear =
            vk::DrmFormatModifierPropertiesEXT::default().drm_format_modifier_plane_count(1);
        let sampled =
            linear.drm_format_modifier_tiling_features(vk::FormatFeatureFlags::SAMPLED_IMAGE);
        assert!(!supports_rgb(&[
            linear,
            sampled.drm_format_modifier(1),
            sampled.drm_format_modifier_plane_count(2)
        ]));
        assert!(supports_rgb(&[sampled]));
    }

    #[test]
    fn incompatible_fd_is_neither_imported_nor_consumed() {
        let file = std::fs::File::open(".").unwrap();
        assert!(matches!(
            dmabuf_info(file.as_fd()),
            Err(Error::InvalidDmaBuf)
        ));
        assert!(file.metadata().unwrap().is_dir());
    }
}
