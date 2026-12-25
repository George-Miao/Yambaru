use std::cell::OnceCell;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::rc::Rc;

use drm_ffi::syncobj;

/// An imported protocol timeline. Points retain the handle and its DRM file
/// description even if the client destroys its timeline resource.
#[derive(Clone, Debug)]
pub struct Timeline(Rc<Handle>);

#[derive(Clone, Debug)]
pub struct Point {
    timeline: Timeline,
    value: u64,
}

#[derive(Debug)]
struct Handle {
    device: Rc<OwnedFd>,
    id: u32,
}

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = syncobj::destroy(self.device.as_fd(), self.id);
    }
}

impl Timeline {
    /// `device` is the compositor's DRM device, `fd` the client's syncobj.
    pub fn import(device: Rc<OwnedFd>, fd: OwnedFd) -> io::Result<Self> {
        let id = syncobj::fd_to_handle(device.as_fd(), fd.as_fd(), false)?.handle;
        Ok(Self(Rc::new(Handle { device, id })))
    }

    pub fn point(&self, value: u64) -> Point {
        Point {
            timeline: self.clone(),
            value,
        }
    }
}

impl Point {
    pub(super) fn signal(self) -> io::Result<()> {
        let handle = &self.timeline.0;
        syncobj::timeline_signal(handle.device.as_fd(), &[handle.id], &[self.value])?;
        Ok(())
    }

    fn export(&self) -> io::Result<OwnedFd> {
        let source = &self.timeline.0;
        let drm = source.device.as_fd();
        // A future point has no fence yet. An eventfd registration cannot be
        // revoked on supersession, so probe availability with a zero timeout.
        match syncobj::timeline_wait(drm, &[source.id], &[self.value], 0, false, true, true) {
            Err(e) if e.raw_os_error() == Some(libc::ETIME) => {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            result => result?,
        };
        // TRANSFER without WAIT_FOR_SUBMIT snapshots this exact point into a
        // binary syncobj. The sync_file outlives that temporary handle.
        let binary = Handle::binary(source.device.clone(), false)?;
        syncobj::transfer(drm, source.id, binary.id, self.value, 0)?;
        binary.export()
    }
}

impl Handle {
    fn binary(device: Rc<OwnedFd>, signaled: bool) -> io::Result<Self> {
        let id = syncobj::create(device.as_fd(), signaled)?.handle;
        Ok(Self { device, id })
    }

    fn export(&self) -> io::Result<OwnedFd> {
        let fd = syncobj::handle_to_fd(self.device.as_fd(), self.id, true)?.fd;
        // SAFETY: successful EXPORT_SYNC_FILE installs a new FD owned by us.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

pub(super) fn release_file(device: Rc<OwnedFd>) -> io::Result<OwnedFd> {
    Handle::binary(device, true)?.export()
}

#[derive(Debug)]
pub(super) enum Acquire {
    Ready,
    Readable(OwnedFd),
    SyncFile(OwnedFd),
    Timeline(Point, OnceCell<OwnedFd>),
}

impl Acquire {
    pub(super) fn timeline(acquire: Point, release: &Point) -> io::Result<Self> {
        if Rc::ptr_eq(&acquire.timeline.0, &release.timeline.0) && acquire.value >= release.value {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "conflicting timeline points",
            ));
        }
        Ok(Self::Timeline(acquire, OnceCell::new()))
    }

    pub(super) fn implicit(dmabuf: BorrowedFd<'_>) -> io::Result<Self> {
        // linux/dma-buf.h: DMA_BUF_IOCTL_EXPORT_SYNC_FILE with DMA_BUF_SYNC_READ
        // waits only for writers, allowing simultaneous readers on other outputs.
        #[repr(C)]
        struct Export {
            flags: u32,
            fd: i32,
        }
        let mut export = Export { flags: 1, fd: -1 };
        let request = libc::_IOWR::<Export>(b'b' as u32, 2);
        // SAFETY: the kernel reads and updates the initialized UAPI struct only
        // during this ioctl. The DMA-BUF remains borrowed for the whole call.
        if unsafe { libc::ioctl(dmabuf.as_raw_fd(), request, &mut export) } == -1 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the successful DMA-BUF export gives us a new sync_file FD.
        Ok(Self::SyncFile(unsafe { OwnedFd::from_raw_fd(export.fd) }))
    }

    pub(super) fn sync_file(fd: OwnedFd) -> io::Result<Self> {
        // Validate the client's descriptor even if the buffer is superseded
        // before the first read. Readability alone does not identify a fence.
        if signaled(fd.as_fd())? {
            return Ok(Self::Ready);
        }
        Ok(Self::SyncFile(fd))
    }

    pub(super) fn fd(&self) -> Option<BorrowedFd<'_>> {
        match self {
            Self::Ready => None,
            Self::Readable(fd) | Self::SyncFile(fd) => Some(fd.as_fd()),
            Self::Timeline(_, file) => file.get().map(AsFd::as_fd),
        }
    }

    pub(super) fn check(&self) -> io::Result<()> {
        let ready = match self {
            Self::Ready => true,
            Self::Readable(fd) => readable(fd.as_fd())?,
            Self::SyncFile(fd) => fence_ready(fd.as_fd())?,
            Self::Timeline(point, file) => {
                let fd = match file.get() {
                    Some(fd) => fd,
                    None => {
                        let snapshot = point.export()?;
                        file.get_or_init(|| snapshot)
                    }
                };
                fence_ready(fd.as_fd())?
            }
        };
        if !ready {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        Ok(())
    }
}

fn readable(fd: BorrowedFd<'_>) -> io::Result<bool> {
    let mut poll = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: poll gets one writable entry with a live descriptor, no timeout.
    if unsafe { libc::poll(&mut poll, 1, 0) } == -1 {
        return Err(io::Error::last_os_error());
    }
    if poll.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
        return Err(io::ErrorKind::BrokenPipe.into());
    }
    Ok(poll.revents & libc::POLLIN != 0)
}

fn fence_ready(fd: BorrowedFd<'_>) -> io::Result<bool> {
    // Poll arms software signaling on fences that require a callback. Only
    // inspect the fence status after a wake, including for manual retries.
    Ok(readable(fd)? && signaled(fd)?)
}

fn signaled(fd: BorrowedFd<'_>) -> io::Result<bool> {
    // linux/sync_file.h: status is positive on success, zero while pending,
    // negative on producer failure. POLLIN alone would accept failed fences.
    #[derive(Default)]
    #[repr(C)]
    struct FileInfo {
        name: [u8; 32],
        status: i32,
        flags: u32,
        num_fences: u32,
        pad: u32,
        sync_fence_info: u64,
    }
    let mut info = FileInfo::default();
    let request = libc::_IOWR::<FileInfo>(b'>' as u32, 4);
    // SAFETY: zero num_fences asks SYNC_IOC_FILE_INFO to write only the
    // fixed-size struct. No nested pointer or temporary buffer is passed.
    if unsafe { libc::ioctl(fd.as_raw_fd(), request, &mut info) } == -1 {
        return Err(io::Error::last_os_error());
    }
    if info.status < 0 {
        return Err(io::Error::from_raw_os_error(-info.status));
    }
    Ok(info.status > 0)
}
