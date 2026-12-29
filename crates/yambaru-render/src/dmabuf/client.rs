use std::cell::RefCell;
use std::io;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use super::{Allocation, Imports, snapshot};
use crate::lease::{Commit, Read};
use crate::{Error, Layout, Renderer};

// Bound the whole exporter allocation (cache sync can touch all of it),
// concurrent descriptors and the aggregate amount of staging memory.
pub(super) const MAX_BUFFER: u64 = 128 << 20;
const MAX_PENDING: usize = 32;
const MAX_BYTES: u64 = 256 << 20;

const QUEUED: u8 = 0;
const RUNNING: u8 = 1;
const REAPING: u8 = 2;
const DONE: u8 = 3;

// The normal worker wakes its own join handle. Only a failed exchange
// handed to the reaper can outlive that wakeup.
#[derive(Debug, Default)]
struct Status {
    phase: AtomicU8,
    waiter: Mutex<Option<Waker>>,
}

impl Status {
    fn poll(&self, cx: &mut Context<'_>) -> Poll<()> {
        match self.phase.load(Ordering::Acquire) {
            DONE => Poll::Ready(()),
            REAPING => {
                let mut waiter = self.waiter.lock().unwrap();
                if self.phase.load(Ordering::Acquire) == DONE {
                    return Poll::Ready(());
                }
                if !waiter.as_ref().is_some_and(|w| w.will_wake(cx.waker())) {
                    *waiter = Some(cx.waker().clone());
                }
                Poll::Pending
            }
            _ => Poll::Pending,
        }
    }
}

/// One acquired client plane. Pass to a bounded blocking task, not the
/// Vulkan thread. Dropping the unstarted job cancels it without a read.
#[derive(Debug)]
#[must_use]
pub struct CopyJob {
    source: Source,
    layout: Layout,
    extent: usize,
    target: snapshot::Target,
    commit: Commit,
}

// Moves with the actual reader, including off-thread cleanup of a failed
// transfer. Only the compositor can retire the corresponding release fence.
#[derive(Debug)]
pub(super) struct Source {
    pub fd: OwnedFd,
    state: Arc<Status>,
}

/// Fully detached, tightly packed RGB. Check the commit against the current
/// surface before calling [`Renderer::upload`] with this layout and bytes.
#[derive(Debug)]
pub struct Pixels {
    commit: Commit,
    layout: Layout,
    bytes: snapshot::Data,
}

impl Pixels {
    pub fn commit(&self) -> Commit {
        self.commit
    }

    pub fn layout(&self) -> Layout {
        self.layout
    }

    pub fn bytes(&self) -> &[u8] {
        self.bytes.bytes()
    }
}

