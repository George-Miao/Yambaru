use std::fs::File;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd};

use memmap2::{Mmap, MmapOptions, MmapRaw};

use super::client::Source;
use crate::Layout;

#[cfg(target_arch = "x86_64")]
pub(super) mod stream;

#[derive(Debug)]
pub(super) struct Target {
    #[cfg(target_arch = "x86_64")]
    pub slot: Option<stream::Slot>,
}

#[derive(Debug)]
pub(super) enum Data {
    Sealed(Mmap),
    #[cfg(target_arch = "x86_64")]
    Streaming(stream::Slot),
}

impl Data {
    pub fn bytes(&self) -> &[u8] {
        match self {
            Self::Sealed(map) => map,
            #[cfg(target_arch = "x86_64")]
            Self::Streaming(slot) => slot.bytes(),
        }
    }
}

impl Target {
    pub fn copy(self, source: Source, layout: Layout, extent: usize) -> io::Result<Data> {
        #[cfg(target_arch = "x86_64")]
        let source = if let Some(mut slot) = self.slot
            && let Some(reader) = slot.prepare()?
        {
            sync(source.fd.as_fd(), READ)?;
            let (source, completed) = slot.transfer(reader, source, layout)?;
            sync(source.fd.as_fd(), READ | END)?;
            if let Some(pixels) = completed {
                return Ok(Data::Streaming(pixels));
            }
            source
        } else {
            source
        };
        copy(source.fd.as_fd(), layout, extent).map(Data::Sealed)
    }
}

fn access<T>(fd: BorrowedFd<'_>, read: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    sync(fd, READ)?;
    let result = read();
    let end = sync(fd, READ | END);
    let value = result?;
    end?;
    Ok(value)
}

// linux/dma-buf.h: a read acquires cache coherency, not exclusive access.
const READ: u64 = 1;
const END: u64 = 1 << 2;

fn sync(fd: BorrowedFd<'_>, flags: u64) -> io::Result<()> {
    let request = libc::_IOW::<u64>(b'b' as u32, 0);
    loop {
        // SAFETY: dma_buf_sync is one u64, borrowed only for the ioctl.
        if unsafe { libc::ioctl(fd.as_raw_fd(), request, &flags) } == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if !matches!(err.raw_os_error(), Some(libc::EINTR | libc::EAGAIN)) {
            return Err(err);
        }
    }
}

pub(super) fn map(fd: BorrowedFd<'_>, extent: usize) -> io::Result<MmapRaw> {
    MmapOptions::new()
        .len(extent)
        .map_raw_read_only(fd.as_raw_fd())
}

fn staging() -> io::Result<File> {
    let flags = libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING;
    // SAFETY: A static C string and valid flags, with ownership on success.
    let raw = unsafe { libc::memfd_create(c"yambaru-rgb".as_ptr(), flags) };
    if raw == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: This newly created descriptor has exactly one owner.
    Ok(unsafe { File::from_raw_fd(raw) })
}

fn copy(fd: BorrowedFd<'_>, layout: Layout, extent: usize) -> io::Result<Mmap> {
    let source = map(fd, extent)?;
    let stage = staging()?;
    access(fd, || rows(&source, layout, &stage))?;

    let seals = libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_WRITE | libc::F_SEAL_SEAL;
    // SAFETY: F_ADD_SEALS takes a bitmask and the private descriptor is live.
    if unsafe { libc::fcntl(stage.as_raw_fd(), libc::F_ADD_SEALS, seals) } == -1 {
        return Err(io::Error::last_os_error());
    }
    let len = u64::from(layout.size[0]) * u64::from(layout.size[1]) * 4;
    if stage.metadata()?.len() != len {
        return Err(io::ErrorKind::InvalidData.into());
    }
    // SAFETY: Only the immutable, size-checked staging file becomes a slice.
    // Neither this process nor another FD can change its bytes or truncate it.
    unsafe { Mmap::map(&stage) }
}

// Have the kernel copy from the raw mapping. A revoked or faulting source
// produces EFAULT or a short write instead of SIGBUS on the session process.
// Never form a Rust reference to a page the producer could be writing.
fn rows(source: &MmapRaw, layout: Layout, stage: &File) -> io::Result<()> {
    let base = layout.offset as usize;
    let stride = layout.stride as usize;
    let mut width = layout.size[0] as usize * 4;
    let mut remaining = layout.size[1] as usize;
    if stride == width {
        width *= remaining;
        remaining = 1;
    }
    let mut out = 0;
    let mut rows = [libc::iovec {
        iov_base: std::ptr::null_mut(),
        iov_len: width,
    }; 128];
    while remaining > 0 {
        let count = remaining.min(rows.len());
        let first = out as usize / width;
        for (i, row) in rows[..count].iter_mut().enumerate() {
            let offset = base + (first + i) * stride;
            row.iov_base = source.as_ptr().wrapping_add(offset).cast_mut().cast();
        }
        // SAFETY: The kernel borrows these vectors for a synchronous read
        // from the live, validated plane. Only the private file is written.
        let written = unsafe { libc::pwritev(stage.as_raw_fd(), rows.as_ptr(), count as _, out) };
        if written < 0 {
            return Err(io::Error::last_os_error());
        }
        if written as usize != count * width {
            return Err(io::ErrorKind::WriteZero.into());
        }
        out += written as libc::off_t;
        remaining -= count;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Format;

    #[test]
    fn revoked_pages_fail_the_copy_instead_of_delivering_sigbus() {
        let file = staging().unwrap();
        file.set_len(8192).unwrap();
        let source = map(file.as_fd(), 8192).unwrap();
        file.set_len(0).unwrap();
        let layout = Layout {
            size: [32, 64],
            stride: 128,
            offset: 0,
            format: Format::Argb8888,
        };
        let output = staging().unwrap();
        let err = rows(&source, layout, &output).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::EFAULT));
        assert_eq!(output.metadata().unwrap().len(), 0);
    }
}
