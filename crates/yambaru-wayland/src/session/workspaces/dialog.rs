//! Keyboard dialogs stay attached to one presented workspace and focus.
//! Only a small receipt, never dialog text, travels with a display frame.

use smithay::utils::Serial;
use yambaru_core::control::Lifetime;
use yambaru_core::{OutputId, WorkspaceId};

use super::recent::Recent;
use super::{Focus, State, Workspaces};
use crate::session::keyboard::{self, Guide, Modifiers};

pub(super) struct Anchor {
    pub(super) output: OutputId,
    pub(super) origin: Option<Lifetime>,
    pub(super) enter: Option<Serial>,
    workspace: WorkspaceId,
    focus_revision: u64,
}

pub(super) enum Page {
    Windows(Recent),
    Help(Guide),
}

pub(super) struct Dialog {
    pub(super) anchor: Anchor,
    pub(super) page: Page,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Mark {
    pub(super) serial: u64,
    pub(super) help: bool,
    pub(super) painted: bool,
}

impl Workspaces {
    pub(super) fn dialog_mark(&self, output: OutputId) -> Option<Mark> {
        let dialog = self.dialog.as_ref()?;
        (dialog.anchor.output == output).then_some(Mark {
            serial: self.dialog_serial,
            help: matches!(dialog.page, Page::Help(_)),
            painted: false,
        })
    }
}

impl State {
    pub(super) fn dialog_anchor(&self) -> Option<Anchor> {
        if !self.desktop() || !self.shell_ready() || self.layer_focused() {
            return None;
        }
        let lab = self.workspaces.as_ref()?;
        if lab.pending_focus.is_some() || lab.follow.is_some() || lab.reveal.is_some() {
            return None;
        }
        let output = self.shortcut_output()?;
        Some(Anchor {
            output,
            origin: self
                .focused_target()
                .and_then(|t| lab.scene.control().lifetime(t)),
            enter: self.keyboard.last_enter(),
            workspace: lab.displayed.get(&output)?.workspace,
            focus_revision: lab.focus_revision,
        })
    }

    pub(super) fn open_dialog(&mut self, anchor: Anchor, page: Page) {
        let lab = self.workspaces.as_mut().expect("workspace dialog");
        lab.dialog_serial += 1;
        lab.dialog = Some(Dialog { anchor, page });
        self.navigation_changed();
    }

    pub(super) fn open_help(&mut self) {
        let Some(anchor) = self.dialog_anchor() else {
            return;
        };
        let group = self.keyboard.modifier_state().serialized.layout_effective;
        if let Some(guide) = self.keys.active_guide(group) {
            self.open_dialog(anchor, Page::Help(guide));
        }
    }

    pub(super) fn shortcut_guide(&self) -> Option<&Guide> {
        match &self.workspaces.as_ref()?.dialog.as_ref()?.page {
            Page::Help(guide) => Some(guide),
            Page::Windows(_) => None,
        }
    }

    pub(super) fn help_key(&mut self, code: u32, modifiers: Option<Modifiers>) -> bool {
        if self.shortcut_guide().is_none() {
            return false;
        }
        let Some(mods) = modifiers.filter(|m| !m.ctrl && !m.logo && !m.alt) else {
            return true;
        };
        // Blocked keys must not change the client's XKB state or reach its IME.
        let text = self
            .keyboard
            .clone()
            .with_xkb_state(self, |ctx| keyboard::search_char(ctx, code, mods.shift));
        let lab = self.workspaces.as_mut().unwrap();
        if let Some(Dialog {
            page: Page::Help(guide),
            ..
        }) = &mut lab.dialog
            && guide.input(code, text)
        {
            lab.dialog_serial += 1;
            self.dirty = true;
        }
        true
    }

    pub(in crate::session) fn cancel_help(&mut self) {
        if self.shortcut_guide().is_some() {
            self.cancel_dialog();
        }
    }

    pub(in crate::session) fn cancel_dialog(&mut self) {
        if let Some(lab) = &mut self.workspaces
            && (lab.dialog.take().is_some() || lab.cancel_switch())
        {
            self.navigation_changed();
        }
    }

    // A dismissed dialog can still be on screen, or in flight to scanout.
    // Even a newly exclusive panel must wait for its removal before typing.
    pub(super) fn dialog_blocks(&self) -> bool {
        self.workspaces.as_ref().is_some_and(|lab| {
            lab.dialog.is_some()
                || lab
                    .displayed
                    .values()
                    .any(|shown| shown.targets.dialog.is_some())
                || self.heads.iter().any(|head| {
                    head.queued
                        .workspace
                        .as_ref()
                        .is_some_and(|plan| !lab.parked.contains(&plan.output) && plan.dialog())
                })
        })
    }

    pub(super) fn reconcile_dialog(&mut self) {
        let Some(lab) = self.workspaces.as_ref() else {
            return;
        };
        if lab.dialog.is_none() && !matches!(lab.pending_focus, Some(Focus::Switch(_))) {
            return;
        }
        if self.locked()
            || !self.keyboard_active
            || self.layer_focused()
            || self.captured()
            || self.drag_active()
            || self.workspace_modal()
            || self.picking()
            || lab.scene.control().grab().is_some()
            || lab.scene.control().has_consumed()
        {
            self.cancel_dialog();
            return;
        }
        if let Some(Focus::Switch(switch)) = &lab.pending_focus {
            if !switch.current(lab, self.keyboard.last_enter()) {
                self.cancel_dialog();
            }
            return;
        }
        let dialog = lab.dialog.as_ref().unwrap();
        let anchor = &dialog.anchor;
        let origin = self
            .focused_target()
            .and_then(|t| lab.scene.control().lifetime(t));
        if lab.focus_revision != anchor.focus_revision
            || self.keyboard.last_enter() != anchor.enter
            || origin != anchor.origin
            || lab.pending_focus.is_some()
            || lab.follow.is_some()
            || lab.reveal.is_some()
            || lab
                .displayed
                .get(&anchor.output)
                .is_none_or(|d| d.workspace != anchor.workspace)
            || lab.scene.desktop().active(anchor.output) != Some(anchor.workspace)
            || matches!(&dialog.page, Page::Windows(recent) if !recent.current(lab))
        {
            self.cancel_dialog();
        }
    }

    pub(super) fn confirm_dialog(&mut self, output: OutputId) {
        let lab = self.workspaces.as_ref().unwrap();
        let shown = lab
            .displayed
            .get(&output)
            .and_then(|frame| frame.targets.dialog);
        let wanted = lab.dialog_mark(output);
        if shown.map(|m| m.serial) != wanted.map(|m| m.serial) {
            self.dirty = true;
            return;
        }
        let Some(mark) = shown else { return };
        if !mark.painted {
            self.cancel_dialog();
        } else if !mark.help {
            self.confirm_recent();
        }
    }
}
