mod client;
mod scanout;
mod snapshot;

use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::CStr;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, BorrowedFd, IntoRawFd};

use ash::{ext, khr, vk};
pub(crate) use client::Copies;
pub use client::{ClientPlane, CopyJob, Pixels, Transfer};
pub use scanout::Scanout;
pub(crate) use scanout::Write;

use crate::device::{BYTES, RGB, RGB10};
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

// A mutable XR24 image has two compatible views, never two aliased images.
// The byte-copy shader writes unsigned B,G,R,X; the resolve writes UNORM RGBA.
const VIEWS: [vk::Format; 2] = [RGB, BYTES];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Usage {
    Sample,
    Display,
    DisplayAndCopy,
}

impl Usage {
    fn usage(self) -> vk::ImageUsageFlags {
        match self {
            Self::Sample => vk::ImageUsageFlags::SAMPLED,
            Self::Display | Self::DisplayAndCopy => vk::ImageUsageFlags::COLOR_ATTACHMENT,
        }
    }

    fn flags(self) -> vk::ImageCreateFlags {
        match self {
            Self::DisplayAndCopy => vk::ImageCreateFlags::MUTABLE_FORMAT,
            _ => vk::ImageCreateFlags::empty(),
        }
    }
}

// Only explicit, single-plane linear RGB has a byte extent we can validate
// without vendor-specific compression metadata. Never assume implicit = linear.
fn linear_features(properties: &[vk::DrmFormatModifierPropertiesEXT]) -> vk::FormatFeatureFlags {
    properties
        .iter()
        .find(|p| p.drm_format_modifier == LINEAR && p.drm_format_modifier_plane_count == 1)
        .map_or(vk::FormatFeatureFlags::empty(), |p| {
            p.drm_format_modifier_tiling_features
        })
}

fn features(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
    format: vk::Format,
) -> vk::FormatFeatureFlags {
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
    linear_features(&modifiers)
}

pub(crate) fn probe(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
    scanout: bool,
) -> Result<Option<Support>, Error> {
    let rgb = features(instance, physical, RGB);
    let rgb10 = features(instance, physical, RGB10);
    let sample = |format, flags: vk::FormatFeatureFlags| {
        if flags.contains(vk::FormatFeatureFlags::SAMPLED_IMAGE) {
            probe_format(instance, physical, format, Usage::Sample)
        } else {
            Ok(None)
        }
    };
    let render = |format, flags: vk::FormatFeatureFlags| {
        if scanout && flags.contains(vk::FormatFeatureFlags::COLOR_ATTACHMENT) {
            probe_format(instance, physical, format, Usage::Display)
        } else {
            Ok(None)
        }
    };
    let display = render(RGB, rgb)?;
    let hdr = render(RGB10, rgb10)?;
    let copy = if display.is_some()
        && features(instance, physical, BYTES).contains(vk::FormatFeatureFlags::COLOR_ATTACHMENT)
    {
        probe_format(instance, physical, RGB, Usage::DisplayAndCopy)?
    } else {
        None
    };
    let rgb = sample(RGB, rgb)?;
    let rgb10 = sample(RGB10, rgb10)?;
    if rgb.is_none() && rgb10.is_none() && display.is_none() && hdr.is_none() {
        return Ok(None);
    }
    Ok(Some(Support {
        rgb,
        rgb10,
        display,
        hdr,
        copy,
        detach: client::Detach::probe(instance, physical)?,
    }))
}

fn probe_format(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
    format: vk::Format,
    usage: Usage,
) -> Result<Option<Plane>, Error> {
    let mut external = vk::PhysicalDeviceExternalImageFormatInfo::default().handle_type(DMA);
    let mut modifier =
        vk::PhysicalDeviceImageDrmFormatModifierInfoEXT::default().drm_format_modifier(LINEAR);
    let mut views = vk::ImageFormatListCreateInfo::default().view_formats(&VIEWS);
    let mut info = vk::PhysicalDeviceImageFormatInfo2::default()
        .format(format)
        .ty(vk::ImageType::TYPE_2D)
        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
        .usage(usage.usage())
        .flags(usage.flags())
        .push_next(&mut external)
        .push_next(&mut modifier);
    if usage == Usage::DisplayAndCopy {
        info = info.push_next(&mut views);
    }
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
    let limits = props.image_format_properties;
    let memory = imports.external_memory_properties;
    if !memory
        .external_memory_features
        .contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE)
        || !memory.compatible_handle_types.contains(DMA)
        || !limits.sample_counts.contains(vk::SampleCountFlags::TYPE_1)
    {
        return Ok(None);
    }
    Ok(Some(Plane {
        max: limits.max_extent,
        max_bytes: limits.max_resource_size,

        #[cfg(test)]
        exportable: memory
            .external_memory_features
            .contains(vk::ExternalMemoryFeatureFlags::EXPORTABLE),
    }))
}

