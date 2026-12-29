//! A write-combined mapping can stall for several refreshes when read with
//! ordinary loads. Stream it in a separate process: the exporter can revoke a
//! page at any time and the compositor already has its own SHM signal guard.

mod process;
mod reader;

use std::cell::OnceCell;
use std::os::fd::{AsFd, OwnedFd};
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use std::{io, slice};

use memmap2::MmapRaw;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{SealFlags, fcntl_get_seals, fstat};
use rustix::net::{AddressFamily, SocketFlags, SocketType, socketpair};

use self::process::Process;
use super::Source;
use crate::{CopyJob, Layout};

const ARG: &str = "--dmabuf-reader";
const CAPACITY: usize = 32 << 20;
const SEALS: SealFlags = SealFlags::GROW
    .union(SealFlags::SHRINK)
    .union(SealFlags::FUTURE_WRITE)
    .union(SealFlags::SEAL);
static ENABLED: AtomicBool = AtomicBool::new(false);

impl CopyJob {
    /// Opt an executable into isolated streaming copies. Call before parsing
    /// arguments. A re-executed reader must exit with the returned status
    /// without initializing the seat, GPU or runtime. Keep SIGCHLD at its
    /// default disposition and leave these children to their own reapers.
    /// Other library consumers continue to use kernel copies.
    pub fn init_reader() -> Option<ExitCode> {
        let supported = is_x86_feature_detected!("sse4.1");
        if std::env::args_os().nth(1).as_deref() == Some(ARG.as_ref()) {
            return Some(if supported && reader::run().is_ok() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            });
        }
        ENABLED.store(supported, Ordering::Relaxed);
        None
    }
}

// The pool owns the processes. A published snapshot pins only the staging
// map and the right to reuse that slot, never a process or another slot.
#[derive(Default)]
pub(in crate::dmabuf) struct Pool([OnceCell<Arc<Entry>>; 2]);

#[derive(Debug, Default)]
struct Entry {
    busy: AtomicBool,
    idle: Mutex<Option<Reader>>,
}

#[derive(Debug)]
pub(in crate::dmabuf) struct Slot {
    entry: Weak<Entry>,
    data: Option<Arc<MmapRaw>>,
    length: usize,
}

impl Pool {
    pub fn reserve(&self, layout: Layout) -> Option<Slot> {
        if !ENABLED.load(Ordering::Relaxed) {
            return None;
        }
        self.checkout(layout)
    }

    fn checkout(&self, layout: Layout) -> Option<Slot> {
        let [width, height] = layout.size.map(|v| v as usize);
        let length = width * height * 4;
        if !((256 << 10)..=CAPACITY).contains(&length)
            || !(layout.offset | layout.stride).is_multiple_of(16)
        {
            return None;
        }
        let entry = self
            .0
            .iter()
            .map(|slot| slot.get_or_init(Arc::default))
            .find(|entry| !entry.busy.swap(true, Ordering::Acquire))?;
        Some(Slot {
            entry: Arc::downgrade(entry),
            data: None,
            length,
        })
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if let Some(entry) = self.entry.upgrade() {
            entry.busy.store(false, Ordering::Release);
        }
    }
}

impl Slot {
    fn live(&self) -> io::Result<Arc<Entry>> {
        self.entry
            .upgrade()
            .ok_or(io::ErrorKind::Interrupted.into())
    }

    // Keep an unavailable slot out of circulation for this renderer. The
    // remaining clients can always use the sealed kernel copy instead.
    fn disable(&mut self) {
        self.entry = Weak::new();
    }

    pub(super) fn prepare(&mut self) -> io::Result<Option<Reader>> {
        let warm = self.live()?.idle.lock().unwrap().take();
        if warm.is_some() {
            return Ok(warm);
        }
        // No source has been sent yet. Process limits, unavailable /proc or
        // unsupported seals must not turn a valid commit into a failed read.
        match Reader::new(self) {
            Ok(reader) => Ok(Some(reader)),
            Err(_) => {
                self.live()?;
                self.disable();
                Ok(None)
            }
        }
    }

    pub(super) fn transfer(
        mut self,
        reader: Reader,
        source: Source,
        layout: Layout,
    ) -> io::Result<(Source, Option<Self>)> {
        // SOCK_SEQPACKET sends the entire request or nothing. If an idle
        // helper died, the kernel copy can still safely read this source.
        if reader::request(&reader.control, source.fd.as_fd(), layout).is_err() {
            return Ok((source, None));
        }
        if let Err(error) = reader::completed(&self, &reader.control) {
            // After hand-off, only the reaper can end access. Never retry
            // this commit or return stale pixels from a partial transfer.
            if !reader.process.abort(source) {
                self.disable();
            }
            return Err(error);
        }
        self.data = Some(Arc::clone(&reader.data));
        if let Some(entry) = self.entry.upgrade() {
            *entry.idle.lock().unwrap() = Some(reader);
        }
        Ok((source, Some(self)))
    }

    fn wait(&self, control: &OwnedFd) -> io::Result<()> {
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut fds = [PollFd::new(control, PollFlags::IN)];
        loop {
            self.live()?;
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or(io::ErrorKind::TimedOut)?;
            let timeout = Timespec::try_from(remaining.min(Duration::from_millis(20))).unwrap();
            match poll(&mut fds, Some(&timeout)) {
                Ok(0) | Err(rustix::io::Errno::INTR) => continue,
                Ok(_) => return Ok(()),
                Err(error) => return Err(error.into()),
            }
        }
    }

    pub(super) fn bytes(&self) -> &[u8] {
        let data = self.data.as_ref().unwrap();
        // SAFETY: The sole writer acknowledged the whole visible image. The
        // seals forbid new writers. This slot cannot be checked out again
        // until Pixels and all borrows of this slice have gone.
        unsafe { slice::from_raw_parts(data.as_ptr(), self.length) }
    }
}

#[derive(Debug)]
pub(super) struct Reader {
    process: Process,
    control: OwnedFd,
    data: Arc<MmapRaw>,
}

impl Reader {
    fn new(slot: &Slot) -> io::Result<Self> {
        let (control, child) = socketpair(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )?;
        rustix::io::ioctl_fionbio(&control, true)?;
        let mut command = Command::new("/proc/self/exe");
        command
            .env_clear()
            .stdin(child)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(not(test))]
        command.arg(ARG);
        #[cfg(test)]
        command
            .args([
                "--exact",
                "dmabuf::snapshot::stream::tests::streaming_lease",
            ])
            .env("YAMBARU_COPY_CHILD", "1");
        let process = Process::start(command)?;
        slot.wait(&control)?;
        let fd = reader::receive(&control, &mut [0])?;
        if fstat(&fd)?.st_size != CAPACITY as i64 || !fcntl_get_seals(&fd)?.contains(SEALS) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let data = Arc::new(super::map(fd.as_fd(), CAPACITY)?);
        Ok(Self {
            process,
            control,
            data,
        })
    }
}

#[cfg(test)]
mod tests;
