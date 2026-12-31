use std::collections::VecDeque;
use std::time::Instant;

use smithay::backend::input::KeyState;
use smithay::input::keyboard::KeyboardTarget;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::SERIAL_COUNTER;

use super::inhibit::Inhibition;
use super::release::Pending;
use super::shortcuts::Global;
use super::{State, Trigger};
use crate::native;
use crate::session::Session;
use crate::session::ime::ImeKeyboard;
use crate::session::keyboard::{
    Action, ESC, Gate, Guide, Masks, Mode, Policy, Prepared, Request, Route, Scope, Status,
};

#[derive(Default)]
pub(in crate::session) struct Keys {
    pub(in crate::session) host: bool,
    pub(in crate::session) host_escape: Option<bool>,
    pub(super) policy: Policy<ImeKeyboard>,
    pub(super) global: Global,
    pub(super) inhibition: Inhibition,
    pub(super) releases: VecDeque<Pending>,
    requests: VecDeque<Request>,
    physical: bool,
}

impl Keys {
    pub(super) fn physical_chord(&self) -> bool {
        self.physical && self.policy.first_held().is_some()
    }

    pub(in crate::session) fn status(&self) -> Status<'_> {
        self.policy.status()
    }

    pub(in crate::session) fn active_guide(&self, group: u32) -> Option<Guide> {
        (!self.policy.pending()).then(|| self.policy.guide(group))
    }

    pub(in crate::session) fn active_mode(&self, group: u32, name: &str) -> Option<Mode> {
        if self.policy.pending() {
            return None;
        }
        self.policy.mode(group, name)
    }

    pub(in crate::session) fn can_restore_minimized(&self) -> bool {
        self.policy.can_restore_minimized()
    }

    pub(in crate::session) fn can_recover_scratchpad(&self) -> bool {
        self.policy.can_recover_scratchpad()
    }

    pub(in crate::session) fn cancel_terminal_requests(&mut self) {
        self.requests
            .retain(|request| !matches!(request, Request::ReplaceTerminal { .. }));
    }

    pub(in crate::session) fn request(&mut self, request: Request) -> bool {
        // Limit the work between dispatches, reserving a final quit even
        // when a burst of presses has exhausted the spawn budget.
        const SPAWNS: usize = 16;
        if matches!(self.requests.back(), Some(Request::Quit))
            || (self.requests.len() >= SPAWNS && request != Request::Quit)
        {
            return false;
        }
        self.requests.push_back(request);
        true
    }
}

impl Session {
    /// Drain committed host actions after dispatch. A reload never changes
    /// the arguments owned by a queued launch.
    pub fn take_desktop_request(&mut self) -> Option<Request> {
        self.state.keys.requests.pop_front()
    }
}

impl State {
    pub(in crate::session) const KEY_F12: u32 = 88;

    pub(in crate::session) fn shortcuts_inhibited(&self) -> bool {
        self.keys.inhibition.active()
    }

    pub(in crate::session) fn init_keyboard(&mut self) {
        let keyboard = self.keyboard.clone();
        self.keys.policy = keyboard.with_xkb_state(self, |ctx| Policy::new(&ctx));
    }

    pub(in crate::session) fn install_keyboard(&mut self, prepared: Prepared) {
        self.interrupt_assistance();
        self.cancel_menu();
        // The replacement can remove the only shortcut for ending a pause.
        self.set_presenting(false);
        // Invalidate pending offers before the replacement map can be
        // deferred behind an old, still held modifier.
        self.revoke_global_shortcuts();
        self.keys.policy.install(prepared);
        self.sync_keyboard();
    }

    pub(in crate::session) fn keyboard_repeat(&self) -> (i32, i32) {
        self.keys.policy.repeat()
    }

    pub(in crate::session) fn forget_keyboard(&mut self, root: u64) {
        self.keys.policy.forget(root);
    }

    pub(in crate::session) fn desktop_keys_open(&self) -> bool {
        !self.keys.policy.pending()
            && matches!(
                self.keyboard_gate(self.shortcuts_inhibited()),
                Gate::Open(Scope::Desktop)
            )
    }

    pub(in crate::session) fn corner_keys_ready(&self) -> bool {
        self.keys.policy.first_held().is_none()
            && self.keys.releases.is_empty()
            && self.desktop_keys_open()
    }

    pub(in crate::session) fn interrupt_assistance(&mut self) {
        self.revoke_assistance();
        self.keys.physical = false;
    }

    pub(in crate::session) fn suppress_shortcuts(&mut self) {
        self.interrupt_assistance();
        self.cancel_corner();
        self.keys.releases.clear();
        self.keys.global.release(None);
        self.keys.policy.suppress();
    }

    // Never enter the keyboard from a SeatHandler callback. In particular,
    // clear and popup ungrab can change focus without a focus_changed call.
    pub(in crate::session) fn sync_keyboard(&mut self) {
        if self.keys.host || self.locked() {
            return;
        }
        self.sync_inhibition();
        self.sync_layout();
        if !self.keys.releases.is_empty()
            || self.keys.policy.pending()
            || self.keys.policy.first_held().is_some()
        {
            self.prepare_keys();
        }
    }

