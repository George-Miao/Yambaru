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
use yambaru_render::lease;
use yambaru_render::{Frame, Target};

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

struct Submission {
    frame: Frame,
    feedback: Option<Vec<Feedback>>,
    state: State,
}

enum State {
    First(Instant),
    // Timed fallback for a missing or early FD. Never re-arm a stale wake.
    Check(Instant),
    Fence(Wake),
    // No second GPU submission if KMS temporarily declines the ready image.
    Retry(Instant),
    Flip,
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

    pub fn due(&self, now: Instant) -> Option<(Target, Instant)> {
        self.next
            .filter(|(_, deadline)| self.current.is_none() && now >= *deadline)
    }

    /// The session races the earliest deadline across all heads against
    /// `poll_ready`, input and protocol traffic. Never wake on a blocked plan.
    pub fn deadline(&self) -> Option<Instant> {
        match self.current.as_ref().map(|slot| &slot.state) {
            None => self.next.map(|(_, deadline)| deadline),
            Some(State::First(at) | State::Check(at) | State::Retry(at)) => Some(*at),
            Some(State::Fence(_) | State::Flip) => None,
        }
    }

    pub fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.current.as_ref().map(|slot| &slot.state) {
            Some(State::Fence(wake)) => wake.poll_ready(cx),
            _ => Poll::Pending,
        }
    }

    /// Bind feedback for precisely the content used by this frame. Include
    /// SHM/CPU copies too; `Frame::commits` describes only imported textures.
    pub fn submit(&mut self, frame: Frame, feedback: Vec<Feedback>) -> io::Result<()> {
        if self.current.is_some() || self.next != Some((frame.target, frame.deadline)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unexpected frame",
            ));
        }
        self.next = None;
        self.current = Some(Submission {
            state: State::First(frame.timings.submitted),
            frame,
            feedback: Some(feedback),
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
        let Some(slot) = self.current.as_ref() else {
            return Ok(None);
        };
        match &slot.state {
            State::First(at) | State::Check(at) | State::Retry(at) if now < *at => return Ok(None),
            State::Fence(wake) if !wake.signaled.get() => return Ok(None),
            State::Flip => return Ok(None),
            _ => (),
        }
        // Taking the slot makes every terminal error discard exactly once.
        let mut slot = self.current.take().unwrap();
        if !matches!(slot.state, State::Retry(_))
            && !slot.frame.is_ready().map_err(io::Error::other)?
        {
            // A binary semaphore can signal just before the authoritative
            // fence. Do not re-arm an already readable semaphore in a loop.
            let wake = if matches!(slot.state, State::First(_)) {
                slot.frame.sync_file().map(Wake::new).transpose()
            } else {
                Ok(None)
            };
            slot.state = State::Check(recheck(now, slot.frame.timings.submitted, self.refresh));
            // Even an FD registration error must leave a retirement deadline.
            self.current = Some(slot);
            if let Some(wake) = wake? {
                self.current.as_mut().unwrap().state = State::Fence(wake);
            }
            return Ok(None);
        }
        if slot.feedback.is_none() {
            return Ok(None);
        }
        let accepted = present(&slot.frame)?;
        slot.state = if accepted {
            State::Flip
        } else {
            State::Retry(now + self.refresh)
        };
        let target = accepted.then_some(slot.frame.target);
        self.current = Some(slot);
        Ok(target)
    }

    pub fn submitted_frame(&self) -> Option<&Frame> {
        let slot = self.current.as_ref()?;
        matches!(slot.state, State::Flip).then_some(&slot.frame)
    }

    pub fn submitted(&self) -> Option<Target> {
        self.submitted_frame().map(|frame| frame.target)
    }

    /// GPU completion, frame callbacks and successful atomic submission are
    /// not evidence of presentation. Only an exact flip supplies that evidence.
    pub fn flipped(&mut self, target: Target, head: &Output, stamp: Stamp) -> bool {
        if self.submitted() != Some(target) {
            return false;
        }
        let slot = self.current.take().unwrap();
        for feedback in slot.feedback.unwrap() {
            feedback.presented(head, stamp, self.refresh);
        }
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
        if slot.frame.target != target || slot.feedback.is_none() {
            return false;
        }
        if matches!(slot.state, State::Flip | State::Retry(_)) {
            self.current = None;
        } else {
            slot.feedback = None;
        }
        true
    }

    /// After display teardown, keep polling the detached queue until idle.
    pub fn disconnect(&mut self) {
        self.connected = false;
        self.next = None;
        if let Some(slot) = &self.current {
            self.failed(slot.frame.target);
        }
    }

    pub fn is_idle(&self) -> bool {
        self.next.is_none() && self.current.is_none()
    }
}
