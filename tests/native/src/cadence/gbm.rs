use std::ffi::{c_int, c_void};
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::ptr::{self, NonNull};
use std::{fs, io, slice};

use rustix::fs::{AtFlags, CWD, FileType, Mode, OFlags, fstat, major, minor, open, statat};

pub(super) const XRGB8888: u32 = u32::from_le_bytes(*b"XR24");
const LINEAR: u64 = 0;
const GBM_BO_USE_RENDERING: u32 = 1 << 2;
const GBM_BO_TRANSFER_WRITE: u32 = 1 << 1;

// Match the renderer's limit on a single imported allocation.
const MAX_BYTES: u64 = 128 << 20;

pub(super) struct RenderNode<'a>(&'a Path);

impl<'a> RenderNode<'a> {
    pub fn new(path: &'a Path) -> io::Result<Self> {
        if !path
            .to_str()
            .and_then(|s| s.strip_prefix("/dev/dri/renderD"))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected /dev/dri/renderD<digits>",
            ));
        }
        Ok(Self(path))
    }

    pub fn open(self) -> io::Result<Device> {
        // DRM primary and render minors can share the dynamic range. Check
        // the kernel node name before opening and reject a hotplug race.
        let stat = statat(CWD, self.0, AtFlags::SYMLINK_NOFOLLOW)?;
        let dev = stat.st_rdev;
        if FileType::from_raw_mode(stat.st_mode) != FileType::CharacterDevice
            || major(dev) != 226
            || fs::read_link(format!("/sys/dev/char/226:{}", minor(dev)))?.file_name()
                != self.0.file_name()
        {
            return Err(io::Error::other("expected a DRM render node"));
        }
        let fd = open(
            self.0,
            OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(),
        )?;
        let actual = fstat(&fd)?;
        if actual.st_rdev != dev || actual.st_ino != stat.st_ino || actual.st_dev != stat.st_dev {
            return Err(io::Error::other("DRM render node changed"));
        }
        // SAFETY: The render FD stays open until after gbm_device_destroy.
        let raw = unsafe { gbm_create_device(fd.as_raw_fd()) };
        Ok(Device {
            raw: NonNull::new(raw).ok_or_else(|| io::Error::other("gbm_create_device failed"))?,
            _fd: fd,
        })
    }
}

pub(super) struct Device {
    raw: NonNull<c_void>,
    _fd: OwnedFd,
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: All objects borrowing this device are gone.
        unsafe { gbm_device_destroy(self.raw.as_ptr()) };
    }
}

pub(super) struct Plane {
    pub fd: OwnedFd,
    pub offset: u32,
    pub stride: u32,
}

impl Device {
    pub fn allocate(
        &self,
        width: u32,
        height: u32,
        mut paint: impl FnMut(u32, &mut [MaybeUninit<u8>]),
    ) -> io::Result<Plane> {
        if width == 0 || height == 0 || u64::from(width) * 4 > MAX_BYTES / u64::from(height) {
            return Err(io::Error::other("invalid DMA-BUF size"));
        }
        // SAFETY: The device is live and the modifier list has one entry.
        let raw = unsafe {
            gbm_bo_create_with_modifiers2(
                self.raw.as_ptr(),
                width,
                height,
                XRGB8888,
                &LINEAR,
                1,
                GBM_BO_USE_RENDERING,
            )
        };
        let object = Object {
            raw: NonNull::new(raw)
                .ok_or_else(|| io::Error::other("GBM LINEAR allocation failed"))?,
            _device: self,
        };
        // SAFETY: The object is live, and only queried for metadata.
        let supported = unsafe {
            gbm_bo_get_format(raw) == XRGB8888
                && gbm_bo_get_modifier(raw) == LINEAR
                && gbm_bo_get_plane_count(raw) == 1
        };
        if !supported {
            return Err(io::Error::other("expected one LINEAR XR24 plane"));
        }
        let row = width * 4;
        let mut pitch = 0;
        let mut cookie = ptr::null_mut();
        // SAFETY: Map the exact allocation once for exclusive CPU writes.
        // Both out parameters are writable and live through the call.
        let pixels = unsafe {
            gbm_bo_map(
                raw,
                0,
                0,
                width,
                height,
                GBM_BO_TRANSFER_WRITE,
                &mut pitch,
                &mut cookie,
            )
        };
        let pixels = NonNull::new(pixels.cast::<MaybeUninit<u8>>())
            .ok_or_else(|| io::Error::other("gbm_bo_map failed"))?;
        let mapping = Mapping {
            object: &object,
            cookie,
        };
        // The CPU mapping can have a different pitch from the exported plane.
        check_layout(row, height, 0, pitch, MAX_BYTES)?;
        for y in 0..height {
            // SAFETY: GBM mapped the whole rectangle. The checked span fits
            // isize, rows do not overlap, and padding is never exposed.
            let line = unsafe {
                slice::from_raw_parts_mut(pixels.as_ptr().add((y * pitch) as usize), row as usize)
            };
            paint(y, line);
        }
        drop(mapping);

        // SAFETY: Plane zero is valid and the object is no longer mapped.
        let (offset, stride, fd) = unsafe {
            (
                gbm_bo_get_offset(raw, 0),
                gbm_bo_get_stride_for_plane(raw, 0),
                gbm_bo_get_fd_for_plane(raw, 0),
            )
        };
        if fd < 0 {
            return Err(io::Error::other("GBM plane export failed"));
        }
        // SAFETY: GBM returns a new owned DMA-BUF FD. It retains the storage
        // independently of the GBM object, as does Wayland's duplicate.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let bytes = u64::try_from(fstat(&fd)?.st_size).map_err(io::Error::other)?;
        check_layout(row, height, offset, stride, bytes)?;
        Ok(Plane { fd, offset, stride })
    }
}

