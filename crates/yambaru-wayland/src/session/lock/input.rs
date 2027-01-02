//! Keyboard ownership follows actual presentation, never role creation. The
//! physical source and Smithay each retain keys; retire both at a handoff.

use smithay::desktop::Window;
use smithay::input::keyboard::{Layout, ModifiersState};
use smithay::input::pointer::CursorImageStatus;
use smithay::utils::SERIAL_COUNTER;
use wayland_server::Resource;
use yambaru_core::control::Lifetime;

use crate::session::{State, native};

#[derive(Default)]
pub(super) struct Input {
    desktop: Option<Desktop>,
    reset: Reset,
}

#[derive(Default, PartialEq, Eq)]
enum Reset {
    #[default]
    Idle,

    // Revoke client focus immediately, but keep the physical seat until
    // the wake keys are released or the lock owner changes.
    Waking,

    Pending,
}

impl Input {
    pub(super) fn end_wake(&mut self) {
        if self.reset == Reset::Waking {
            self.reset = Reset::Pending;
        }
    }
}

struct Desktop {
    focus: Option<(Window, Lifetime, u64)>,
    pointer_inside: bool,
    caps: bool,
    num: bool,
    layout: Layout,
}

impl State {
    pub(in crate::session) fn waking_keyboard(&self) -> bool {
        self.lock.input.reset == Reset::Waking
    }

    pub(in crate::session) fn sync_key_wake(&mut self, held: bool) {
        if !held {
            self.lock.input.end_wake();
        } else if self.covering() && !self.lock_reset_pending() {
            self.lock.input.reset = Reset::Waking;
        }
    }

    pub(in crate::session) fn lock_reset_pending(&self) -> bool {
        self.lock.input.reset == Reset::Pending
    }

    pub(in crate::session) fn take_lock_reset(&mut self) -> bool {
        if !self.lock_reset_pending() {
            return false;
        }
        self.lock.input.reset = Reset::Idle;
        true
    }

    pub(in crate::session) fn enter_lock(&mut self) {
        for head in &mut self.heads {
            head.clock.reset();
            native::reset_fps(&head.output);
        }
        for (_, output) in self.mirrors.outputs() {
            native::reset_fps(output);
        }
        // Revoke even a pending chooser before tearing down the desktop.
        self.stop_sharing();
        self.set_presenting(false);
        self.sync_data_control();
        let saved = self.clear_layer_input();
        let focus = self.suspend_workspace_focus().or(saved);
        let pointer_inside = self.pointer_inside || !self.keyboard_active;
        self.cancel_input();
        self.suspend_layers();
        // A new request during unlock redraw is still the same suspended
        // desktop. Never replace its saved owner with the lock client.
        if self.lock.input.desktop.is_none() {
            let mods = self.keyboard.modifier_state();
            self.lock.input.desktop = Some(Desktop {
                focus,
                pointer_inside,
                caps: mods.caps_lock,
                num: mods.num_lock,
                layout: Layout(mods.serialized.layout_effective),
            });
        }
        for window in self.space.elements() {
            window.set_activated(false);
        }
        self.cursor = CursorImageStatus::default_named();
        self.revoke_scene();
        self.dirty = true;
    }

    pub(in crate::session) fn detach_keyboard(&mut self) {
        self.clear_keyboard();
        self.lock.input.reset = Reset::Pending;
    }

    pub(in crate::session) fn clear_keyboard(&mut self) {
        self.revoke_assistance();
        self.trigger = None;
        self.invalidate_activation();
        // Popup grabs can restore their parent on the next key or pointer
        // event. Remove the keyboard grab first, leave, then balance keys
        // without sending releases to either side of the transition.
        let keyboard = self.keyboard.clone();
        keyboard.unset_grab(self);
        keyboard.set_focus(self, None, SERIAL_COUNTER.next_serial());
        self.selection_focus(None);
        self.sync_ime();
        self.cancel_keys();
    }

    // Drop transient XKB latches too. set_modifier_state does not restore the
    // active group; use the layout API while no client can observe a change.
    fn restore_modifiers(&mut self) {
        let desktop = self.lock.input.desktop.as_ref().expect("suspended desktop");
        let layout = desktop.layout;
        let mods = ModifiersState {
            caps_lock: desktop.caps,
            num_lock: desktop.num,
            ..ModifiersState::default()
        };
        let keyboard = self.keyboard.clone();
        keyboard.with_xkb_state(self, |mut ctx| ctx.set_layout(Layout(0)));
        keyboard.set_modifier_state(mods);
        if layout != Layout(0) {
            keyboard.with_xkb_state(self, |mut ctx| ctx.set_layout(layout));
        }
    }

    pub(in crate::session) fn sync_lock_focus(&mut self) {
        let current = self.keyboard.current_focus();
        let next = self.lock_focus().filter(|_| self.keyboard_active);
        if next == current.as_ref() {
            return;
        }
        // A disconnect tears down objects individually. Don't send leave
        // referencing that surface to a keyboard still being destroyed.
        if current
            .as_ref()
            .is_some_and(|s| s.is_alive() && s.client().is_none())
        {
            return;
        }
        let next = next.cloned();
        if self.waking_keyboard() {
            self.clear_keyboard();
        } else {
            self.detach_keyboard();
        }
        self.restore_modifiers();
        if next.is_some() {
            self.keyboard
                .clone()
                .set_focus(self, next, SERIAL_COUNTER.next_serial());
        }
    }

    pub(in crate::session) fn leave_lock(&mut self) {
        self.detach_keyboard();
        self.restore_modifiers();
        let saved = self.lock.input.desktop.take().expect("suspended desktop");
        self.resume_layers();
        if self.keyboard_active {
            self.resume_workspace_focus(saved.focus);
            self.pointer_inside = saved.pointer_inside;
            self.refocus();
        }
        self.sync_seat();
        self.dirty = true;
    }
}