pub(crate) struct Support {
    rgb: Option<Plane>,
    rgb10: Option<Plane>,
    display: Option<Plane>,
    hdr: Option<Plane>,
    copy: Option<Plane>,
    pub(crate) detach: Option<client::Detach>,
}

impl Support {
    fn get(&self, format: Format) -> Option<&Plane> {
        match format.vk() {
            RGB => self.rgb.as_ref(),
            _ => self.rgb10.as_ref(),
        }
    }
}

struct Plane {
    max: vk::Extent3D,
    max_bytes: u64,

    #[cfg(test)]
    exportable: bool,
}

impl Plane {
    fn fits(&self, [width, height]: [u32; 2]) -> bool {
        width <= self.max.width && height <= self.max.height
    }

    fn validate(&self, layout: Layout, fd: BorrowedFd<'_>) -> Result<(Allocation, u64), Error> {
        let (allocation, bytes) = dmabuf_info(fd)?;
        layout.validate(bytes)?;
        if !layout.offset.is_multiple_of(4)
            || !layout.stride.is_multiple_of(4)
            || !self.fits(layout.size)
        {
            return Err(Error::InvalidLayout);
        }
        Ok((allocation, bytes))
    }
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
        let (allocation, bytes) = imports
            .support
            .get(layout.format)
            .ok_or(Error::UnsupportedModifier)?
            .validate(layout, fd)?;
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
        let imports = self
            .gpu
            .imports
            .as_ref()
            .filter(|_| modifier == LINEAR)
            .ok_or(Error::UnsupportedModifier)?;
        let plane = imports
            .support
            .get(layout.format)
            .ok_or(Error::UnsupportedModifier)?;
        let (image, allocation) = self.import_image(imports, plane, layout, fd, Usage::Sample)?;
        let texture = Texture::new(
            image,
            layout.format,
            Backing::DmaBuf {
                allocation,
                read,
                released: std::cell::Cell::new(0),
            },
        )?;
        // No user callbacks or yield between validation and registration.
        imports.live.borrow_mut().insert(allocation);
        Ok(texture)
    }

    fn import_image(
        &self,
        imports: &Imports,
        plane: &Plane,
        layout: Layout,
        fd: BorrowedFd<'_>,
        usage: Usage,
    ) -> Result<(Image, Allocation), Error> {
        let gpu = &self.gpu;
        let (allocation, bytes) = plane.validate(layout, fd)?;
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
            .drm_format_modifier(LINEAR)
            .plane_layouts(&planes);
        let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(DMA);
        let mut views = vk::ImageFormatListCreateInfo::default().view_formats(&VIEWS);
        let mut info = image_info(layout.size, layout.format.vk())
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .usage(usage.usage())
            .flags(usage.flags())
            .push_next(&mut explicit)
            .push_next(&mut external);
        if usage == Usage::DisplayAndCopy {
            info = info.push_next(&mut views);
        }
        // Attachment views must be identity mapped. Only sampled XRGB
        // textures substitute 1 for the unused alpha channel.
        let opaque = usage == Usage::Sample && layout.format.opaque();
        let image = Image::create(gpu, &info, opaque, |image, req| {
            if req.size > bytes || req.size > plane.max_bytes {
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
        Ok((image, allocation))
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
        let render =
            linear.drm_format_modifier_tiling_features(vk::FormatFeatureFlags::COLOR_ATTACHMENT);
        assert_eq!(
            linear_features(&[
                render,
                sampled.drm_format_modifier(1),
                sampled.drm_format_modifier_plane_count(2)
            ]),
            vk::FormatFeatureFlags::COLOR_ATTACHMENT
        );
        assert_eq!(
            linear_features(&[sampled]),
            vk::FormatFeatureFlags::SAMPLED_IMAGE
        );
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
