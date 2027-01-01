mod origin;
mod transfer;

use std::cell::RefCell;
use std::io;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

pub use origin::ClientPlane;
pub(crate) use transfer::Detach;
pub use transfer::Transfer;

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
const TRANSFER: u8 = 2;
const REAPING: u8 = 3;
const DONE: u8 = 4;

// GPU transfers and CPU exchanges handed to the reaper can outlive the
// originating task. Retire their reads independently of its join result.
#[derive(Debug, Default)]
struct Status {
    phase: AtomicU8,
    abandoned: AtomicBool,
    sealed: AtomicBool,
    copied: AtomicBool,
    waiter: Mutex<Option<Waker>>,
}

impl Status {
    fn poll(&self, cx: &mut Context<'_>) -> Poll<()> {
        match self.phase.load(Ordering::Acquire) {
            DONE => Poll::Ready(()),
            TRANSFER | REAPING => {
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
        self.source.start()?;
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

    fn start(&self) -> io::Result<()> {
        self.state
            .phase
            .compare_exchange(QUEUED, RUNNING, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| ())
            .map_err(|_| io::ErrorKind::Interrupted.into())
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
        if matches!(
            self.state.phase.swap(DONE, Ordering::Release),
            TRANSFER | REAPING
        ) {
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
        self.finish();
        Ok(())
    }

    fn finish(self) {
        if self.state.abandoned.load(Ordering::Acquire) {
            self.read.abandon();
        }
    }
}

#[derive(Default)]
pub(crate) struct Copies {
    pending: RefCell<Vec<Pending>>,
    origin: origin::Origin,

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

    fn admit(&self, allocation: Allocation, bytes: u64) -> Result<(), Error> {
        let pending = self.pending.borrow();
        if pending.len() >= MAX_PENDING
            || pending.iter().map(|p| p.bytes).sum::<u64>() + bytes > MAX_BYTES
            || self.contains(allocation)
        {
            return Err(Error::Busy);
        }
        Ok(())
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

    fn admit(
        &self,
        layout: Layout,
        modifier: u64,
        fd: BorrowedFd<'_>,
    ) -> Result<(&Imports, Allocation, u64), Error> {
        let (imports, allocation, bytes) = self.client_plane(layout, modifier, fd)?;
        if imports.live.borrow().contains(&allocation) {
            return Err(Error::Busy);
        }
        self.copies.admit(allocation, bytes)?;
        Ok((imports, allocation, bytes))
    }

    fn worker(&self, layout: Layout, modifier: u64, read: &Read) -> Result<(Source, usize), Error> {
        let fd = read.dmabuf().ok_or(Error::InvalidDmaBuf)?;
        let (_, allocation, bytes) = self.admit(layout, modifier, fd)?;
        Ok((self.retain_worker(read, allocation, bytes)?, bytes as usize))
    }

    fn retain_worker(
        &self,
        read: &Read,
        allocation: Allocation,
        bytes: u64,
    ) -> Result<Source, Error> {
        let fd = read.dmabuf().ok_or(Error::InvalidDmaBuf)?;
        let source = Source::new(fd.try_clone_to_owned()?);
        self.copies.pending.borrow_mut().push(Pending {
            allocation,
            bytes,
            read: read.clone(),
            state: Arc::clone(&source.state),
        });
        Ok(source)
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
        let (source, extent) = self.worker(layout, modifier, read)?;
        Ok(CopyJob {
            source,
            layout,
            extent,
            target: snapshot::Target {
                #[cfg(target_arch = "x86_64")]
                slot: self.copies.readers.reserve(layout),
            },
            commit: read.commit(),
        })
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

    /// Close every outstanding submission ticket without waiting for a
    /// driver lock. Already claimed reads still need a confirmed completion.
    pub fn cancel_transfers(&self) {
        for pending in self.copies.pending.borrow().iter() {
            pending.state.sealed.store(true, Ordering::Release);
        }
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
            completed.finish();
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
    fn uncertain_gpu_completion_denies_reuse_even_after_a_scanout_hold_ends() {
        let id = Commit {
            epoch: 1,
            surface: 2,
            generation: 1,
            serial: 3,
        };
        let released = Rc::new(Cell::new(None));
        let observed = released.clone();
        let lease = Lease::ready(id, move |_, result| {
            observed.set(Some(result.unwrap_err().kind()));
        });
        let read = lease.read(id).unwrap();
        let scanout = read.clone();
        drop(lease);
        let pending = Pending {
            allocation: Allocation(1, 2),
            bytes: 4096,
            read,
            state: Arc::new(Status {
                phase: AtomicU8::new(DONE),
                abandoned: AtomicBool::new(true),
                ..Status::default()
            }),
        };
        pending.finish();
        assert_eq!(released.get(), None);
        drop(scanout);
        assert_eq!(released.get(), Some(io::ErrorKind::ConnectionAborted));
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
