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
    current: Option<Submission>,
    connected: bool,
}

// Only rendering can require a fence or survive cancellation. Both other
// variants have already been accepted by KMS and wait solely for a flip.
enum Submission {
    Rendering(Rendering),
    Composed(Frame, Vec<Feedback>),
    Direct(Target, Vec<Feedback>),
}

impl Submission {
    fn target(&self) -> Target {
        match self {
            Self::Rendering(slot) => slot.frame.target,
            Self::Composed(frame, _) => frame.target,
            Self::Direct(target, _) => *target,
        }
    }

    fn dispatchable(&self, now: Instant) -> bool {
        let Self::Rendering(slot) = self else {
            return false;
        };
        match &slot.state {
            State::First(at) | State::Check(at) | State::Retry(at) => now >= *at,
            State::Fence(wake) => wake.signaled.get(),
        }
    }
}

struct Rendering {
    frame: Frame,
    feedback: Option<Vec<Feedback>>,
    state: State,
}

impl Rendering {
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

    pub fn due(&self, now: Instant) -> Option<(Target, Instant)> {
        self.next
            .filter(|(_, deadline)| self.current.is_none() && now >= *deadline)
    }

    /// The session races the earliest deadline across all heads against
    /// `poll_ready`, input and protocol traffic. Never wake on a blocked plan.
    pub fn deadline(&self) -> Option<Instant> {
        match &self.current {
            None => self.next.map(|(_, deadline)| deadline),
            Some(Submission::Rendering(slot)) => match &slot.state {
                State::First(at) | State::Check(at) | State::Retry(at) => Some(*at),
                State::Fence(_) => None,
            },
            Some(Submission::Composed(..) | Submission::Direct(..)) => None,
        }
    }

    pub fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if let Some(Submission::Rendering(slot)) = &self.current
            && let State::Fence(wake) = &slot.state
        {
            return wake.poll_ready(cx);
        }
        Poll::Pending
    }

    fn check_plan(&self, target: Target, deadline: Instant) -> io::Result<()> {
        // Only schedule can install a plan for this incarnation, and
        // disconnect clears it before any further submission.
        if self.current.is_some() || self.next != Some((target, deadline)) {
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
        self.current = Some(Submission::Rendering(Rendering {
            state: State::First(frame.timings.submitted),
            frame,
            feedback: Some(feedback),
        }));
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
        let Some(Submission::Rendering(mut slot)) =
            self.current.take_if(|slot| slot.dispatchable(now))
        else {
            return Ok(None);
        };
        if !matches!(slot.state, State::Retry(_))
            && !slot.frame.is_ready().map_err(io::Error::other)?
        {
            // Even an FD registration error must leave a retirement deadline.
            let result = slot.wait(now, self.refresh);
            self.current = Some(Submission::Rendering(slot));
            result?;
            return Ok(None);
        }
        let Some(feedback) = slot.feedback else {
            return Ok(None);
        };
        if !present(&slot.frame)? {
            slot.feedback = Some(feedback);
            slot.state = State::Retry(now + self.refresh);
            self.current = Some(Submission::Rendering(slot));
            return Ok(None);
        }
        let target = slot.frame.target;
        self.current = Some(Submission::Composed(slot.frame, feedback));
        Ok(Some(target))
    }

    pub fn submitted_frame(&self) -> Option<&Frame> {
        match self.current.as_ref()? {
            Submission::Composed(frame, _) => Some(frame),
            _ => None,
        }
    }

    pub fn submitted(&self) -> Option<Target> {
        let slot = self.current.as_ref()?;
        match slot {
            Submission::Rendering(_) => None,
            _ => Some(slot.target()),
        }
    }

    /// GPU completion, frame callbacks and successful atomic submission are
    /// not evidence of presentation. Only an exact flip supplies that evidence.
    pub fn flipped(&mut self, target: Target, head: &Output, mut stamp: Stamp) -> bool {
        let (feedback, direct) = match &mut self.current {
            Some(Submission::Direct(id, feedback)) if *id == target => (feedback, true),
            Some(Submission::Composed(frame, feedback)) if frame.target == target => {
                (feedback, false)
            }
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
        let Some(slot) = &mut self.current else {
            return false;
        };
        if slot.target() != target {
            return false;
        }
        if let Submission::Rendering(slot) = slot
            && !matches!(slot.state, State::Retry(_))
        {
            return slot.feedback.take().is_some();
        }
        self.current = None;
        true
    }

    /// After display teardown, keep polling the detached queue until idle.
    pub fn disconnect(&mut self) {
        self.connected = false;
        self.next = None;
        if let Some(slot) = &self.current {
            self.failed(slot.target());
        }
    }

    pub fn is_idle(&self) -> bool {
        self.next.is_none() && self.current.is_none()
    }
}
