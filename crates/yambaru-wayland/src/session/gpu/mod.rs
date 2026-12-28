//! A controller owns at most one immutable submission per output. Only the
//! owner of a confirmed flip can publish that output's geometry or callbacks.

use std::future::poll_fn;
use std::io;
use std::os::fd::OwnedFd;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use compio::time::timeout_at;
use smithay::output::Output;
use yambaru_color::Target as Destination;
use yambaru_render::{Error, Format, Layout, Renderer, Target, Texture, lease};

use super::native::Native;
use super::presentation::{self, Queue, Stamp};
use super::{Session, State, buffer, color};

mod export;
mod membership;
mod plan;
mod privacy;

use export::Capture;
pub use export::Export;
#[cfg(all(test, feature = "test-input"))]
mod tests;
#[cfg(feature = "test-input")]
mod trace;
#[cfg(feature = "test-input")]
pub use trace::FrameMetrics;

pub(super) struct Pipeline {
    epoch: u64,
    generation: u64,
    revision: u64,
    cursor: Texture,
    heads: Vec<Head>,
    retiring: Vec<Queue>,
    capture: Capture,
}

struct Head {
    id: usize,
    output: Output,
    generation: u64,
    queue: Queue,
    refresh: Duration,
    next: Instant,
    retry: Option<Instant>,
    image: Option<plan::Image>,
    destination: Destination,
    stopped: bool,
    presented: Option<Destination>,
    members: membership::Members,
    #[cfg(feature = "test-input")]
    trace: trace::Trace,
}

impl Head {
    fn reject(&mut self, state: &mut State, target: Target) {
        self.queue.failed(target);
        state.head(self.id).queued.discard();
        self.members.queued.clear();
        self.image = None;
        state.dirty = true;
    }
}

impl Pipeline {
    pub fn new(
        state: &mut State,
        mut renderer: Renderer,
        device: Option<Rc<OwnedFd>>,
    ) -> io::Result<Box<Self>> {
        if let Some(program) = &state.graphics.effect {
            renderer.install(program).map_err(io::Error::other)?;
        }
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let epoch = NEXT.fetch_add(1, Ordering::Relaxed);
        let cursor = renderer
            .upload(
                Layout {
                    size: [1, 1],
                    format: Format::Xrgb8888,
                    stride: 4,
                    offset: 0,
                },
                &[255; 4],
            )
            .map_err(io::Error::other)?;
        presentation::install(&state.display);
        state.shm.update_formats(buffer::shm_formats(&renderer));
        state.buffers = buffer::Buffers::new(&state.display, epoch, renderer, device);
        Ok(Box::new(Self {
            epoch,
            generation: 0,
            revision: 0,
            cursor,
            heads: Vec::new(),
            retiring: Vec::new(),
            capture: Capture::Idle,
        }))
    }

    pub fn add(&mut self, id: usize, output: Output) -> io::Result<()> {
        let mode = output.current_mode().ok_or(io::ErrorKind::InvalidInput)?;
        if mode.refresh <= 0 || self.heads.iter().any(|head| head.id == id) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let refresh = Duration::from_nanos(1_000_000_000_000 / mode.refresh as u64);
        self.generation += 1;
        let key = lease::Output {
            epoch: self.epoch,
            connector: id as u64,
            generation: self.generation,
        };
        self.heads.push(Head {
            id,
            output,
            generation: key.generation,
            queue: Queue::new(key, refresh),
            refresh,
            next: Instant::now(),
            retry: None,
            image: None,
            destination: Destination::SDR,
            stopped: false,
            presented: None,
            members: membership::Members::default(),
            #[cfg(feature = "test-input")]
            trace: trace::Trace::default(),
        });
        Ok(())
    }

    pub fn retarget(&mut self, state: &mut State, id: usize, next: Option<Destination>) {
        if let Some(index) = self.heads.iter().position(|head| head.id == id) {
            self.retarget_at(state, index, next);
        }
    }

    // All KMS transition paths converge here between submissions. A parked
    // head still owns its last hit scene, but no longer authorizes any export.
    fn retarget_at(&mut self, state: &mut State, index: usize, next: Option<Destination>) {
        let head = &mut self.heads[index];
        if next == Some(head.destination) {
            return;
        }
        debug_assert!(head.queue.submitted().is_none());
        head.retry = None;
        head.image = None;
        if let Some(next) = next {
            head.destination = next;
            state.dirty = true;
        } else {
            head.queue.disconnect();
            head.stopped = true;
            let id = head.id;
            self.revoke(Some(id));
        }
    }

    pub fn discarded(&mut self, state: &mut State, output: u64, frame: u64) -> bool {
        let Some(head) = self.heads.iter_mut().find(|head| head.id as u64 == output) else {
            return false;
        };
        let Some(target) = head
            .queue
            .submitted()
            .filter(|target| target.frame == frame)
        else {
            return false;
        };
        head.reject(state, target);
        // A failed readback invalidates the current signal, even when a
        // successful SDR restore may later make the same connector usable.
        self.revoke(Some(output as usize));
        true
    }