fn check_layout(row: u32, height: u32, offset: u32, stride: u32, bytes: u64) -> io::Result<()> {
    if stride < row
        || !stride.is_multiple_of(4)
        || !offset.is_multiple_of(4)
        || bytes > MAX_BYTES
        || u64::from(offset) + u64::from(stride) * u64::from(height - 1) + u64::from(row) > bytes
    {
        return Err(io::Error::other("invalid GBM plane layout"));
    }
    Ok(())
}

struct Object<'a> {
    raw: NonNull<c_void>,
    _device: &'a Device,
}

impl Drop for Object<'_> {
    fn drop(&mut self) {
        // SAFETY: This is the sole GBM owner and any mapping has ended.
        unsafe { gbm_bo_destroy(self.raw.as_ptr()) };
    }
}

struct Mapping<'a> {
    object: &'a Object<'a>,
    cookie: *mut c_void,
}

impl Drop for Mapping<'_> {
    fn drop(&mut self) {
        // SAFETY: The cookie belongs to this object's one successful map.
        unsafe { gbm_bo_unmap(self.object.raw.as_ptr(), self.cookie) };
    }
}

#[link(name = "gbm")]
unsafe extern "C" {
    fn gbm_create_device(fd: c_int) -> *mut c_void;
    fn gbm_device_destroy(device: *mut c_void);
    fn gbm_bo_create_with_modifiers2(
        device: *mut c_void,
        width: u32,
        height: u32,
        format: u32,
        modifiers: *const u64,
        count: u32,
        flags: u32,
    ) -> *mut c_void;
    fn gbm_bo_destroy(bo: *mut c_void);
    fn gbm_bo_get_format(bo: *mut c_void) -> u32;
    fn gbm_bo_get_modifier(bo: *mut c_void) -> u64;
    fn gbm_bo_get_plane_count(bo: *mut c_void) -> c_int;
    fn gbm_bo_get_stride_for_plane(bo: *mut c_void, plane: c_int) -> u32;
    fn gbm_bo_get_offset(bo: *mut c_void, plane: c_int) -> u32;
    fn gbm_bo_get_fd_for_plane(bo: *mut c_void, plane: c_int) -> c_int;
    fn gbm_bo_map(
        bo: *mut c_void,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        flags: u32,
        stride: *mut u32,
        map_data: *mut *mut c_void,
    ) -> *mut c_void;
    fn gbm_bo_unmap(bo: *mut c_void, map_data: *mut c_void);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_primary_nodes_and_normalized_aliases_before_open() {
        assert!(RenderNode::new(Path::new("/dev/dri/renderD197")).is_ok());
        for path in [
            "/dev/dri/card0",
            "/dev/dri/renderD",
            "/dev/dri/renderD+128",
            "/dev/dri/renderD１２８",
            "/dev/dri/renderD128/../card0",
            "/dev/dri//renderD128",
            "/dev/dri/renderD128/",
            "renderD128",
        ] {
            assert!(RenderNode::new(Path::new(path)).is_err(), "{path}");
        }
    }

    #[test]
    fn padded_plane_requires_the_last_pixel_but_not_trailing_padding() {
        assert!(check_layout(68, 3, 4, 80, 232).is_ok());
        assert!(check_layout(68, 3, 4, 80, 231).is_err());
        assert!(check_layout(68, 3, 4, 64, 232).is_err());
        assert!(check_layout(68, 3, 2, 80, 232).is_err());
        assert!(check_layout(68, 3, 4, u32::MAX - 3, 232).is_err());
    }
}
