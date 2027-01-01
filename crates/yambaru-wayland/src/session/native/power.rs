//! Standby changes scanout power, not the seat or workspace topology. Count
//! only time under confirmed cover. Drain previously accepted frames before
//! stopping the controllers, even if the locker continues to animate.

use std::io;
use std::time::{Duration, Instant};

use super::{Native, Session};

pub(super) struct Standby {
    delay: Duration,
    phase: Phase,
}

enum Phase {
    Disarmed,
    Counting(Instant),
    Draining,
    // A driver rejection must not turn into a modeset loop.
    Rejected,
}

impl Standby {
    fn deadline(&self) -> Option<Instant> {
        match self.phase {
            Phase::Counting(at) => Some(at),
            _ => None,
        }
    }

    fn due(&mut self, now: Instant) -> bool {
        match self.phase {
            Phase::Disarmed => self.phase = Phase::Counting(now + self.delay),
            Phase::Counting(at) if now >= at => self.phase = Phase::Draining,
            _ => {}
        }
        matches!(self.phase, Phase::Draining)
    }

    // Cancelling a drain must also replay any damage coalesced while waiting.
    pub(super) fn reset(&mut self) -> bool {
        matches!(
            std::mem::replace(&mut self.phase, Phase::Disarmed),
            Phase::Draining
        )
    }
}

impl Native {
    pub(in crate::session) fn sleeping(&self) -> bool {
        self.display.sleeping()
    }

    pub(in crate::session) fn paused(&self) -> bool {
        self.sleeping()
            || self
                .standby
                .as_ref()
                .is_some_and(|timer| matches!(timer.phase, Phase::Draining))
    }

    pub(in crate::session) fn deadline(&self) -> Option<Instant> {
        self.display
            .disable_deadline()
            .or_else(|| self.standby.as_ref()?.deadline())
            .into_iter()
            .chain(self.mirror_deadline())
            .min()
    }
}

impl Session {
    /// Optional display power timeout measured from confirmed lock coverage
    /// or the last real input under lock. Does not initiate a session lock.
    pub fn set_lock_display_off(&mut self, delay: Option<Duration>) -> io::Result<()> {
        let native = self
            .native
            .as_mut()
            .filter(|_| self.state.desktop())
            .ok_or(io::ErrorKind::Unsupported)?;
        if delay.is_some_and(|t| t.is_zero() || t > Duration::from_secs(86_400)) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        if native.standby.as_ref().map(|timer| timer.delay) != delay {
            self.state.dirty |= native.paused();
            native.display.wake();
            native.standby = delay.map(|delay| Standby {
                delay,
                phase: Phase::Disarmed,
            });
        }
        Ok(())
    }

    pub(in crate::session) fn dispatch_standby(&mut self, now: Instant) {
        let covered =
            self.native.as_ref().is_some_and(|n| n.standby.is_some()) && self.lock_covered();
        let Some(native) = self.native.as_deref_mut() else {
            return;
        };
        let Some(timer) = &mut native.standby else {
            return;
        };
        if native.display.sleeping() {
            // Includes authenticated unlock, lost locker and new coverage
            // requirements. Never wait for a key to display the replacement.
            if !covered {
                native.display.wake();
            }
            return;
        }
        let Some(input) = native
            .input
            .as_ref()
            .filter(|input| covered && input.keys_down() == 0 && input.buttons_down() == 0)
        else {
            self.state.dirty |= timer.reset();
            return;
        };
        if !timer.due(now)
            || !input.drained()
            || self.gpu.as_ref().is_some_and(|gpu| !gpu.outputs_idle())
            || native
                .screens
                .iter()
                .any(|screen| !screen.idle(&self.state))
        {
            return;
        }
        match native.display.standby() {
            Ok(()) => timer.phase = Phase::Disarmed,
            Err(error) => {
                timer.phase = Phase::Rejected;
                self.state.dirty = true;
                eprintln!("Could not put locked displays in standby: {error}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standby_waits_for_a_fresh_interval_after_activity_and_does_not_poll_a_busy_head() {
        let delay = Duration::from_secs(7);
        let mut timer = Standby {
            delay,
            phase: Phase::Disarmed,
        };
        let start = Instant::now();
        assert!(!timer.due(start));
        assert_eq!(timer.deadline(), Some(start + delay));
        assert!(!timer.due(start + delay / 2));
        assert!(!timer.reset());
        let resumed = start + delay / 2;
        assert!(!timer.due(resumed));
        assert!(!timer.due(start + delay));
        assert!(timer.due(resumed + delay));
        assert_eq!(timer.deadline(), None);
        assert!(timer.reset());
        assert!(!timer.due(resumed + delay));
        assert_eq!(timer.deadline(), Some(resumed + delay * 2));
    }
}
