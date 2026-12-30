use smithay::delegate_keyboard_shortcuts_inhibit;
use smithay::reexports::wayland_server::Resource;
use smithay::wayland::keyboard_shortcuts_inhibit::{
    KeyboardShortcutsInhibitHandler, KeyboardShortcutsInhibitState, KeyboardShortcutsInhibitor,
    KeyboardShortcutsInhibitorSeat,
};

use super::State;
use crate::session::shell::mapped;

// The protocol only sends inactive on explicit recovery. Smithay therefore
// cannot infer which active inhibitor, if any, still owns keyboard focus.
#[derive(Default)]
pub(super) enum Inhibition {
    #[default]
    None,
    Active(KeyboardShortcutsInhibitor),
    Recovered,
}

impl Inhibition {
    pub(super) fn active(&self) -> bool {
        matches!(self, Self::Active(_))
    }

    pub(super) fn recover(&mut self) {
        if let Self::Active(inhibitor) = self {
            inhibitor.inactivate();
            *self = Self::Recovered;
        }
    }
}

impl State {
    pub(super) fn sync_inhibition(&mut self) {
        if self.locked() || self.layer_focused() {
            self.keys.inhibition = Inhibition::None;
            return;
        }
        if self.shortcuts.is_none() {
            return;
        }
        let Some(surface) = self.keyboard.current_focus() else {
            // Smithay does not call SeatHandler::focus_changed on a clear.
            self.keys.inhibition = Inhibition::None;
            return;
        };
        if matches!(self.keys.inhibition, Inhibition::Recovered) {
            return;
        }
        if !surface.is_alive() || !mapped(&surface) {
            self.keys.inhibition = Inhibition::None;
            return;
        }
        if !self.keys.inhibition.active()
            && let Some(inhibitor) = self.seat.keyboard_shortcuts_inhibitor_for_surface(&surface)
        {
            inhibitor.activate();
            self.keys.inhibition = Inhibition::Active(inhibitor);
            self.clear_resize_click();
            self.cancel_dialog();
            self.suppress_shortcuts();
        }
    }
}

impl KeyboardShortcutsInhibitHandler for State {
    fn keyboard_shortcuts_inhibit_state(&mut self) -> &mut KeyboardShortcutsInhibitState {
        self.shortcuts.as_mut().expect("workspace shortcut global")
    }

    fn new_inhibitor(&mut self, _: KeyboardShortcutsInhibitor) {
        self.sync_inhibition();
    }

    fn inhibitor_destroyed(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        if matches!(&self.keys.inhibition, Inhibition::Active(active) if *active == inhibitor) {
            self.keys.inhibition = Inhibition::None;
        }
    }
}

delegate_keyboard_shortcuts_inhibit!(State);