impl CopyJob {
    /// Cache synchronization may wait for a producer even after the commit's
    /// original acquire fence signals. This method never touches Vulkan.
    pub fn run(self) -> Result<Pixels, Error> {
        self.source
            .state
            .phase
            .compare_exchange(QUEUED, RUNNING, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| io::Error::from(io::ErrorKind::Interrupted))?;
        let bytes = self.target.copy(self.source, self.layout, self.extent)?;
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

impl Source {
    pub fn new(fd: OwnedFd) -> Self {
        Self {
            fd,
            state: Arc::default(),
        }
    }

    #[cfg(target_arch = "x86_64")]
    pub fn defer(&self) {
        let _ = self.state.phase.compare_exchange(
            RUNNING,
            REAPING,
            Ordering::Release,
            Ordering::Relaxed,
        );
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        if self.state.phase.swap(DONE, Ordering::Release) == REAPING {
            let waiter = self.state.waiter.lock().unwrap().take();
            if let Some(waker) = waiter {
                waker.wake();
            }
        }
    }
}

// Only the descriptor and cancellation state cross threads. A lost task
// handle cannot shorten the lifetime of the non-Send read or run its release
// callback on a worker.
struct Pending {
    allocation: Allocation,
    bytes: u64,
    read: Read,
    state: Arc<Status>,
}

impl Pending {
    // An outstanding kernel read cannot be canceled. Return its release
    // obligation to the owner instead of signaling the producer.
    fn cancel(self) -> Result<(), Read> {
        if matches!(
            self.state.phase.swap(DONE, Ordering::AcqRel),
            RUNNING | REAPING
        ) {
            return Err(self.read);
        }
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct Copies {
    pending: RefCell<Vec<Pending>>,
    #[cfg(target_arch = "x86_64")]
    readers: snapshot::stream::Pool,
}

impl Copies {
    pub(super) fn contains(&self, allocation: Allocation) -> bool {
        self.pending
            .borrow()
            .iter()
            .any(|p| p.allocation == allocation)
    }
}

impl Drop for Copies {
    fn drop(&mut self) {
        for pending in self.pending.get_mut().drain(..) {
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
        self.gpu.upload.check(crate::Format::Xrgb8888, size)?;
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
        self.gpu.upload.check(layout.format, layout.size)?;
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
        let mut pending = self.copies.pending.borrow_mut();
        if pending.len() == MAX_PENDING
            || pending.iter().map(|p| p.bytes).sum::<u64>() + bytes > MAX_BYTES
        {
            return Err(Error::Busy);
        }
        let job = CopyJob {
            source: Source::new(fd.try_clone_to_owned()?),
            layout,
            extent: bytes as usize,
            target: snapshot::Target {
                #[cfg(target_arch = "x86_64")]
                slot: self.copies.readers.reserve(layout),
            },
            commit: read.commit(),
        };
        pending.push(Pending {
            allocation,
            bytes,
            read: read.clone(),
            state: Arc::clone(&job.source.state),
        });
        Ok(job)
    }

    /// Also watch for read completions that outlive a failed copy task.
    /// Poll alongside the worker handles, then call `retire_copies` on wake.
    pub fn poll_copy_release(&self, cx: &mut Context<'_>) -> Poll<()> {
        for read in self.copies.pending.borrow().iter() {
            if read.state.poll(cx).is_ready() {
                return Poll::Ready(());
            }
        }
        Poll::Pending
    }

    /// Release completed and canceled reads on the session thread. Call
    /// after each completion, even for discarded commits. Drain workers
    /// asynchronously before shutdown. Returns the number still pending.
    pub fn retire_copies(&self) -> usize {
        loop {
            let mut pending = self.copies.pending.borrow_mut();
            let Some(index) = pending
                .iter()
                .position(|p| p.state.phase.load(Ordering::Acquire) == DONE)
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

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn late_reaper_wakes_an_idle_session_only_when_the_source_is_released() {
        use std::sync::atomic::AtomicBool;
        use std::task::Wake;

        struct Observer(AtomicBool);
        impl Wake for Observer {
            fn wake(self: Arc<Self>) {
                self.0.store(true, Ordering::Release);
            }
        }
        let source = Source::new(std::fs::File::open("/dev/null").unwrap().into());
        let state = source.state.clone();
        state.phase.store(RUNNING, Ordering::Release);
        source.defer();
        let observer = Arc::new(Observer(AtomicBool::new(false)));
        let waker = Waker::from(observer.clone());
        let mut cx = Context::from_waker(&waker);
        assert!(state.poll(&mut cx).is_pending());
        assert!(!observer.0.load(Ordering::Acquire));
        std::thread::spawn(move || drop(source)).join().unwrap();
        assert!(observer.0.load(Ordering::Acquire));
        assert!(state.poll(&mut cx).is_ready());
    }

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
            state: Arc::new(Status {
                phase: AtomicU8::new(RUNNING),
                ..Status::default()
            }),
        };
        drop(lease);
        let active = pending.cancel().unwrap_err();
        assert!(!released.get());
        drop(active);
        assert!(released.get());
    }
}
