//! Screen readers follow the visible keyboard owner, not the requested one.
//! Keep the vocabulary closed: no surface metadata, labels or search text.

use std::fmt;

use yambaru_core::navigation::Preview;
use yambaru_core::{OutputId, WindowId, WorkspaceId};

use super::dialog::Page;
use super::{Session, Workspaces};
use crate::session::cast::Prompt;
use crate::session::keyboard::Guide;

/// What an opt-in screen reader can report at the end of a dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feedback {
    /// Revoke queued speech and forget the previous desktop interval.
    Hidden,
    /// Keep the previous announcement until presentation settles.
    Pending,
    /// Announce a change, not every refresh of the same content.
    Say(Announcement),
}

/// A confirmed selection. Compare before formatting. Generation changes can
/// distinguish two windows even when they use the same spoken number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Announcement(Notice);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Notice {
    Desktop {
        output: OutputId,
        workspace: WorkspaceId,
        number: usize,
        window: Option<WindowId>,
    },
    Overview(usize),
    Switcher {
        window: WindowId,
        item: usize,
        total: usize,
    },
    Help,
    Mode {
        serial: u64,
        page: usize,
        pages: usize,
    },
    Picker(Prompt),
}

impl fmt::Display for Announcement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Notice::Desktop {
                output,
                number,
                window,
                ..
            } => {
                write!(
                    f,
                    "Display {}. Workspace {number}. ",
                    u64::from(output.slot()) + 1
                )?;
                if let Some(window) = window {
                    write!(f, "Window {} focused.", u64::from(window.slot()) + 1)
                } else {
                    f.write_str("No window focused.")
                }
            }
            Notice::Overview(number) => write!(f, "Overview. Workspace {number} selected."),
            Notice::Switcher {
                window,
                item,
                total,
            } => write!(
                f,
                "Window switcher. Window {}, item {item} of {total}.",
                u64::from(window.slot()) + 1
            ),
            Notice::Help => f.write_str("Shortcut help. Type to filter. Escape closes."),
            Notice::Mode { page, pages, .. } => write!(
                f,
                "Keyboard mode. Page {page} of {pages}. Press a shortcut or Escape."
            ),
            Notice::Picker(Prompt::PickWindow) => {
                f.write_str("Window picker. Click a window to select it. Escape cancels.")
            }
            Notice::Picker(Prompt::ShareWindow) => {
                f.write_str("Window selected. Enter shares its ID. Escape cancels.")
            }
            Notice::Picker(Prompt::Screenshot) => {
                f.write_str("Screenshot picker. Select a window or drag a region. Escape cancels.")
            }
        }
    }
}

impl Session {
    /// Only poll for an enabled reader. None of these notices carry the strings
    /// used to draw the private display; even a help search stays silent.
    pub fn feedback(&self) -> Feedback {
        let state = &self.state;
        if !state.desktop() || !state.desktop_visible() {
            return Feedback::Hidden;
        }
        let lab = state.workspaces.as_ref().expect("desktop workspaces");
        let Some((output, notice)) = self.notice(lab) else {
            return Feedback::Pending;
        };
        if let Some(status) = self.native_status() {
            if !status.active {
                return Feedback::Hidden;
            }
            if !status.outputs().any(|head| {
                head.presented_frame.is_some()
                    && head.signal.settled
                    && self.workspace_output(head.generation as usize) == Some(output)
            }) {
                return Feedback::Pending;
            }
        }
        Feedback::Say(Announcement(notice))
    }

    fn notice(&self, lab: &Workspaces) -> Option<(OutputId, Notice)> {
        let state = &self.state;
        if state.layer_focused() || state.layer_exclusive() {
            return None;
        }
        if let Some(dialog) = &lab.dialog {
            let output = dialog.anchor.output;
            let mark = lab.displayed_targets(output)?.dialog?;
            if !mark.painted || mark.serial != lab.dialog_serial {
                return None;
            }
            let notice = match &dialog.page {
                Page::Help(_) => Notice::Help,
                Page::Commands(_) => {
                    let (_, guide) = state.command_list()?;
                    Notice::Mode {
                        serial: mark.serial,
                        page: guide.selected() / Guide::PAGE + 1,
                        pages: guide.len().div_ceil(Guide::PAGE),
                    }
                }
                Page::Windows(recent) => {
                    let (window, item, total) = recent.selection()?;
                    Notice::Switcher {
                        window,
                        item,
                        total,
                    }
                }
            };
            return Some((output, notice));
        }
        if state.picking() {
            let (output, prompt) = state.shown_picker()?;
            return Some((output, Notice::Picker(prompt)));
        }
        if let Some((Preview::Overview { output, .. }, Some(labels))) = lab.shown_cards() {
            return Some((output, Notice::Overview(labels.selected())));
        }
        if state.navigation_blocked()
            || lab.pending_focus.is_some()
            || lab.follow.is_some()
            || lab.reveal.is_some()
        {
            return None;
        }
        let (output, target) = self.workspace_keyboard()?;
        if target.is_none() && state.focused().is_some() {
            return None;
        }
        let workspace = lab.displayed.get(&output)?.workspace;
        let number = lab
            .scene
            .desktop()
            .list(output)?
            .iter()
            .position(|&id| id == workspace)?
            + 1;
        Some((
            output,
            Notice::Desktop {
                output,
                workspace,
                number,
                window: target.map(|t| t.placement.window),
            },
        ))
    }
}
