//! During unplug, a key up can precede removal of its input source. Only a
//! release action or approval waits for reconciliation. Client ups are
//! immediate.

use std::time::Instant;

use smithay::reexports::wayland_server::Resource;
use smithay::utils::Serial;
use yambaru_core::control::Lifetime;

use super::State;
use crate::native;
use crate::session::REFRESH;
use crate::session::keyboard::Release;
use crate::session::shell::mapped;

#[cfg(test)]
mod tests;

#[derive(PartialEq)]
enum Focus {
    Background,
    Surface(Option<Serial>, Option<Lifetime>),
}

pub(super) struct Pending {
    command: Release,
    source: native::Release,
    focus: Focus,
    due: Instant,
}

impl State {
    fn release_focus(&self) -> Option<Focus> {
        let Some(surface) = self.keyboard.current_focus() else {
            return Some(Focus::Background);
        };
        if !surface.is_alive() || !mapped(&surface) {
            return None;
        }
        let placement = if self.workspaces.is_some() {
            Some(self.activation_source(&surface)?)
        } else {
            None
        };
        Some(Focus::Surface(self.keyboard.last_enter(), placement))
    }

    pub(super) fn queue_release(
        &mut self,
        command: Release,
        source: native::Release,
        now: Instant,
    ) {
        // Every new physical down settles the preceding batch first. The
        // queue therefore holds at most one command per previously held key.
        if let Some(focus) = self.release_focus() {
            self.keys.releases.push_back(Pending {
                command,
                source,
                focus,
                due: now + REFRESH,
            });
        }
    }

    pub(super) fn reconcile_releases(&mut self) {
        // Focus changes discard the whole batch, including a transient
        // takeover. Check clears and replacement placements outside seat locks.
        if let Some(first) = self.keys.releases.front()
            && self.release_focus().as_ref() != Some(&first.focus)
        {
            self.keys.releases.clear();
        }
    }

    pub(in crate::session) fn revoke_key(&mut self, device: u64, code: u32) {
        self.cancel_dialog();
        if self.keys.policy.accepts(device, code, false) {
            self.keys.global.release(Some(code));
        }
        self.keys.policy.revoke(device, code);
        self.keys
            .releases
            .retain(|r| !r.command.matches(device, code));
        if self.keys.releases.is_empty() && self.keys.policy.pending() {
            self.sync_keyboard();
        }
    }

    pub(in crate::session) fn release_deadline(&self) -> Option<Instant> {
        self.keys
            .releases
            .front()
            .map(|r| r.due)
            .into_iter()
            .chain(self.assistance.release_deadline())
            .chain(self.recent_release().map(|(due, _)| due))
            .chain(self.switch_release().map(|_| self.started))
            .min()
    }

    pub(in crate::session) fn settle_releases(
        &mut self,
        now: Instant,
        force: bool,
        mut live: impl FnMut(native::Release) -> bool,
    ) {
        if !force {
            self.settle_assistance(now, &mut live);
        }
        if !force && let Some(source) = self.switch_release() {
            if live(source) {
                self.enter_switch();
            } else {
                self.cancel_dialog();
            }
        }
        if let Some((due, source)) = self.recent_release()
            && (force || due <= now)
        {
            if live(source) {
                self.authorize_recent(Some(source));
            } else {
                self.cancel_dialog();
            }
        }
        while self
            .keys
            .releases
            .front()
            .is_some_and(|next| force || next.due <= now)
        {
            // Recheck after each action: a workspace command can change focus,
            // activate a grab or enter overview and discard the rest.
            let gate = self.prepare_keys();
            let Some(next) = self.keys.releases.pop_front() else {
                break;
            };
            if live(next.source)
                && let Some(action) = next.command.commit(gate)
            {
                self.shortcut(action, None);
            }
            self.sync_keyboard();
        }
    }
}