    pub fn invalidate(&mut self, state: &mut State) {
        for head in &mut self.heads {
            head.image = None;
        }
        state.dirty = true;
    }

    fn disconnect(&mut self, mut queue: Queue) {
        queue.disconnect();
        if !queue.is_idle() {
            self.retiring.push(queue);
        }
    }

    pub fn remove(&mut self, id: usize) {
        if let Some(index) = self.heads.iter().position(|head| head.id == id) {
            let head = self.heads.remove(index);
            head.members.leave(&self.heads);
            color::output(&head.output, None);
            self.revoke(Some(id));
            self.disconnect(head.queue);
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.heads
            .iter()
            .filter_map(|head| head.retry.or_else(|| head.queue.deadline()))
            .chain(self.retiring.iter().filter_map(Queue::deadline))
            .chain(self.capture.deadline())
            .min()
    }

    pub fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let queues = self
            .retiring
            .iter()
            .chain(self.heads.iter().map(|head| &head.queue))
            .chain(self.capture.queue());
        super::any_ready(queues.map(|queue| queue.poll_ready(cx)))
    }

    pub fn dispatch(
        &mut self,
        state: &mut State,
        mut native: Option<&mut Native>,
    ) -> io::Result<()> {
        self.retire(state.buffers.renderer())?;
        let clock = state.effect_clock();
        if std::mem::take(&mut state.dirty) {
            state.refresh();
            self.revision += 1;
            let now = Instant::now();
            for head in self.heads.iter_mut().filter(|head| !head.stopped) {
                head.queue.schedule(
                    Target {
                        epoch: self.epoch,
                        output: head.id as u64,
                        generation: head.generation,
                        frame: self.revision,
                        revision: self.revision,
                    },
                    head.next.max(now),
                )?;
            }
        }
        for index in 0..self.heads.len() {
            let head = &mut self.heads[index];
            let now = Instant::now();
            if let Some(target) = state.head(head.id).queued.revoked() {
                head.queue.failed(target);
                head.image = None;
            }
            if head.retry.is_some_and(|at| at > now) {
                continue;
            }
            if let Some((target, at)) = head.queue.due(now) {
                head.retry = None;
                match head.compose(state, target, at, &self.cursor, clock) {
                    Ok(()) => (),
                    Err(Error::Busy) => {
                        // No slot was admitted. Keep the unsent plan eligible
                        // for replacement but do not spin on its old deadline.
                        head.retry = Some(now + head.refresh);
                        continue;
                    }
                    Err(error) => {
                        if !error.is_device_lost()
                            && head.destination.kind() == yambaru_color::Kind::Hdr10
                            && let Some(native) = native.as_deref_mut()
                        {
                            head.reject(state, target);
                            let next = native.reject_hdr(head.id)?;
                            self.retarget_at(state, index, next);
                            continue;
                        }
                        return Err(io::Error::other(error));
                    }
                }
            }
            let mut repaint = None;
            let result = head.queue.dispatch(Instant::now(), |frame| {
                use super::native::Submission;
                match native.as_deref_mut() {
                    Some(native) => match native.present(frame)? {
                        Submission::Accepted => Ok(true),
                        Submission::Busy => Ok(false),
                        Submission::Repaint(next) => {
                            repaint = Some((frame.target, next));
                            Ok(false)
                        }
                    },
                    #[cfg(feature = "test-input")]
                    None => Ok(true), // fixture holds the completed frame until flip or fail
                    #[cfg(not(feature = "test-input"))]
                    None => unreachable!("GPU output without display controller"),
                }
            });
            state
                .buffers
                .renderer()
                .retire()
                .map_err(io::Error::other)?;
            if let Some((target, next)) = repaint {
                head.reject(state, target);
                self.retarget_at(state, index, next);
                continue;
            }
            if let Some(target) = result? {
                let queued = &mut state.head(head.id).queued;
                queued.rendering = None;
                queued.key = Some((target.generation, target.frame));
                #[cfg(feature = "test-input")]
                head.trace
                    .submitted(head.queue.submitted_frame().unwrap())?;
            }
        }
        self.capture(state, clock)
    }

    fn retire(&mut self, renderer: &mut Renderer) -> io::Result<()> {
        for queue in &mut self.retiring {
            let result = queue.dispatch(Instant::now(), |_| unreachable!("disconnected display"));
            renderer.retire().map_err(io::Error::other)?;
            result?;
        }
        self.retiring.retain(|queue| !queue.is_idle());
        Ok(())
    }