    pub(super) fn prepare_keys(&mut self) -> Gate {
        let gate = self.keyboard_gate(self.shortcuts_inhibited());
        if !matches!(gate, Gate::Open(_)) {
            self.suppress_shortcuts();
        } else {
            self.reconcile_releases();
        }
        if self.keys.releases.is_empty()
            && self.keys.policy.pending()
            && !matches!(gate, Gate::Block | Gate::BlockedDesktop | Gate::Scratchpad)
        {
            // A one-shot modifier or group can outlive every physical key.
            let masks = self.keyboard.clone().with_xkb_state(self, Masks::read);
            if let Some(update) = self.keys.policy.apply(!self.captured(), masks) {
                update.apply(self);
                self.sync_layout();
                self.refresh_ime_keyboard();
            }
            // Binding-only replacements do not emit an XKB update. Never
            // strand a user at 8x after their last way out disappears.
            if !self.keys.policy.pending() && !self.keys.policy.can_unzoom() {
                self.adjust_zoom(|_| Default::default());
            }
        }
        gate
    }

    fn sync_layout(&mut self) {
        let root = self.focus_id();
        if let Some(layout) = self.keys.policy.focus(root, self.keyboard.modifier_state()) {
            self.keyboard
                .clone()
                .with_xkb_state(self, |mut ctx| ctx.set_layout(layout));
            self.ime_modifiers(self.keyboard.modifier_state());
        }
    }

    pub(in crate::session) fn keyboard_deadline(&self) -> Option<Instant> {
        self.keys.policy.deadline()
    }

    pub(in crate::session) fn tick_keyboard(&mut self, now: Instant) {
        let gate = self.keyboard_gate(self.shortcuts_inhibited());
        if let Some(action) = self.keys.policy.tick(gate, now) {
            self.shortcut(action, None);
            self.sync_keyboard();
        }
    }

    // Host enter may seed keys while unfocused. Its map, held set and
    // modifier masks are authoritative, not subject to native shortcuts.
    pub(in crate::session) fn key(&mut self, code: u32, down: bool, time: u32) {
        if down {
            self.clear_resize_click();
        }
        if code == ESC {
            // Never reinterpret a key seeded on host enter or a repeated
            // down. Whichever side got the press owns its release too.
            if down && self.keys.host_escape.is_none() {
                let recover =
                    self.keyboard_active && !self.locked() && self.pointer_constrained() && {
                        let mods = self.host_modifier_state();
                        self.keys.policy.escape_modifiers(&mods)
                    };
                self.keys.host_escape = Some(recover);
                if recover {
                    self.escape_constraint();
                }
            }
            let consumed = if down {
                self.keys.host_escape
            } else {
                self.keys.host_escape.take()
            };
            if consumed == Some(true) {
                return;
            }
        }
        if code == Self::KEY_F12 {
            if down && !self.binding_down {
                (self.binding)();
            }
            self.binding_down = down;
        } else {
            self.deliver_key(code, down, time, None);
        }
    }

    pub(in crate::session) fn cancel_keys(&mut self) {
        self.interrupt_assistance();
        self.revoke_global_shortcuts();
        self.cancel_corner();
        self.cancel_dialog();
        self.cancel_pick();
        self.clear_resize_click();
        self.keys.inhibition = Inhibition::None;
        self.keys.requests.clear();
        self.cancel_direct_requests();
        self.keys.releases.clear();
        let time = self.time();
        let now = Instant::now();
        while let Some((device, code)) = self.keys.policy.first_held() {
            // Balance both Smithay pressed sets even after the old focus
            // was revoked. Never prepare or run commands during teardown.
            let ime = match self
                .keys
                .policy
                .release(device, code, true, Gate::Block, now)
            {
                Route::Forward => None,
                Route::Ime(target) => Some(target),
                Route::Consume => continue,
                _ => unreachable!("a cancelled up cannot start a command"),
            };
            self.deliver_key(code, false, time, ime);
        }
    }

