//! One queue per output incarnation. The session stages layers and pacing
//! callbacks only when due, and publishes them only after a matching flip.
//! A renderer flight owns its texture reads independently of these handles.

use std::cell::Cell;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use compio::runtime::fd::PollFd;
use smithay::output::Output;
use wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind;
use yambaru_kms::FlipMode;
use yambaru_render::{Frame, Target, lease};

mod feedback;
pub(super) use feedback::{Feedback, Stamp, install};

#[cfg(test)]
mod tests;

/// A persistent one-shot readiness hint. Neither producer fences nor Vulkan
/// sync files are consumed by the reactor. Recheck the owner after waking.
pub(super) struct Wake {
    source: PollFd<OwnedFd>,
    signaled: Cell<bool>,
}

impl Wake {
    pub fn new(fd: BorrowedFd<'_>) -> io::Result<Self> {
        Self::owned(fd.try_clone_to_owned()?)
    }

    fn owned(fd: OwnedFd) -> io::Result<Self> {
        Ok(Self {
            source: PollFd::new(fd)?,
            signaled: Cell::new(false),
        })
    }

    pub fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if !self.signaled.get() {
            std::task::ready!(self.source.poll_read_ready(cx))?;
            self.signaled.set(true);
        }
        Poll::Ready(Ok(()))
    }
}

pub(super) struct Queue {
    output: lease::Output,
    refresh: Duration,
    last: Option<Target>,
    next: Option<(Target, Instant)>,
    rendering: Option<Rendering>,
    current: Option<Submission>,
    connected: bool,

    // A flip or its revocation can precede the Vulkan completion fence.
    finishing: Vec<Image>,
}

// Only KMS acceptance creates a submission. An ordinary composed desktop
// may lend its successor one render slot, never another KMS submission.
enum Submission {
    Composed {
        image: Image,
        feedback: Vec<Feedback>,
        overlap: bool,
    },
    Direct(Target, Vec<Feedback>),
}

impl Submission {
    fn target(&self) -> Target {
        match self {
            Self::Composed { image, .. } => image.frame.target,
            Self::Direct(target, _) => *target,
        }
    }

    fn image(&self) -> Option<&Image> {
        match self {
            Self::Composed { image, .. } => Some(image),
            Self::Direct(..) => None,
        }
    }
}

struct Rendering {
    image: Image,
    feedback: Option<Vec<Feedback>>,
    speculative: bool,

    // Backpressure changes the next admission time, not GPU readiness.
    retry: Option<Instant>,
}

struct Image {
    frame: Frame,
    state: State,
}

enum State {
    First(Instant, Option<OwnedFd>),

    // Keep monitoring the same producer descriptor while KMS is busy.
    // Unlike an ordinary wake, it can be lent again at the retry deadline.
    Producer(Wake),

    // Timed fallback for a missing or early FD. Never re-arm a stale wake.
    Check(Instant),

    Fence(Wake),
    Ready,
}

impl Image {
    fn deadline(&self) -> Option<Instant> {
        match self.state {
            State::First(at, _) | State::Check(at) => Some(at),
            State::Producer(_) | State::Fence(_) | State::Ready => None,
        }
    }

    fn due(&self, now: Instant) -> bool {
        match &self.state {
            State::First(at, _) | State::Check(at) => now >= *at,
            State::Producer(wake) | State::Fence(wake) => wake.signaled.get(),
            State::Ready => false,
        }
    }

    fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &self.state {
            State::Producer(wake) | State::Fence(wake) => wake.poll_ready(cx),
            _ => Poll::Pending,
        }
    }

    fn producer(&self) -> Option<BorrowedFd<'_>> {
        match &self.state {
            State::First(_, Some(fd)) => Some(fd.as_fd()),
            State::Producer(wake) => Some(wake.source.as_fd()),
            _ => None,
        }
    }

    fn watch(&mut self, now: Instant, refresh: Duration) -> bool {
        let State::First(_, fence) = &mut self.state else {
            return false;
        };
        let Some(fd) = fence.take() else {
            return false;
        };
        // Failure to register a wake cannot undo an atomic commit. Fall
        // back to the same bounded fence checks as an early semaphore.
        self.state = match Wake::owned(fd) {
            Ok(wake) => State::Producer(wake),
            Err(_) => State::Check(recheck(now, self.frame.timings.submitted, refresh)),
        };
        true
    }

    fn check(&mut self, now: Instant, refresh: Duration) -> io::Result<bool> {
        if matches!(self.state, State::Ready) {
            return Ok(true);
        }
        if self.watch(now, refresh) {
            return Ok(false);
        }
        if self.frame.is_ready().map_err(io::Error::other)? {
            self.state = State::Ready;
            return Ok(true);
        }
        // A binary semaphore can signal just before the authoritative
        // fence. Do not re-arm an already readable semaphore in a loop.
        let first = matches!(self.state, State::First(..));
        self.state = State::Check(recheck(now, self.frame.timings.submitted, refresh));
        if first && let Some(fd) = self.frame.sync_file() {
            self.state = State::Fence(Wake::new(fd)?);
        }
        Ok(false)
    }
}