    pub fn flipped(&mut self, state: &mut State, output: u64, frame: u64, stamp: Stamp) -> bool {
        let Some(target) = self
            .heads
            .iter()
            .find(|head| head.id as u64 == output)
            .and_then(|head| head.queue.submitted())
            .filter(|target| target.frame == frame)
        else {
            return false;
        };
        self.confirm(state, target, stamp)
    }

    fn confirm(&mut self, state: &mut State, target: Target, stamp: Stamp) -> bool {
        let Some(index) = self
            .heads
            .iter()
            .position(|head| head.id as u64 == target.output)
        else {
            return false;
        };
        let head = &mut self.heads[index];
        if !head.queue.flipped(target, &head.output, stamp) {
            return false;
        }
        #[cfg(feature = "test-input")]
        head.trace.flipped(head.refresh, target, stamp);
        let published = state.flipped(
            target.generation,
            target.frame,
            stamp.time.as_millis() as u32,
        );
        if published {
            membership::flipped(&mut self.heads, index);
            if state.animating() {
                // Rearm this head at its own refresh cadence. A sibling's
                // flip cannot drive an unchanged frame on this head.
                self.heads[index].image = None;
                state.dirty = true;
            }
        }
        published
    }

    async fn drain(&mut self, state: &mut State) -> io::Result<()> {
        while let Some(head) = self.heads.last() {
            self.remove(head.id);
        }
        for head in &mut state.heads {
            head.queued.discard();
        }
        let copies = state.buffers.drain().await;
        while !self.retiring.is_empty() {
            let ready = poll_fn(|cx| self.poll_ready(cx));
            if let Some(deadline) = self.deadline() {
                if let Ok(result) = timeout_at(deadline, ready).await {
                    result?;
                }
            } else {
                ready.await?;
            }
            self.retire(state.buffers.renderer())?;
        }
        state
            .buffers
            .renderer()
            .retire()
            .map_err(io::Error::other)?;
        copies
    }
}

impl Session {
    /// Terminal operation after the driver has stopped accepting requests.
    /// Preserve GPU reads even if display or client teardown happened first.
    pub async fn drain(&mut self) -> io::Result<()> {
        let Some(gpu) = &mut self.gpu else {
            return Ok(());
        };
        if let Some(mut native) = self.native.take() {
            native.suspend(&mut self.state, Some(gpu));
        }
        let result = gpu.drain(&mut self.state).await;
        result.and(self.server.display.flush_clients())
    }
}

#[cfg(feature = "test-input")]
impl Session {
    pub(super) fn enable_gpu(
        &mut self,
        renderer: Renderer,
        device: Option<Rc<OwnedFd>>,
    ) -> io::Result<()> {
        self.gpu = Some(Pipeline::new(&mut self.state, renderer, device)?);
        self.server.next_key = Some(0);
        Ok(())
    }

    pub(super) fn add_gpu_output(&mut self, id: usize, output: Output) -> io::Result<()> {
        self.state.dirty = true;
        self.gpu.as_mut().unwrap().add(id, output)
    }

    pub(super) fn fixture_target(&mut self, id: usize, target: Destination) -> io::Result<()> {
        if self.native.is_some()
            || target.kind() == yambaru_color::Kind::Capture
            || Destination::capture(target.white()).is_err()
        {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let gpu = self.gpu.as_mut().ok_or(io::ErrorKind::NotFound)?;
        let index = gpu
            .heads
            .iter()
            .position(|head| head.id == id)
            .ok_or(io::ErrorKind::NotFound)?;
        let queued = &self.state.head(id).queued;
        if queued.key.is_some() || queued.rendering.is_some() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        if target.kind() == yambaru_color::Kind::Hdr10
            && !self.state.buffers.renderer().supports_hdr()
        {
            return Err(io::ErrorKind::Unsupported.into());
        }
        gpu.retarget_at(&mut self.state, index, Some(target));
        Ok(())
    }

    pub(super) fn gpu_frame(&self, id: usize) -> Option<&yambaru_render::Frame> {
        self.gpu
            .as_ref()?
            .heads
            .iter()
            .find(|head| head.id == id)?
            .queue
            .submitted_frame()
    }

    pub(super) fn confirm(&mut self, target: Target, stamp: Stamp) -> bool {
        if self.native.is_some() {
            return false;
        }
        self.gpu
            .as_mut()
            .is_some_and(|gpu| gpu.confirm(&mut self.state, target, stamp))
    }

    pub(super) fn reject(&mut self, target: Target) -> bool {
        if self.native.is_some() {
            return false;
        }
        let Some(head) = self.gpu.as_mut().and_then(|gpu| {
            gpu.heads
                .iter_mut()
                .find(|head| head.id as u64 == target.output)
        }) else {
            return false;
        };
        if head.queue.submitted() != Some(target) {
            return false;
        }
        head.reject(&mut self.state, target);
        true
    }
}
