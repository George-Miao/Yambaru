//! A PRIME import alone does not identify its exporter. Xe gives a native
//! GEM object one device-wide mmap offset for its lifetime. Importing a
//! foreign DMA-BUF creates a *new* scatter/gather object per DRM file.

use std::fs::{File, OpenOptions};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::sync::{Arc, OnceLock, Weak};

use drm_ffi::gem;
use rustix::fs::{FileType, fstat, major, minor};

use crate::dmabuf::LINEAR;
use crate::lease::Read;
use crate::{DrmNode, Error, Layout, Renderer};

/// One accepted plane. Cache only its provenance, never an import, pixels,
/// an acquire result or a read. The descriptor pins the exact file tested.
pub struct ClientPlane {
    fd: OwnedFd,
    layout: Layout,
    verified: OnceLock<Weak<()>>,
}

impl AsFd for ClientPlane {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

impl ClientPlane {
    pub fn layout(&self) -> Layout {
        self.layout
    }
}

// A renderer never changes physical device. A matching node can be withdrawn
// and rebound, but a proof is not portable to a different renderer.
#[derive(Default)]
pub(super) struct Origin {
    key: Arc<()>,
    active: Option<Arc<Xe>>,
}

impl Origin {
    pub(super) fn verified(&self, plane: &ClientPlane, fd: BorrowedFd<'_>) -> bool {
        self.active.is_some()
            && plane
                .verified
                .get()
                .is_some_and(|key| key.ptr_eq(&Arc::downgrade(&self.key)))
            && same_file(plane.as_fd(), fd) == Some(true)
    }
}

// F_DUPFD_QUERY compares open file descriptions. Inodes are enough for
// conservative Busy detection, not authority to import another descriptor.
fn same_file(left: BorrowedFd<'_>, right: BorrowedFd<'_>) -> Option<bool> {
    const F_DUPFD_QUERY: libc::c_int = 1027;
    // SAFETY: Neither descriptor can be closed or replaced during the call.
    match unsafe { libc::fcntl(left.as_raw_fd(), F_DUPFD_QUERY, right.as_raw_fd()) } {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

struct Xe([File; 2]);

impl Xe {
    fn open(renderer: &Renderer, device: BorrowedFd<'_>) -> Option<Self> {
        let stat = fstat(device).ok()?;
        let node = DrmNode {
            major: major(stat.st_rdev),
            minor: minor(stat.st_rdev),
        };
        // Only reopen an unprivileged render node, never the seat or KMS
        // file. A primary-selected renderer matches its render sibling too.
        if FileType::from_raw_mode(stat.st_mode) != FileType::CharacterDevice
            || node.major != 226
            || !(128..192).contains(&node.minor)
            || !renderer.matches_node(node).ok()?
        {
            return None;
        }
        let path = format!("/proc/self/fd/{}", device.as_raw_fd());
        let reopen = || {
            let file = OpenOptions::new().read(true).write(true).open(&path).ok()?;
            let mut name = Vec::new();
            let version = drm_ffi::get_version(file.as_fd(), Some(&mut name), None, None).ok()?;
            (version.version_major == 1
                && name == [b'x' as i8, b'e' as i8]
                && fstat(&file).ok()?.st_rdev == stat.st_rdev)
                .then_some(file)
        };
        let files = [reopen()?, reopen()?];
        (same_file(files[0].as_fd(), files[1].as_fd()) == Some(false)).then_some(Self(files))
    }

    fn owns(&self, fd: BorrowedFd<'_>) -> Option<bool> {
        // drm_gem_prime_fd_to_handle caches per drm_file. Never use dup() or
        // compare handles, and keep both objects alive across both queries.
        // xe_gem_prime_import returns the original BO only for xe_dmabuf_ops
        // on this exact device. Otherwise each import creates its own TTM BO;
        // drm_vma_offset_add reserves non-overlapping ranges on the device for
        // both device and SG objects. No mmap or CPU pixel access is needed.
        let left = Gem::import(self.0[0].as_fd(), fd)?;
        let right = Gem::import(self.0[1].as_fd(), fd)?;
        Some(left.offset()? == right.offset()?)
    }
}

struct Gem<'a> {
    device: BorrowedFd<'a>,
    handle: u32,
}

impl<'a> Gem<'a> {
    fn import(device: BorrowedFd<'a>, fd: BorrowedFd<'_>) -> Option<Self> {
        let handle = gem::fd_to_handle(device, fd).ok()?.handle;
        Some(Self { device, handle })
    }

    fn offset(&self) -> Option<u64> {
        // drm/xe_drm.h: DRM_IOCTL_XE_GEM_MMAP_OFFSET, no PCI barrier flag.
        #[derive(Default)]
        #[repr(C)]
        struct Offset {
            extensions: u64,
            handle: u32,
            flags: u32,
            offset: u64,
            reserved: [u64; 2],
        }
        let mut args = Offset {
            handle: self.handle,
            ..Offset::default()
        };
        let request = libc::_IOWR::<Offset>(b'd' as u32, 0x42);
        // SAFETY: The private Xe file owns the live handle. The kernel
        // updates this initialized UAPI structure only during the ioctl.
        let status = unsafe { libc::ioctl(self.device.as_raw_fd(), request, &mut args) };
        (status == 0 && args.offset != 0).then_some(args.offset)
    }
}

impl Drop for Gem<'_> {
    fn drop(&mut self) {
        // One admitted probe per DMA-BUF, on private files used only here.
        let _ = gem::close(self.device, self.handle);
    }
}

impl Renderer {
    /// Enable provenance checks on a matching render node, or withdraw the
    /// device on disconnect. Existing transfers own all their resources.
    pub fn set_client_device(&mut self, device: Option<BorrowedFd<'_>>) {
        let active = device.and_then(|fd| {
            self.gpu.copier.as_ref()?;
            Xe::open(self, fd).map(Arc::new)
        });
        self.copies.origin.active = active;
    }

