use std::cell::RefCell;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use memmap2::Mmap;

use super::{Allocation, Imports, snapshot};
use crate::lease::{Commit, Read};
use crate::{Error, Layout, Renderer};

// Bound the whole exporter allocation (cache sync can touch all of it),
// concurrent descriptors and the aggregate amount of staging memory.
const MAX_BUFFER: u64 = 128 << 20;
const MAX_PENDING: usize = 32;
const MAX_BYTES: u64 = 256 << 20;

const QUEUED: u8 = 0;
const RUNNING: u8 = 1;
const DONE: u8 = 2;

/// One acquired client plane. Pass to a bounded blocking task, not the
/// Vulkan thread. Dropping the unstarted job cancels it without a read.
#[derive(Debug)]
#[must_use]
pub struct CopyJob {
    fd: OwnedFd,
    layout: Layout,
    extent: usize,
    commit: Commit,
    state: Arc<AtomicU8>,
}

/// Fully detached, tightly packed RGB. Check the commit against the current
/// surface before calling [`Renderer::upload`] with this layout and bytes.
#[derive(Debug)]
pub struct Pixels {
    commit: Commit,
    layout: Layout,
    bytes: Mmap,
}

impl Pixels {
    pub fn commit(&self) -> Commit {
        self.commit
    }

    pub fn layout(&self) -> Layout {
        self.layout
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

impl CopyJob {
    /// Cache synchronization may wait for a producer even after the commit's
    /// original acquire fence signals. This method never touches Vulkan.
    pub fn run(self) -> Result<Pixels, Error> {
        self.state
            .compare_exchange(QUEUED, RUNNING, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| io::Error::from(io::ErrorKind::Interrupted))?;
        let bytes = snapshot::copy(self.fd.as_fd(), self.layout, self.extent)?;
        Ok(Pixels {
            commit: self.commit,
            layout: Layout {
                offset: 0,
                stride: self.layout.size[0] * 4,
                ..self.layout
            },
            bytes,
        })
    }
}

impl Drop for CopyJob {
    fn drop(&mut self) {
        self.state.store(DONE, Ordering::Release);
    }
}

// Only the descriptor and cancellation state cross threads. A lost task
// handle cannot shorten the lifetime of the non-Send read or run its release
// callback on a worker.
struct Pending {
    allocation: Allocation,
    bytes: u64,
    read: Read,
    state: Arc<AtomicU8>,
}

impl Pending {
    // An outstanding kernel read cannot be canceled. Return its release
    // obligation to the owner instead of signaling the producer.
    fn cancel(self) -> Result<(), Read> {
        if self.state.swap(DONE, Ordering::AcqRel) == RUNNING {
            return Err(self.read);
        }
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct Copies(RefCell<Vec<Pending>>);

impl Copies {
    pub(super) fn contains(&self, allocation: Allocation) -> bool {
        self.0.borrow().iter().any(|p| p.allocation == allocation)
    }
}

impl Drop for Copies {
    fn drop(&mut self) {
        for pending in self.0.get_mut().drain(..) {
            // Terminal teardown without a successful async drain. Cancel
            // queued jobs before releasing. Never block on the exporter or
            // signal reuse while an orphaned worker could still be reading.
            if let Err(read) = pending.cancel() {
                std::mem::forget(read);
            }
        }
    }
}

impl Renderer {
    /// Bound untrusted RGB dimensions before allocating a detached copy.
    pub fn validate_size(&self, size: [u32; 2]) -> Result<(), Error> {
        self.gpu.check_size(size)?;
        if let Some(imports) = &self.gpu.imports {
            let max = imports.support.upload;
            if size[0] > max.width || size[1] > max.height {
                return Err(Error::InvalidLayout);
            }
        }
        if u64::from(size[0]) * u64::from(size[1]) > MAX_BUFFER / 4 {
            return Err(Error::InvalidLayout);
        }
        Ok(())
    }

    fn client_plane(
        &self,
        layout: Layout,
        modifier: u64,
        fd: BorrowedFd<'_>,
    ) -> Result<(&Imports, Allocation, u64), Error> {
        self.gpu.alive()?;
        self.validate_size(layout.size)?;
        let (imports, allocation, bytes) = self.plane(layout, modifier, fd)?;
        if bytes > MAX_BUFFER {
            return Err(Error::InvalidLayout);
        }
        Ok((imports, allocation, bytes))
    }

    /// Admit one explicit linear plane, with no flags or auxiliary planes.
    /// The caller checks plane count and flags. Probe CPU mapping without
    /// touching client pixels or claiming that the FD is Vulkan-compatible.
    pub fn validate_dmabuf(
        &self,
        layout: Layout,
        modifier: u64,
        fd: BorrowedFd<'_>,
    ) -> Result<(), Error> {
        let (_, _, bytes) = self.client_plane(layout, modifier, fd)?;
        snapshot::map(fd, bytes as usize)?;
        Ok(())
    }

    /// Retain the acquired read until the copy ends. Revalidate the actual
    /// lease FD, never a caller-supplied alias. Retry [`Error::Busy`] after
    /// retirement, including when reusing an allocation with a new layout.
    pub fn copy_dmabuf(
        &self,
        layout: Layout,
        modifier: u64,
        read: &Read,
    ) -> Result<CopyJob, Error> {
        let fd = read.dmabuf().ok_or(Error::InvalidDmaBuf)?;
        let (imports, allocation, bytes) = self.client_plane(layout, modifier, fd)?;
        if imports.live.borrow().contains(&allocation) || self.copies.contains(allocation) {
            return Err(Error::Busy);
        }
        let mut pending = self.copies.0.borrow_mut();
        if pending.len() == MAX_PENDING
            || pending.iter().map(|p| p.bytes).sum::<u64>() + bytes > MAX_BYTES
        {
            return Err(Error::Busy);
        }
        let job = CopyJob {
            fd: fd.try_clone_to_owned()?,
            layout,
            extent: bytes as usize,
            commit: read.commit(),
            state: Arc::new(AtomicU8::new(QUEUED)),
        };
        pending.push(Pending {
            allocation,
            bytes,
            read: read.clone(),
            state: Arc::clone(&job.state),
        });
        Ok(job)
    }

    /// Release completed and canceled reads on the session thread. Call
    /// after each completion, even for discarded commits. Drain workers
    /// asynchronously before shutdown. Returns the number still pending.
    pub fn retire_copies(&self) -> usize {
        loop {
            let mut pending = self.copies.0.borrow_mut();
            let Some(index) = pending
                .iter()
                .position(|p| p.state.load(Ordering::Acquire) == DONE)
            else {
                return pending.len();
            };
            let completed = pending.swap_remove(index);
            drop(pending);
            // A release callback may immediately reuse the allocation.
            drop(completed);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;
    use crate::lease::Lease;

    #[test]
    fn cancellation_returns_an_active_read_instead_of_signaling_reuse() {
        let commit = Commit {
            epoch: 1,
            surface: 2,
            generation: 1,
            serial: 9,
        };
        let released = Rc::new(Cell::new(false));
        let count = released.clone();
        let lease = Lease::ready(commit, move |_, result| {
            result.unwrap();
            assert!(!count.replace(true));
        });
        let pending = Pending {
            allocation: Allocation(1, 2),
            bytes: 4096,
            read: lease.read(commit).unwrap(),
            state: Arc::new(AtomicU8::new(RUNNING)),
        };
        drop(lease);
        let active = pending.cancel().unwrap_err();
        assert!(!released.get());
        drop(active);
        assert!(released.get());
    }
}