    pub(in crate::session) fn native_key(
        &mut self,
        device: u64,
        code: u32,
        down: bool,
        time: u32,
        cancelled: bool,
        sources: Option<native::Sources<'_>>,
    ) {
        let terminal = if down {
            None
        } else {
            sources.and_then(native::Sources::release)
        };
        if self.assistance.armed()
            && (cancelled
                || !sources
                    .zip(terminal)
                    .is_some_and(|(nodes, release)| nodes.live(release)))
        {
            self.revoke_assistance();
        }
        self.cancel_corner();
        if (down && cancelled)
            || code.checked_add(8).is_none()
            || !self.keys.policy.accepts(device, code, down)
        {
            return;
        }
        // Only the native device callback has Sources. A laboratory event
        // can carry a real-looking device number but proves no user action.
        if self.keys.policy.first_held().is_none() {
            self.keys.physical = true;
        }
        self.keys.physical &= sources.is_some() && !cancelled;
        if down {
            self.clear_resize_click();
        }
        let gate = if self.locked() {
            // Publication and input can interleave within a native batch.
            // No edge may select a new lock surface on its own.
            if !self.keyboard_active
                || self
                    .lock_focus()
                    .is_none_or(|surface| self.keyboard.current_focus().as_ref() != Some(surface))
            {
                return;
            }
            Gate::Locker
        } else {
            self.prepare_keys()
        };
        let now = Instant::now();
        // XKB, rather than a hardcoded evdev code, owns the Alt state.
        // Observe its last transition only after forwarding the original up.
        let had_alt = !down
            && self.browsing_recent()
            && self.keys.policy.alt_held(&self.keyboard.modifier_state());
        let route = if down {
            let mods = self.keyboard.modifier_state();
            let ime = if gate == Gate::Locker {
                None
            } else {
                self.ime_keyboard()
            };
            // A constrained pointer guards ordinary shortcuts. Escape still
            // has the same reserved pair and exact modifiers as inhibition.
            let gate = match gate {
                Gate::Guarded(scope) if code == ESC && self.pointer_constrained() => {
                    if scope == Scope::Desktop {
                        Gate::InhibitedDesktop
                    } else {
                        Gate::Inhibited
                    }
                }
                _ => gate,
            };
            self.keys.policy.press(device, code, gate, mods, ime, now)
        } else {
            self.keys.global.release(Some(code));
            self.keys.policy.release(device, code, cancelled, gate, now)
        };
        match route {
            Route::Forward => self.deliver_key(code, down, time, None),
            Route::Ime(target) => self.deliver_key(code, down, time, Some(target)),
            Route::Callback => (self.binding)(),
            // Held modifiers can keep the old keymap live across a reload.
            Route::Fire(Action::TogglePresentation) if self.keys.policy.pending() => {}
            Route::Fire(action) => self.shortcut(action, Some(code)),
            Route::Pad(command) => {
                if let Some(action) = command.commit(now, |action| self.accepts_pad(action)) {
                    self.shortcut(action, Some(code));
                }
            }
            Route::Release(command) => {
                if let Some(source) = terminal {
                    self.queue_release(command, source, now);
                } else if let Some(action) = command.commit(gate) {
                    self.shortcut(action, None);
                }
            }
            Route::Escape => {
                self.keys.inhibition.recover();
                self.escape_constraint();
            }
            Route::Consume if down && matches!(gate, Gate::Block | Gate::BlockedDesktop) => {
                let modifiers = self
                    .keys
                    .policy
                    .modal_modifiers(&self.keyboard.modifier_state());
                self.navigation_key(device, code, modifiers)
            }
            Route::Consume => {}
        }
        if let Some(source) = terminal
            && self.assistance.armed()
        {
            self.assist_release(source, now);
        }
        if cancelled {
            self.cancel_dialog();
            self.cancel_pick();
        } else if had_alt
            && !self.keys.policy.alt_held(&self.keyboard.modifier_state())
            && self.browsing_recent()
        {
            self.release_recent(terminal, now);
        }
        if self.locked() {
            return;
        }
        // Publish a deferred map only after the matching release reached
        // the target that saw the old map, including the last cancelled up.
        if !down && self.keys.policy.pending() {
            self.sync_keyboard();
        } else {
            self.sync_layout();
        }
    }

    fn deliver_key(&mut self, code: u32, down: bool, time: u32, ime: Option<ImeKeyboard>) {
        let Some(key) = code.checked_add(8) else {
            return;
        };
        let state = if down {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        let keyboard = self.keyboard.clone();
        let (mods, changed) = keyboard.input_intercept(self, key.into(), state, |_, mods, _| *mods);
        if let Some(target) = ime {
            if down || self.ime_keyboard().as_ref() == Some(&target) {
                target.key(
                    code,
                    down,
                    time,
                    SERIAL_COUNTER.next_serial(),
                    changed.then_some(mods),
                );
            } else if changed {
                // An enter while the IME held a modifier published the old
                // mask. Correct it without sending a key to another editor.
                if let Some(focus) = keyboard.current_focus() {
                    focus.modifiers(&self.seat.clone(), self, mods, SERIAL_COUNTER.next_serial());
                }
                self.ime_modifiers(mods);
            }
            return;
        }
        let serial = SERIAL_COUNTER.next_serial();
        keyboard.input_forward(
            self,
            key.into(),
            state,
            serial,
            time,
            changed && self.host_modifiers.is_none(),
        );
        if self.locked() {
            return;
        }
        if changed && !self.keys.host {
            self.ime_modifiers(mods);
        }
        if !down {
            return;
        }
        self.trigger = None;
        if let Some(root) = keyboard.current_focus()
            && let Some(client) = root.client()
            && keyboard.client_keyboards(&client).next().is_some()
        {
            self.trigger = Some(Trigger {
                owner: root.id(),
                layer: self.layer_key(&root),
                button: None,
                press: serial,
                release: None,
            });
            if self.workspaces.is_some() && !self.layer_focused() && !keyboard.is_grabbed() {
                self.activation_press(&root, serial);
            }
        }
    }
}
