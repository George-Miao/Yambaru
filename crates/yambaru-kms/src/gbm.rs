//! Allocate on a private render file. Neither GBM nor the caller ever owns
//! a GEM handle on the seat's master file.

use std::ffi::{c_int, c_uint, c_void};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::ptr::NonNull;

use drm::buffer::DrmFourcc;

const GBM_BO_USE_SCANOUT: u32 = 1;
const GBM_BO_USE_RENDERING: u32 = 1 << 2;
const LINEAR: u64 = 0;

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
        count: c_uint,
        flags: u32,
    ) -> *mut c_void;
    fn gbm_bo_get_modifier(bo: *mut c_void) -> u64;
    fn gbm_bo_get_plane_count(bo: *mut c_void) -> c_int;
    fn gbm_bo_get_stride_for_plane(bo: *mut c_void, plane: c_int) -> u32;
    fn gbm_bo_get_offset(bo: *mut c_void, plane: c_int) -> u32;
    fn gbm_bo_get_fd_for_plane(bo: *mut c_void, plane: c_int) -> c_int;
    fn gbm_bo_destroy(bo: *mut c_void);
}

pub(super) struct Allocator {
    device: NonNull<c_void>,
    _render: OwnedFd,
}

pub(super) struct Export {
    pub fd: OwnedFd,
    pub stride: u32,
    pub offset: u32,
}

impl Allocator {
    pub fn new(render: OwnedFd) -> Option<Self> {
        // SAFETY: GBM borrows the checked DRM render file until device destroy.
        let device = NonNull::new(unsafe { gbm_create_device(render.as_raw_fd()) })?;
        Some(Self {
            device,
            _render: render,
        })
    }

    pub fn allocate(&self, [width, height]: [u32; 2], format: DrmFourcc) -> Option<Export> {
        // SAFETY: The device and single modifier are live throughout creation.
        // GBM_BO_USE_LINEAR is for implicit allocation, not a modifier list.
        let bo = unsafe {
            gbm_bo_create_with_modifiers2(
                self.device.as_ptr(),
                width,
                height,
                format as u32,
                &LINEAR,
                1,
                GBM_BO_USE_SCANOUT | GBM_BO_USE_RENDERING,
            )
        };
        let bo = Buffer(NonNull::new(bo)?);
        let ptr = bo.0.as_ptr();
        // SAFETY: The local BO belongs to this live device. Check the plane
        // count before querying plane zero; never infer an implicit modifier.
        let (stride, offset, fd) = unsafe {
            if gbm_bo_get_modifier(ptr) != LINEAR || gbm_bo_get_plane_count(ptr) != 1 {
                return None;
            }
            (
                gbm_bo_get_stride_for_plane(ptr, 0),
                gbm_bo_get_offset(ptr, 0),
                gbm_bo_get_fd_for_plane(ptr, 0),
            )
        };
        if fd < 0 {
            return None;
        }
        // SAFETY: A successful export transfers a new DMA-BUF descriptor. Its
        // reference keeps the storage alive independently of the GBM wrapper.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        (stride >= width * 4 && stride.is_multiple_of(4) && offset.is_multiple_of(4))
            .then_some(Export { fd, stride, offset })
    }
}

impl Drop for Allocator {
    fn drop(&mut self) {
        // SAFETY: All BOs are local to allocate, and the render file is open.
        unsafe { gbm_device_destroy(self.device.as_ptr()) };
    }
}

struct Buffer(NonNull<c_void>);

impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: Once per successful creation, before dropping the device.
        unsafe { gbm_bo_destroy(self.0.as_ptr()) };
    }
}
