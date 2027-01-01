use std::fs::File;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::{env, io};

use rustix::event::{PollFd, PollFlags, Timespec, poll};

// Linux drm.h, vgem_drm.h and dma-buf.h. PRIME imports the actual client
// allocation, so attaching a VGEM writer updates its shared reservation.
#[repr(C)]
struct Prime {
    handle: u32,
    flags: u32,
    fd: i32,
}

#[repr(C)]
struct Attach {
    handle: u32,
    flags: u32,
    fence: u32,
    pad: u32,
}

#[repr(C)]
struct Signal {
    fence: u32,
    flags: u32,
}

#[repr(C)]
struct Export {
    flags: u32,
    fd: i32,
}

const DRM: u32 = b'd' as u32;
const PRIME_FD_TO_HANDLE: libc::c_ulong = libc::_IOWR::<Prime>(DRM, 0x2e);
const VGEM_FENCE_ATTACH: libc::c_ulong = libc::_IOWR::<Attach>(DRM, 0x41);
const VGEM_FENCE_SIGNAL: libc::c_ulong = libc::_IOW::<Signal>(DRM, 0x42);
const DMA_BUF_EXPORT_SYNC_FILE: libc::c_ulong = libc::_IOWR::<Export>(b'b' as u32, 2);
const VGEM_FENCE_WRITE: u32 = 1;
const DMA_BUF_SYNC_READ: u32 = 1;

pub(super) fn vgem() -> File {
    assert_eq!(env::var("YAMBARU_RENDER_KVM").as_deref(), Ok("1"));
    File::options()
        .read(true)
        .write(true)
        .open(env::var_os("YAMBARU_RENDER_VGEM").expect("guest VGEM render node"))
        .expect("open guest VGEM")
}

#[derive(Debug)]
pub(super) struct Fence<D> {
    device: D,
    id: u32,
    acquire: OwnedFd,
}

impl<D: AsFd> Fence<D> {
    pub(super) fn attach(device: D, dma: BorrowedFd<'_>) -> Self {
        let fd = device.as_fd().as_raw_fd();
        let mut prime = Prime {
            handle: 0,
            flags: 0,
            fd: dma.as_raw_fd(),
        };
        // SAFETY: PRIME borrows the live DMA-BUF and fills this writable C
        // request.
        let rc = unsafe { libc::ioctl(fd, PRIME_FD_TO_HANDLE, &mut prime) };
        assert_eq!(rc, 0, "VGEM import: {}", io::Error::last_os_error());
        let mut attach = Attach {
            handle: prime.handle,
            flags: VGEM_FENCE_WRITE,
            fence: 0,
            pad: 0,
        };
        // SAFETY: the GEM handle belongs to fd. The kernel writes the fence ID
        // synchronously.
        let rc = unsafe { libc::ioctl(fd, VGEM_FENCE_ATTACH, &mut attach) };
        assert_eq!(rc, 0, "attach VGEM writer: {}", io::Error::last_os_error());
        let mut export = Export {
            flags: DMA_BUF_SYNC_READ,
            fd: -1,
        };
        // SAFETY: the borrowed DMA-BUF stays live, and export matches
        // dma_buf_export_sync_file.
        let rc = unsafe { libc::ioctl(dma.as_raw_fd(), DMA_BUF_EXPORT_SYNC_FILE, &mut export) };
        assert_eq!(rc, 0, "export acquire: {}", io::Error::last_os_error());
        // SAFETY: a successful export installs one newly owned sync_file
        // descriptor.
        let acquire = unsafe { OwnedFd::from_raw_fd(export.fd) };
        let fence = Self {
            device,
            id: attach.fence,
            acquire,
        };
        assert_eq!(
            fence.events(),
            PollFlags::empty(),
            "acquire already signaled"
        );
        fence
    }

    pub(super) fn sync_file(&self) -> BorrowedFd<'_> {
        self.acquire.as_fd()
    }

    pub(super) fn signal(self) {
        let signal = Signal {
            fence: self.id,
            flags: 0,
        };
        // SAFETY: the live VGEM file owns the fence and only reads this C
        // request.
        let rc =
            unsafe { libc::ioctl(self.device.as_fd().as_raw_fd(), VGEM_FENCE_SIGNAL, &signal) };
        // VGEM expires abandoned writers after ten seconds. Expiration is not a
        // successful signal.
        assert_eq!(rc, 0, "signal VGEM writer: {}", io::Error::last_os_error());
        assert_eq!(self.events(), PollFlags::IN, "acquire did not signal");
    }

    fn events(&self) -> PollFlags {
        let mut fds = [PollFd::new(&self.acquire, PollFlags::IN)];
        poll(&mut fds, Some(&Timespec::default())).expect("poll acquire sync_file");
        fds[0].revents()
    }
}
