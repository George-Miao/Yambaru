//! One queue per output incarnation. The session stages layers and pacing
//! callbacks only when due, and publishes them only after a matching flip.
//! A renderer flight owns its texture reads independently of these handles.

use std::cell::Cell;
use std::io;
use std::os::fd::{BorrowedFd, OwnedFd};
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
        Ok(Self {
            source: PollFd::new(fd.try_clone_to_owned()?)?,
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
}

// Only KMS acceptance creates a submission. An ordinary composed desktop
// may lend its successor one render slot, never another KMS submission.
enum Submission {
    Composed {
        frame: Frame,
        feedback: Vec<Feedback>,
        overlap: bool,
    },
    Direct(Target, Vec<Feedback>),
}

impl Submission {
    fn target(&self) -> Target {
        match self {
            Self::Composed { frame, .. } => frame.target,
            Self::Direct(target, _) => *target,
        }
    }
}

struct Rendering {
    frame: Frame,
    feedback: Option<Vec<Feedback>>,
    state: State,
    speculative: bool,
}

impl Rendering {
    fn dispatchable(&self, now: Instant) -> bool {
        match &self.state {
            State::First(at) | State::Check(at) | State::Retry(at) => now >= *at,
            State::Fence(wake) => wake.signaled.get(),
        }
    }

    fn wait(&mut self, now: Instant, refresh: Duration) -> io::Result<()> {
        // A binary semaphore can signal just before the authoritative
        // fence. Do not re-arm an already readable semaphore in a loop.
        let first = matches!(self.state, State::First(_));
        self.state = State::Check(recheck(now, self.frame.timings.submitted, refresh));
        if first && let Some(fd) = self.frame.sync_file() {
            self.state = State::Fence(Wake::new(fd)?);
        }
        Ok(())
    }
}

enum State {
    First(Instant),
    // Timed fallback for a missing or early FD. Never re-arm a stale wake.
    Check(Instant),
    Fence(Wake),
    // No second GPU submission if KMS temporarily declines the ready image.
    Retry(Instant),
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
        (slot.speculative && slot.feedback.is_some()).then_some(slot.frame.target)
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

    /// The session races the earliest deadline across all heads against
    /// `poll_ready`, input and protocol traffic. Never wake on a blocked plan.
    pub fn deadline(&self) -> Option<Instant> {
        if self.can_render() {
            return self.next.map(|(_, deadline)| deadline);
        }
        match &self.draining()?.state {
            State::First(at) | State::Check(at) | State::Retry(at) => Some(*at),
            State::Fence(_) => None,
        }
    }

    pub fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if let Some(slot) = self.draining()
            && let State::Fence(wake) = &slot.state
        {
            return wake.poll_ready(cx);
        }
        Poll::Pending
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
    pub fn submit(&mut self, frame: Frame, feedback: Vec<Feedback>) -> io::Result<()> {
        self.check_plan(frame.target, frame.deadline)?;
        self.next = None;
        self.hold();
        self.rendering = Some(Rendering {
            state: State::First(frame.timings.submitted),
            frame,
            feedback: Some(feedback),
            speculative: self.current.is_some(),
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
        // Taking the slot makes every terminal error discard exactly once.
        if !self.draining().is_some_and(|slot| slot.dispatchable(now)) {
            return Ok(None);
        }
        let mut slot = self.rendering.take().unwrap();
        if !matches!(slot.state, State::Retry(_))
            && !slot.frame.is_ready().map_err(io::Error::other)?
        {
            // Even an FD registration error must leave a retirement deadline.
            let result = slot.wait(now, self.refresh);
            self.rendering = Some(slot);
            result?;
            return Ok(None);
        }
        let Some(feedback) = slot.feedback else {
            return Ok(None);
        };
        if !present(&slot.frame)? {
            slot.feedback = Some(feedback);
            slot.state = State::Retry(now + self.refresh);
            self.rendering = Some(slot);
            return Ok(None);
        }
        let target = slot.frame.target;
        self.current = Some(Submission::Composed {
            frame: slot.frame,
            feedback,
            overlap: false,
        });
        Ok(Some(target))
    }

    pub fn submitted_frame(&self) -> Option<&Frame> {
        match self.current.as_ref()? {
            Submission::Composed { frame, .. } => Some(frame),
            _ => None,
        }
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
                frame, feedback, ..
            }) if frame.target == target => (feedback, false),
            _ => return false,
        };
        stamp.flags.set(Kind::ZeroCopy, direct);
        for token in feedback.drain(..) {
            token.presented(head, stamp, self.refresh);
        }
        self.current = None;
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
            && slot.frame.target == target
        {
            if matches!(slot.state, State::Retry(_)) {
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
        self.current = None;
        true
    }

    /// After display teardown, keep polling the detached queue until idle.
    pub fn disconnect(&mut self) {
        self.connected = false;
        self.next = None;
        self.current = None;
        if let Some(slot) = &self.rendering {
            self.failed(slot.frame.target);
        }
    }

    pub fn is_idle(&self) -> bool {
        self.next.is_none() && self.rendering.is_none() && self.current.is_none()
    }
}
