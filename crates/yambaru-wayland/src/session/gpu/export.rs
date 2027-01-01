//! A separate, request-only destination. The display's accepted frame, input
//! snapshot, callback watermarks and presentation requests are never consumed.

use std::io;
use std::time::{Duration, Instant};

use yambaru_render::{Error, Frame, Target, lease};

use super::{ExportPermit, Head, Pipeline, Queue, Session, State};

/// Top-down opaque SDR pixels. The caller owns file encoding and delivery.
pub struct Export {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl Export {
    fn read(frame: &Frame) -> io::Result<Self> {
        let [width, height] = frame.size();
        let bytes = pixels(frame)?;
        Ok(Self {
            width,
            height,
            bgra: bytes.to_vec(),
        })
    }
}

pub(super) fn pixels(frame: &Frame) -> io::Result<&[u8]> {
    frame
        .xrgb8888()
        .map_err(io::Error::other)?
        .ok_or_else(|| io::Error::other("missing completed SDR resolve"))
}

pub(super) enum Capture {
    Idle,
    Pending(Box<Job>, ExportPermit),
    Ready(usize, io::Result<Export>, ExportPermit),
}

pub(super) struct Job {
    pub(super) source: usize,
    pub(super) queue: Queue,
    retry: Option<Retry>,
}

enum Retry {
    Slot(Instant),
    Display,
}

impl Head {
    pub(super) fn primary_in_use(&self) -> bool {
        self.workspace
            .as_ref()
            .is_some_and(|scene| scene.primary_in_use())
    }
}

impl Job {
    pub(super) fn waiting_for_slot(&self) -> bool {
        matches!(self.retry, Some(Retry::Slot(_)))
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        match self.retry {
            Some(Retry::Slot(at)) => Some(at),
            Some(Retry::Display) => None,
            None => self.queue.deadline(),
        }
    }

    pub(super) fn dispatch(
        &mut self,
        refresh: Duration,
        primary_in_use: bool,
        render: impl FnOnce(Target, Instant) -> Result<Frame, Error>,
    ) -> io::Result<Option<&Frame>> {
        if primary_in_use {
            // The display flip wakes both local stills and exports. This is not
            // renderer contention: never reserve a slot on another output.
            self.retry = Some(Retry::Display);
            return Ok(None);
        }
        let now = Instant::now();
        if matches!(self.retry, Some(Retry::Slot(at)) if now < at) {
            return Ok(None);
        }
        if let Some((target, deadline)) = self.queue.due(now) {
            self.retry = None;
            let frame = match render(target, deadline) {
                Ok(frame) => frame,
                Err(Error::Busy) => {
                    self.retry = Some(Retry::Slot(now + refresh));
                    return Ok(None);
                }
                Err(error) => return Err(io::Error::other(error)),
            };
            self.queue.submit(frame, Vec::new())?;
        }
        self.queue.dispatch(Instant::now(), |_| Ok(true))?;
        Ok(self.queue.submitted_frame())
    }
}

fn revoked() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "SDR export revoked")
}

impl Capture {
    pub(super) fn waiting_for_slot(&self) -> bool {
        matches!(self, Self::Pending(job, _) if job.waiting_for_slot())
    }