    /// Validate the bounded CPU fallback before accepting an untrusted plane.
    pub fn register_dmabuf(
        &self,
        layout: Layout,
        modifier: u64,
        fd: OwnedFd,
    ) -> Result<ClientPlane, Error> {
        self.validate_dmabuf(layout, modifier, fd.as_fd())?;
        Ok(ClientPlane {
            layout,
            fd,
            verified: OnceLock::new(),
        })
    }

    /// On first use, check the exporter off the session thread. Run the
    /// returned closure in a blocking task and call `retire_copies` on wake.
    /// A failed check leaves the ordinary detached worker path available.
    pub fn probe_dmabuf(
        &self,
        plane: &Arc<ClientPlane>,
        read: &Read,
    ) -> Result<Option<impl FnOnce() + Send + use<>>, Error> {
        let origin = &self.copies.origin;
        let Some(device) = &origin.active else {
            return Ok(None);
        };
        if plane.verified.get().is_some()
            || same_file(plane.as_fd(), read.dmabuf().ok_or(Error::InvalidDmaBuf)?) != Some(true)
        {
            return Ok(None);
        }
        let (source, _) = self.worker(plane.layout, LINEAR, read)?;
        let device = Arc::clone(device);
        let key = Arc::downgrade(&origin.key);
        let plane = Arc::clone(plane);
        Ok(Some(move || {
            if source.start().is_ok() {
                let native = device.owns(source.fd.as_fd()) == Some(true);
                let _ = plane.verified.set(if native { key } else { Weak::new() });
            }
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reopening_the_same_inode_does_not_inherit_a_plane_proof() {
        let file = File::open(".").unwrap();
        let duplicate = file.try_clone().unwrap();
        let reopened = File::open(".").unwrap();
        // Older kernels cannot establish either identity and must decline.
        assert_ne!(same_file(file.as_fd(), reopened.as_fd()), Some(true));
        if same_file(file.as_fd(), file.as_fd()).is_some() {
            assert_eq!(same_file(file.as_fd(), duplicate.as_fd()), Some(true));
        }
    }
}
