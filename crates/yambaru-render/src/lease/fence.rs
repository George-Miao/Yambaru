use std::cell::OnceCell;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::rc::Rc;

use drm_ffi::syncobj;

use super::Commit;
use super::ordered::Order;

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
    releases: Order,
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
        Ok(Self(Rc::new(Handle {
            device,
            id,
            releases: Order::default(),
        })))
    }

    pub fn point(&self, value: u64) -> Point {
        Point {
            timeline: self.clone(),
            value,
        }
    }
}

impl Point {
    pub(super) fn register(&self) -> io::Result<()> {
        self.timeline.0.releases.register(self.value)
    }

    pub(super) fn retire(
        self,
        id: Commit,
        result: io::Result<()>,
        report: impl FnOnce(Commit, io::Result<()>) + 'static,
    ) {
        let handle = &self.timeline.0;
        handle
            .releases
            .retire(self.value, id, result, report, |value| {
                syncobj::timeline_signal(handle.device.as_fd(), &[handle.id], &[value])?;
                Ok(())
            });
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
        Ok(Self {
            device,
            id,
            releases: Order::default(),
        })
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
        // linux/dma-buf.h: DMA_BUF_IOCTL_EXPORT_SYNC_FILE with
        // DMA_BUF_SYNC_READ waits only for writers, allowing simultaneous
        // readers on other outputs.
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
        events: libc::POLLIN | libc::POLLRDHUP,
        revents: 0,
    };
    // SAFETY: poll gets one writable entry with a live descriptor, no timeout.
    if unsafe { libc::poll(&mut poll, 1, 0) } == -1 {
        return Err(io::Error::last_os_error());
    }
    if poll.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLRDHUP | libc::POLLNVAL) != 0 {
        return Err(io::ErrorKind::BrokenPipe.into());
    }
    Ok(poll.revents & libc::POLLIN != 0)
}

fn fence_ready(fd: BorrowedFd<'_>) -> io::Result<bool> {
    // Poll arms software signaling on fences that require a callback. Only
    // inspect the fence status after a wake, including for manual retries.
    Ok(readable(fd)? && signaled(fd)?)
}

// linux/sync_file.h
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

#[derive(Clone, Copy, Default)]
#[repr(C)]
struct FenceInfo {
    object: [u8; 32],
    driver: [u8; 32],
    status: i32,
    flags: u32,
    timestamp_ns: u64,
}

fn query(fd: BorrowedFd<'_>, fences: &mut [FenceInfo]) -> io::Result<FileInfo> {
    let mut info = FileInfo {
        num_fences: fences.len() as u32,
        sync_fence_info: fences.as_mut_ptr() as u64,
        ..FileInfo::default()
    };
    let request = libc::_IOWR::<FileInfo>(b'>' as u32, 4);
    // SAFETY: SYNC_IOC_FILE_INFO writes the header and at most num_fences
    // entries into the live, exclusively borrowed slice. Zero requests only
    // the header. Neither pointer is retained after the ioctl returns.
    if unsafe { libc::ioctl(fd.as_raw_fd(), request, &mut info) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(info)
}

fn signaled(fd: BorrowedFd<'_>) -> io::Result<bool> {
    let header = query(fd, &mut [])?;
    if header.status < 0 {
        return Err(io::Error::from_raw_os_error(-header.status));
    }
    if header.status == 0 {
        return Ok(false);
    }
    // A signaled timeline chain can hide a failed producer. Request the
    // unwrapped statuses, keeping the common single-fence path on the stack.
    // Bound temporary storage for client-supplied merged fences.
    let mut single = [FenceInfo::default()];
    let mut merged;
    let fences = match header.num_fences {
        1 => &mut single[..],
        n @ 2..=4096 => {
            merged = vec![FenceInfo::default(); n as usize];
            &mut merged[..]
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid fence count",
            ));
        }
    };
    let details = query(fd, fences)?;
    // Chain entries can disappear between calls as earlier points retire.
    completed(&fences[..details.num_fences as usize])
}

fn completed(fences: &[FenceInfo]) -> io::Result<bool> {
    let mut ready = !fences.is_empty();
    for fence in fences {
        if fence.status < 0 {
            return Err(io::Error::from_raw_os_error(-fence.status));
        }
        ready &= fence.status > 0;
    }
    Ok(ready)
}

#[cfg(test)]
mod tests {
    use super::{FenceInfo, completed};

    #[test]
    fn a_failed_producer_invalidates_the_chain_even_after_a_pending_point() {
        let mut fences = [FenceInfo::default(); 3];
        fences[0].status = 1;
        fences[2].status = -libc::EIO;
        assert_eq!(
            completed(&fences).unwrap_err().raw_os_error(),
            Some(libc::EIO)
        );
        fences[2].status = 1;
        assert!(!completed(&fences).unwrap());
        fences[1].status = 1;
        assert!(completed(&fences).unwrap());
    }
}