    pub fn queue(&self) -> Option<&Queue> {
        match self {
            Self::Pending(job, _) => Some(&job.queue),
            _ => None,
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        match self {
            Self::Pending(job, _) => job.deadline(),
            _ => None,
        }
    }

    pub(super) fn pending_source(&self) -> Option<usize> {
        match self {
            Self::Pending(job, _) => Some(job.source),
            _ => None,
        }
    }

    fn source(&self) -> Option<usize> {
        match self {
            Self::Pending(job, _) => Some(job.source),
            Self::Ready(id, ..) => Some(*id),
            Self::Idle => None,
        }
    }
}

impl Pipeline {
    fn request(&mut self, state: &mut State, id: usize) -> io::Result<ExportPermit> {
        if !matches!(self.capture, Capture::Idle) {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let job = self.job(id, None)?;
        let permit = state.export_watch.issue();
        self.capture = Capture::Pending(Box::new(job), permit.clone());
        Ok(permit)
    }

    pub(super) fn job(&mut self, id: usize, sink: Option<usize>) -> io::Result<Job> {
        let head = self
            .heads
            .iter()
            .find(|head| head.id == id && !head.stopped)
            .ok_or(io::ErrorKind::NotFound)?;
        if head.presented.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "output has not presented yet",
            ));
        }
        self.revision += 1;
        let output = sink.unwrap_or(id) as u64;
        let mut queue = Queue::new(
            lease::Output {
                epoch: self.epoch,
                connector: output,
                generation: head.generation,
            },
            head.refresh,
        );
        queue.schedule(
            Target {
                epoch: self.epoch,
                output,
                generation: head.generation,
                frame: self.revision,
                revision: self.revision,
            },
            Instant::now(),
        )?;
        Ok(Job {
            source: id,
            queue,
            retry: None,
        })
    }

    fn complete(&mut self, id: usize, result: io::Result<Export>) {
        let permit = match std::mem::replace(&mut self.capture, Capture::Idle) {
            Capture::Pending(job, permit) => {
                self.disconnect(job.queue);
                permit
            }
            Capture::Ready(_, _, permit) => permit,
            Capture::Idle => unreachable!("completion needs an export"),
        };
        if result.is_err() {
            permit.revoke();
        }
        self.capture = Capture::Ready(id, result, permit);
    }

    pub(in super::super) fn revoke(&mut self, source: Option<usize>) {
        self.revoke_mirrors(source);
        if let Some(id) = self.capture.source()
            && source.is_none_or(|source| source == id)
            && !matches!(&self.capture, Capture::Ready(_, Err(e), _) if e.kind() == io::ErrorKind::Interrupted)
        {
            self.complete(id, Err(revoked()));
        }
    }

    pub(super) fn capture(&mut self, state: &mut State, clock: Option<f32>) -> io::Result<()> {
        let Capture::Pending(job, permit) = &mut self.capture else {
            return Ok(());
        };
        let id = job.source;
        let Some(head) = self
            .heads
            .iter_mut()
            .find(|head| head.id == id && !head.stopped)
        else {
            self.revoke(Some(id));
            return Ok(());
        };
        let result = job
            .dispatch(head.refresh, head.primary_in_use(), |target, deadline| {
                let (frame, sources) =
                    head.capture(state, target, deadline, &self.cursor, clock)?;
                permit.record(sources);
                Ok(frame)
            })
            .and_then(|frame| match frame {
                Some(frame) if permit.check(state) => Export::read(frame).map(Some),
                Some(_) => Err(revoked()),
                None => Ok(None),
            });
        match result {
            Ok(None) => return Ok(()),
            Ok(Some(export)) => self.complete(id, Ok(export)),
            Err(error) => {
                let lost = error
                    .get_ref()
                    .and_then(|e| e.downcast_ref::<Error>())
                    .is_some_and(Error::is_device_lost);
                self.complete(id, Err(error));
                if lost {
                    return Err(io::Error::other("device lost during SDR export"));
                }
            }
        }
        state
            .buffers
            .renderer()
            .retire()
            .map_err(io::Error::other)?;
        Ok(())
    }

    pub(in super::super) fn export_ready(&self) -> bool {
        matches!(self.capture, Capture::Ready(..))
    }
}

impl Session {
    /// Current exportable generation, independent of queue availability.
    /// Check again before publishing a result encoded off the session thread.
    pub fn export_generation(&self, connector: &str) -> io::Result<u64> {
        if self.state.locked() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if self.gpu.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "SDR export requires a GPU session",
            ));
        }
        let native = self.native.as_deref().ok_or(io::ErrorKind::Unsupported)?;
        native.export_source(connector)
    }

    /// Admit at most one explicit capture of the named, live generation.
    /// Keep the permit until publication, including while encoding a file.
    pub fn request_export(&mut self, connector: &str) -> io::Result<ExportPermit> {
        let generation = self.export_generation(connector)?;
        self.gpu
            .as_mut()
            .unwrap()
            .request(&mut self.state, generation as usize)
    }

    /// Consume the one-shot result, including revocation or rendering errors.
    pub fn take_export(&mut self) -> Option<io::Result<Export>> {
        let gpu = self.gpu.as_mut()?;
        // Lock can be requested outside dispatch. An already resolved image
        // is still revocable until ownership passes to the encoder.
        if self.state.locked() {
            gpu.revoke(None);
        }
        if !gpu.export_ready() {
            return None;
        }
        let Capture::Ready(_, result, permit) = std::mem::replace(&mut gpu.capture, Capture::Idle)
        else {
            unreachable!()
        };
        Some(result.and_then(|image| {
            permit
                .check(&self.state)
                .then_some(image)
                .ok_or_else(revoked)
        }))
    }
}

#[cfg(feature = "test-input")]
impl Session {
    pub(in super::super) fn fixture_export(&mut self, id: usize) -> io::Result<ExportPermit> {
        if self.state.locked() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if self.native.is_some() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        self.gpu
            .as_mut()
            .ok_or(io::ErrorKind::Unsupported)?
            .request(&mut self.state, id)
    }
}
