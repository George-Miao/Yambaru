//! One session-local lease per latched surface commit. Drop the lease on
//! supersession or disconnect. Submitted GPU work and active scanout retain
//! their own reads, independently of the client and presentation feedback.

mod fence;
mod ordered;
mod scanout;

use std::cell::Cell;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::rc::Rc;
use std::{fmt, io};

use fence::Acquire;
pub use fence::{Point, Timeline};
pub use scanout::{Flip, Output, Scanout};

/// The surface generation changes on ID reuse; serial identifies a commit
/// within that generation, not a wrapping Wayland input serial.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Commit {
    pub epoch: u64,
    pub surface: u64,
    pub generation: u64,
    pub serial: u64,
}

/// A validated acquire fence for the next DMA-BUF attachment. Dropping the
/// pending value cancels it without taking on any buffer release obligation.
#[derive(Debug)]
pub struct SyncFile(Acquire);

impl SyncFile {
    /// Validate the client descriptor at request time, before a commit exists.
    /// An unsignaled fence is valid; only [`Lease::read`] grants access.
    pub fn import(fd: OwnedFd) -> io::Result<Self> {
        Acquire::sync_file(fd).map(Self)
    }
}

/// Sole authority to start reads. Failed construction never takes over the
/// release obligation. Once admitted, even an unread commit reports once.
#[derive(Debug)]
pub struct Lease {
    acquire: Acquire,
    ready: Cell<bool>,
    shared: Rc<Shared>,
}

/// Retain through copy, GPU completion or scanout replacement. Cloning a read
/// keeps the same buffer alive until the last clone is dropped.
#[derive(Clone, Debug)]
pub struct Read(Rc<Shared>);

type Release = Box<dyn FnOnce(Commit, io::Result<()>)>;

struct Shared {
    commit: Commit,
    dmabuf: Option<OwnedFd>,
    abandoned: Cell<bool>,
    release: Option<Release>,
}

impl fmt::Debug for Shared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Shared")
            .field("commit", &self.commit)
            .field("dmabuf", &self.dmabuf)
            .finish_non_exhaustive()
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            let result = if self.abandoned.get() {
                Err(io::ErrorKind::ConnectionAborted.into())
            } else {
                Ok(())
            };
            release(self.commit, result);
        }
    }
}

impl Lease {
    /// SHM or compositor-owned pixels without a pending writer. Release the
    /// read after copying, not after presenting the detached texture.
    pub fn ready(commit: Commit, report: impl FnOnce(Commit, io::Result<()>) + 'static) -> Self {
        Self::new(commit, None, Acquire::Ready, report)
    }

    /// Defer a CPU copy until a trusted producer's descriptor is readable.
    /// This never grants DMA-BUF access; use a validated fence for client FDs.
    pub fn after(
        commit: Commit,
        readable: OwnedFd,
        report: impl FnOnce(Commit, io::Result<()>) + 'static,
    ) -> Self {
        Self::new(commit, None, Acquire::Readable(readable), report)
    }

    /// Snapshot the DMA-BUF reservation's writer fences at commit. The client
    /// may reuse the buffer only after the final read, not on GPU submission.
    pub fn implicit(
        commit: Commit,
        dmabuf: OwnedFd,
        report: impl FnOnce(Commit, io::Result<()>) + 'static,
    ) -> io::Result<Self> {
        let acquire = Acquire::implicit(dmabuf.as_fd())?;
        Ok(Self::new(commit, Some(dmabuf), acquire, report))
    }

    /// Latch a validated acquire fence without requiring a DRM device. Report
    /// immediate release only once no consumer can still access the DMA-BUF,
    /// including when supersession cancels a pending acquire before any read.
    pub fn explicit(
        commit: Commit,
        dmabuf: OwnedFd,
        acquire: SyncFile,
        report: impl FnOnce(Commit, io::Result<()>) + 'static,
    ) -> Self {
        Self::new(commit, Some(dmabuf), acquire.0, report)
    }

    /// Latch both points of a linux-drm-syncobj commit. Use the same imported
    /// timeline for all aliases of one protocol object. An unused superseded
    /// commit need not wait for the producer, but cannot signal through a
    /// lower release point still held by another consumer.
    /// The callback receives the result of signaling, not presentation status.
    pub fn timeline(
        commit: Commit,
        dmabuf: OwnedFd,
        acquire: Point,
        release: Point,
        report: impl FnOnce(Commit, io::Result<()>) + 'static,
    ) -> io::Result<Self> {
        let acquire = Acquire::timeline(acquire, &release)?;
        release.register()?;
        Ok(Self::new(
            commit,
            Some(dmabuf),
            acquire,
            move |id, result| release.retire(id, result, report),
        ))
    }

    /// Latch an explicit sync_file and return a signaled release sync_file on
    /// the compositor DRM device only after the last consumer finishes. The
    /// callback owns the file or receives the export failure.
    pub fn sync_file(
        commit: Commit,
        dmabuf: OwnedFd,
        acquire: OwnedFd,
        device: Rc<OwnedFd>,
        report: impl FnOnce(Commit, io::Result<OwnedFd>) + 'static,
    ) -> io::Result<Self> {
        let acquire = Acquire::sync_file(acquire)?;
        Ok(Self::new(
            commit,
            Some(dmabuf),
            acquire,
            move |id, result| report(id, result.and_then(|()| fence::release_file(device))),
        ))
    }

    fn new(
        commit: Commit,
        dmabuf: Option<OwnedFd>,
        acquire: Acquire,
        release: impl FnOnce(Commit, io::Result<()>) + 'static,
    ) -> Self {
        Self {
            ready: Cell::new(matches!(acquire, Acquire::Ready)),
            acquire,
            shared: Rc::new(Shared {
                commit,
                dmabuf,
                abandoned: Cell::new(false),
                release: Some(Box::new(release)),
            }),
        }
    }

    /// Pass the currently latched identity, including after any asynchronous
    /// wake. `WouldBlock` means no read was issued; monitor
    /// [`Self::acquire_fd`].
    pub fn read(&self, current: Commit) -> io::Result<Read> {
        if current != self.shared.commit {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "stale commit"));
        }
        if self.shared.abandoned.get() {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        if !self.ready.get() {
            self.acquire.check()?;
            self.ready.set(true);
        }
        Ok(Read(self.shared.clone()))
    }

    /// Watch for readability, without consuming the descriptor. After
    /// `WouldBlock`, `None` means the client has not even submitted the point:
    /// retry on a frame deadline, not in a loop. Cancel the watch on unlatch.
    pub fn acquire_fd(&self) -> Option<BorrowedFd<'_>> {
        if self.ready.get() {
            return None;
        }
        self.acquire.fd()
    }
}

impl Read {
    /// Terminal shutdown without proof that the device stopped reading.
    /// Forbid new reads and report failure when the last owner goes away.
    /// Never signal a release point or export a fence in that case.
    pub fn abandon(self) {
        self.0.abandoned.set(true);
    }

    pub fn commit(&self) -> Commit {
        self.0.commit
    }

    /// The exact buffer latched with this acquire, never a caller-selected FD.
    pub fn dmabuf(&self) -> Option<BorrowedFd<'_>> {
        self.0.dmabuf.as_ref().map(AsFd::as_fd)
    }
}
