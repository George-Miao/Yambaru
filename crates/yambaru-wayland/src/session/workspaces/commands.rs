//! A prefix reserves the keyboard, not permission to run an invisible action.
//! Match the list's receipt, remove it, then drain input before dispatching.

use yambaru_core::OutputId;

use super::State;
use super::dialog::{Dialog, Page};
use crate::session::cast::Frame;
use crate::session::keyboard::{Action, Guide, Mode, Modifiers};

pub(super) struct Commands {
    group: u32,
    stage: Stage,
}

enum Stage {
    List {
        mode: Mode,
        guide: Guide,
    },
    Closing {
        action: Action,
        sharing: Option<Frame>,
        code: u32,
        cleared: bool,
    },
}

impl Commands {
    fn new(group: u32, mode: Mode) -> Self {
        Self {
            group,
            stage: Stage::List {
                guide: mode.guide(),
                mode,
            },
        }
    }

    pub(super) fn visible(&self) -> bool {
        matches!(self.stage, Stage::List { .. })
    }

    pub(super) fn current(&self, state: &State, output: OutputId) -> bool {
        state.keyboard.modifier_state().serialized.layout_effective == self.group
            && state.shortcut_output() == Some(output)
    }
}

impl State {
    pub(super) fn open_mode(&mut self, name: &str) {
        let Some(anchor) = self.dialog_anchor() else {
            return;
        };
        let group = self.keyboard.modifier_state().serialized.layout_effective;
        if let Some(mode) = self.keys.active_mode(group, name) {
            self.open_dialog(anchor, Page::Commands(Commands::new(group, mode)));
        }
    }

    fn commands(&self) -> Option<&Commands> {
        let Page::Commands(commands) = &self.workspaces.as_ref()?.dialog.as_ref()?.page else {
            return None;
        };
        Some(commands)
    }

    pub(super) fn command_list(&self) -> Option<(&str, &Guide)> {
        let Stage::List { mode, guide } = &self.commands()?.stage else {
            return None;
        };
        Some((mode.name(), guide))
    }

    pub(super) fn mode_key(&mut self, code: u32, modifiers: Option<Modifiers>) -> bool {
        let Some(lab) = &mut self.workspaces else {
            return false;
        };
        let Some(Dialog {
            anchor,
            page: Page::Commands(commands),
        }) = &mut lab.dialog
        else {
            return false;
        };
        let Stage::List { mode, guide } = &mut commands.stage else {
            return true;
        };
        // Consume blind input. A queued list, or an older one with the same
        // public mode and key, is not authority for this command.
        let Some(modifiers) = modifiers else {
            return true;
        };
        if !lab
            .displayed
            .get(&anchor.output)
            .and_then(|frame| frame.targets.dialog)
            .is_some_and(|mark| mark.painted && mark.serial == lab.dialog_serial)
        {
            return true;
        }
        if matches!(code, 104 | 109) {
            if modifiers == Modifiers::default() && guide.input(code, None) {
                lab.dialog_serial += 1;
                self.dirty = true;
            }
        } else if let Some(action) = mode.action(code, modifiers) {
            if let Action::EnterMode(name) = action {
                let Some(mode) = self.keys.active_mode(commands.group, &name) else {
                    self.cancel_dialog();
                    return true;
                };
                *commands = Commands::new(commands.group, mode);
                lab.dialog_serial += 1;
            } else {
                commands.stage = Stage::Closing {
                    // A grant can end or start on the dialog's clear flip.
                    // The switch key only targets a share live at keydown.
                    sharing: self.cast.sharing(),
                    action,
                    code,
                    cleared: false,
                };
            }
            self.dirty = true;
        }
        true
    }

    pub(super) fn commands_cleared(&mut self, output: OutputId) {
        let lab = self.workspaces.as_mut().unwrap();
        if let Some(Dialog {
            anchor,
            page:
                Page::Commands(Commands {
                    stage: Stage::Closing { cleared, .. },
                    ..
                }),
        }) = &mut lab.dialog
            && anchor.output == output
        {
            *cleared = true;
        }
    }

    pub(in crate::session) fn command_ready(&self) -> bool {
        self.commands()
            .is_some_and(|commands| matches!(commands.stage, Stage::Closing { cleared: true, .. }))
    }

    pub(in crate::session) fn settle_command(&mut self) {
        self.reconcile_dialog();
        let lab = self.workspaces.as_mut().expect("pending mode command");
        let Some(Dialog {
            anchor,
            page:
                Page::Commands(Commands {
                    stage:
                        Stage::Closing {
                            action,
                            sharing,
                            code,
                            cleared: true,
                        },
                    ..
                }),
        }) = lab.dialog.take()
        else {
            return;
        };
        self.navigation_changed();
        if action == Action::SwitchSharing && (sharing.is_none() || self.cast.sharing() != sharing)
        {
            return;
        }
        if self.desktop_keys_open() && self.shortcut_output() == Some(anchor.output) {
            self.shortcut(action, Some(code));
        }
    }
}