// Waiting a full refresh after submission already misses the next flip. Give
// a flight up to 16 timed checks in its first refresh, then only one per
// refresh while stalled. Even very short modes must yield to the reactor.
fn recheck(now: Instant, submitted: Instant, refresh: Duration) -> Instant {
    let interval = if now.duration_since(submitted) < refresh {
        refresh / 16
    } else {
        refresh
    };
    now + interval.max(Duration::from_micros(250))
}

impl Queue {
    pub fn new(output: lease::Output, refresh: Duration) -> Self {
        assert!(!refresh.is_zero());
        Self {
            output,
            refresh,
            last: None,
            next: None,
            rendering: None,
            current: None,
            connected: true,
            finishing: Vec::new(),
        }
    }

    /// Replace only an unsent plan. Preserve its first deadline so a stream of
    /// commits cannot keep moving the next repaint further into the future.
    pub fn schedule(&mut self, target: Target, deadline: Instant) -> io::Result<()> {
        if !self.connected
            || target.epoch != self.output.epoch
            || target.output != self.output.connector
            || target.generation != self.output.generation
            || self
                .last
                .is_some_and(|last| target.frame <= last.frame || target.revision < last.revision)
        {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "stale target"));
        }
        let deadline = self.next.map_or(deadline, |(_, old)| old.min(deadline));
        self.next = Some((target, deadline));
        self.last = Some(target);
        Ok(())
    }

    // A plan coalesced during scanout can still carry the previous
    // composition's refresh floor. Do not advance any other deadline.
    pub fn release_pacing(&mut self, until: Instant, now: Instant) {
        if let Some((_, deadline)) = &mut self.next
            && *deadline == until
        {
            *deadline = now;
        }
    }

    pub fn has_plan(&self) -> bool {
        self.next.is_some()
    }

    pub fn allow_overlap(&mut self) {
        let Some(Submission::Composed { overlap, .. }) = &mut self.current else {
            unreachable!("only an accepted composition can arm the next render")
        };
        *overlap = true;
    }

    pub fn hold(&mut self) {
        if let Some(Submission::Composed { overlap, .. }) = &mut self.current {
            *overlap = false;
        }
    }

    pub fn speculative(&self) -> Option<Target> {
        let slot = self.rendering.as_ref()?;
        (slot.speculative && slot.feedback.is_some()).then_some(slot.image.frame.target)
    }

    pub fn allows_overlap(&self) -> bool {
        matches!(
            self.current,
            Some(Submission::Composed { overlap: true, .. })
        )
    }

    fn can_render(&self) -> bool {
        self.rendering.is_none() && (self.current.is_none() || self.allows_overlap())
    }

    pub fn due(&self, now: Instant) -> Option<(Target, Instant)> {
        self.next
            .filter(|(_, deadline)| self.can_render() && now >= *deadline)
    }

    // A flip is the next useful wake while KMS owns the previous buffer.
    // A cancelled render, however, can retire independently of that flip.
    fn draining(&self) -> Option<&Rendering> {
        self.rendering
            .as_ref()
            .filter(|slot| self.current.is_none() || slot.feedback.is_none())
    }

    fn accepted(&self) -> impl Iterator<Item = &Image> {
        self.finishing
            .iter()
            .chain(self.current.as_ref().and_then(Submission::image))
    }

    // A configure barrier or a busy renderer may postpone a plan, but not
    // the completion of a previously accepted image on the same head.
    pub fn retirement_deadline(&self) -> Option<Instant> {
        self.accepted().filter_map(Image::deadline).min()
    }

    pub fn admission_deadline(&self) -> Option<Instant> {
        if self.can_render() {
            return self.next.map(|(_, deadline)| deadline);
        }
        let slot = self.draining()?;
        slot.retry.into_iter().chain(slot.image.deadline()).min()
    }

    /// The session races the earliest deadline across all heads against
    /// `poll_ready`, input and protocol traffic. Never wake on a blocked plan.
    pub fn deadline(&self) -> Option<Instant> {
        self.admission_deadline()
            .into_iter()
            .chain(self.retirement_deadline())
            .min()
    }

    pub fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let rendering = self.draining().map(|slot| &slot.image);
        super::any_ready(
            self.accepted()
                .chain(rendering)
                .map(|image| image.poll_ready(cx)),
        )
    }

    fn check_plan(&self, target: Target, deadline: Instant) -> io::Result<()> {
        // Only schedule can install a plan for this incarnation, and
        // disconnect clears it before any further submission.
        if !self.can_render() || self.next != Some((target, deadline)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unexpected frame",
            ));
        }
        Ok(())
    }

    /// Try the primary plane before rendering. A refusal leaves the same
    /// plan and feedback available for composition. The display owns the
    /// scanout read until replacement, independently of flip feedback.
    pub fn try_direct(
        &mut self,
        target: Target,
        deadline: Instant,
        feedback: &mut Vec<Feedback>,
        submit: impl FnOnce() -> io::Result<Option<FlipMode>>,
    ) -> io::Result<Option<FlipMode>> {
        self.check_plan(target, deadline)?;
        if self.current.is_some() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let Some(mode) = submit()? else {
            return Ok(None);
        };
        self.next = None;
        self.current = Some(Submission::Direct(target, std::mem::take(feedback)));
        Ok(Some(mode))
    }

    /// Bind feedback for precisely the content used by this frame. Include
    /// SHM/CPU copies too; `Frame::commits` describes only imported textures.
    pub fn submit(&mut self, mut frame: Frame, feedback: Vec<Feedback>) -> io::Result<()> {
        let fence = frame.take_scanout_fence();
        self.enqueue(frame, fence, feedback)
    }

    fn enqueue(
        &mut self,
        frame: Frame,
        fence: Option<OwnedFd>,
        feedback: Vec<Feedback>,
    ) -> io::Result<()> {
        self.check_plan(frame.target, frame.deadline)?;
        self.next = None;
        self.hold();
        let state = State::First(frame.timings.submitted, fence);
        self.rendering = Some(Rendering {
            image: Image { frame, state },
            feedback: Some(feedback),
            speculative: self.current.is_some(),
            retry: None,
        });
        Ok(())
    }

    /// Run at most one readiness check and one nonblocking display submission.
    /// `Ok(false)` from the display means temporary backpressure; `Err` is
    /// terminal for this frame. Call `Renderer::retire` after dispatch even on
    /// detached heads, independently of acceptance or flip confirmation.
    pub fn dispatch(
        &mut self,
        now: Instant,
        present: impl FnOnce(&Frame) -> io::Result<bool>,
    ) -> io::Result<Option<Target>> {
        self.dispatch_to(now, false, |frame, _| present(frame))
    }

    /// Only a native display can wait on a producer fence. A blocked
    /// successor, cancelled image or CPU consumer never gets this shortcut.
    pub fn dispatch_to(
        &mut self,
        now: Instant,
        native: bool,
        present: impl FnOnce(&Frame, Option<BorrowedFd<'_>>) -> io::Result<bool>,
    ) -> io::Result<Option<Target>> {
        if !self
            .draining()
            .is_some_and(|slot| slot.retry.is_some_and(|at| now >= at) || slot.image.due(now))
        {
            return Ok(None);
        }
        let slot = self.rendering.as_mut().unwrap();
        // Release GPU readers promptly without resubmitting before the
        // display deadline, even if the producer wakes immediately.
        slot.retry.take_if(|at| *at <= now);
        let waiting = slot.retry.is_some();
        let result = if !waiting
            && native
            && slot.feedback.is_some()
            && let Some(fd) = slot.image.producer()
        {
            let result = present(&slot.image.frame, Some(fd));
            slot.image.watch(now, self.refresh);
            result
        } else {
            match slot.image.check(now, self.refresh) {
                Ok(true) => {}
                Ok(false) => return Ok(None),
                Err(error) => {
                    slot.retry = None;
                    slot.feedback = None;
                    return Err(error);
                }
            }
            if waiting {
                return Ok(None);
            }
            if slot.feedback.is_none() {
                self.rendering = None;
                return Ok(None);
            }
            present(&slot.image.frame, None)
        };
        let target = slot.image.frame.target;
        match result {
            Ok(false) => {
                slot.retry = Some(now + self.refresh);
                Ok(None)
            }
            Err(error) => {
                self.failed(target);
                Err(error)
            }
            Ok(true) => {
                let slot = self.rendering.take().unwrap();
                self.current = Some(Submission::Composed {
                    image: slot.image,
                    feedback: slot.feedback.unwrap(),
                    overlap: false,
                });
                Ok(Some(target))
            }
        }
    }

    /// Observe GPU completion once, even if a flip or revocation has already
    /// consumed its receipt. The renderer owns the actual texture reads.
    pub fn retire(&mut self, now: Instant, mut completed: impl FnMut(&Frame)) -> io::Result<()> {
        let current = match &mut self.current {
            Some(Submission::Composed { image, .. }) => Some(image),
            _ => None,
        };
        for image in self.finishing.iter_mut().chain(current) {
            if image.due(now) && image.check(now, self.refresh)? {
                completed(&image.frame);
            }
        }
        self.finishing
            .retain(|image| !matches!(image.state, State::Ready));
        Ok(())
    }

    fn release(&mut self) {
        if let Some(Submission::Composed { image, .. }) = self.current.take()
            && !matches!(image.state, State::Ready)
        {
            self.finishing.push(image);
        }
    }

    pub fn submitted_frame(&self) -> Option<&Frame> {
        Some(&self.current.as_ref()?.image()?.frame)
    }

    #[cfg(feature = "test-input")]
    pub fn awaiting_gpu(&self) -> bool {
        self.current
            .as_ref()
            .and_then(Submission::image)
            .is_some_and(|image| !matches!(image.state, State::Ready))
    }

    pub fn submitted(&self) -> Option<Target> {
        self.current.as_ref().map(Submission::target)
    }

    /// GPU completion, frame callbacks and successful atomic submission are
    /// not evidence of presentation. Only an exact flip supplies that evidence.
    pub fn flipped(&mut self, target: Target, head: &Output, mut stamp: Stamp) -> bool {
        let (feedback, direct) = match &mut self.current {
            Some(Submission::Direct(id, feedback)) if *id == target => (feedback, true),
            Some(Submission::Composed {
                image, feedback, ..
            }) if image.frame.target == target => (feedback, false),
            _ => return false,
        };
        stamp.flags.set(Kind::ZeroCopy, direct);
        for token in feedback.drain(..) {
            token.presented(head, stamp, self.refresh);
        }
        self.release();
        true
    }

    /// Cancel unsent, submitted or display-rejected work by full identity.
    /// Keep an unfinished GPU fence armed but never dispatch it to the display.
    pub fn failed(&mut self, target: Target) -> bool {
        if self.next.is_some_and(|(plan, _)| plan == target) {
            self.next = None;
            return true;
        }
        if let Some(slot) = &mut self.rendering
            && slot.image.frame.target == target
        {
            slot.retry = None;
            if matches!(slot.image.state, State::Ready) {
                self.rendering = None;
                return true;
            }
            return slot.feedback.take().is_some();
        }
        if self.submitted() != Some(target) {
            return false;
        }
        // A successor may contain damage relative to this exact image.
        // Retire its fence but never send it after losing the predecessor.
        if let Some(next) = self.speculative() {
            self.failed(next);
        }
        self.release();
        true
    }

    /// After display teardown, keep polling the detached queue until idle.
    pub fn disconnect(&mut self) {
        self.connected = false;
        self.next = None;
        self.release();
        if let Some(slot) = &self.rendering {
            self.failed(slot.image.frame.target);
        }
    }

    pub fn is_idle(&self) -> bool {
        self.next.is_none()
            && self.rendering.is_none()
            && self.current.is_none()
            && self.finishing.is_empty()
    }
}
