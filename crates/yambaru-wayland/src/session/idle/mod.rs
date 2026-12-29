//! One active seat, driven by the session's existing Compio deadline. Public
//! notifications and the trusted lock policy have independent intervals.

mod protocol;
mod visibility;

use std::collections::HashMap;
use std::io;
use std::time::{Duration, Instant};

use wayland_protocols::ext::idle_notify::v1::server::ext_idle_notification_v1::ExtIdleNotificationV1 as Notification;

use super::{Session, State};

#[derive(Default)]
pub(super) struct Idle {
    phase: Phase,
    watches: HashMap<Notification, Timer>,
    inhibitors: usize,
    pub(super) presenting: bool,
    lock: Option<Timer>,
}

#[derive(Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Disabled,
    Paused,
    Running,
}

struct Timer {
    timeout: Duration,
    due: Option<Instant>,
}

impl Timer {
    fn new(now: Instant, timeout: Duration) -> Self {
        Self {
            timeout,
            due: Some(now + timeout),
        }
    }

    fn expire(&mut self, now: Instant) -> bool {
        self.due.take_if(|at| *at <= now).is_some()
    }

    fn restart(&mut self, now: Instant) -> bool {
        self.due.replace(now + self.timeout).is_none()
    }
}

impl Session {
    /// Explicit seat-wide pause, independent of visible app inhibitors.
    pub fn presenting(&self) -> bool {
        self.state.idle.presenting
    }

    /// Set the trusted desktop's automatic lock delay. Disabling it does not
    /// release a lock or cancel any client's independent idle notification.
    /// A configured delay must be positive and fit within `u32::MAX` seconds.
    pub fn set_idle_lock(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        let idle = &mut self.state.idle;
        if idle.phase == Phase::Disabled {
            return Err(io::ErrorKind::Unsupported.into());
        }
        if timeout.is_some_and(|delay| {
            delay.is_zero() || delay > Duration::from_secs(u64::from(u32::MAX))
        }) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid idle lock delay",
            ));
        }
        if idle.lock.as_ref().map(|timer| timer.timeout) != timeout {
            idle.lock = timeout.map(|delay| Timer::new(Instant::now(), delay));
        }
        Ok(())
    }

    /// Return the active seat's trusted lock deadline, excluding client idle
    /// notifications. Inhibition reflects the last dispatch. A deadline that
    /// has passed remains visible until dispatch handles it.
    pub fn idle_lock_deadline(&self) -> Option<Instant> {
        let state = &self.state;
        if state.idle.phase != Phase::Running || !state.idle_active() {
            return None;
        }
        state.idle.lock.as_ref()?.due
    }

    /// Backdate an armed CPU-headless lock timer and return its deadline.
    /// The next dispatch still decides whether to lock. This neither simulates
    /// seat activity nor changes any client's idle notification.
    #[cfg(feature = "test-input")]
    pub fn backdate_idle_lock(&mut self) -> io::Result<Instant> {
        if self.native.is_some() || self.nested.is_some() || self.gpu.is_some() || self.synchronous
        {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let state = &mut self.state;
        if state.idle.phase != Phase::Running || !state.idle_active() || state.idle_inhibited() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let timer = state
            .idle
            .lock
            .as_mut()
            .filter(|timer| timer.due.is_some())
            .ok_or(io::ErrorKind::InvalidInput)?;
        let start = state
            .started
            .checked_sub(timer.timeout)
            .ok_or(io::ErrorKind::InvalidInput)?;
        timer.restart(start);
        Ok(timer.due.expect("restart arms the idle lock timer"))
    }
}

impl State {
    pub(super) fn enable_idle(&mut self) {
        protocol::install(&self.display);
        self.idle.phase = Phase::Paused;
    }

    pub(super) fn set_presenting(&mut self, presenting: bool) {
        if self.idle.presenting != presenting {
            self.cancel_corner();
            self.idle.presenting = presenting;
            self.dirty = true;
        }
    }

    fn idle_active(&self) -> bool {
        self.idle.phase != Phase::Disabled
            && self.workspaces.is_some()
            && self.keyboard_active
            && !self.heads.is_empty()
            && !self.locked()
    }

    // Only genuine seat ingress calls this. A commit, a change in visibility,
    // or a synthetic release on device loss must never wake an idle client.
    pub(super) fn activity(&mut self, now: Instant) {
        if !self.idle_active() {
            return;
        }
        for (notification, timer) in &mut self.idle.watches {
            if timer.restart(now) {
                notification.resumed();
            }
        }
        if let Some(timer) = &mut self.idle.lock {
            timer.restart(now);
        }
    }

    pub(super) fn idle_deadline(&self) -> Option<Instant> {
        if self.idle.phase != Phase::Running || !self.idle_active() {
            return None;
        }
        self.idle
            .watches
            .values()
            .chain(&self.idle.lock)
            .filter_map(|timer| timer.due)
            .min()
    }

    // Sample confirmed visibility after painting and before flushing clients.
    // Return one request to the same trusted path used by the lock shortcut.
    pub(super) fn dispatch_idle(&mut self, now: Instant) -> bool {
        if self.idle.phase == Phase::Disabled {
            return false;
        }
        if !self.idle_active() || self.idle_inhibited() {
            self.idle.phase = Phase::Paused;
            return false;
        }
        if self.idle.phase == Phase::Paused {
            self.idle.phase = Phase::Running;
            // Unlock, reactivation and inhibitor withdrawal start a fresh
            // interval, but only real activity may resume an idled watch.
            for timer in self
                .idle
                .watches
                .values_mut()
                .filter(|timer| timer.due.is_some())
            {
                timer.restart(now);
            }
            if let Some(timer) = &mut self.idle.lock {
                timer.restart(now);
            }
        }
        for (notification, timer) in &mut self.idle.watches {
            if timer.expire(now) {
                notification.idled();
            }
        }
        self.idle
            .lock
            .as_mut()
            .is_some_and(|timer| timer.expire(now))
    }
}
