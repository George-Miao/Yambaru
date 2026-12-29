use yambaru_core::layout::{ColumnEdit, Mode};
use yambaru_core::scene::Neighbor;

use super::{Shortcut, State};

impl State {
    pub(super) fn arrange_column(&mut self, action: Shortcut) {
        let Some(from) = self.shortcut_source() else {
            return;
        };
        let target = from.target();
        let lab = self.workspaces.as_deref_mut().unwrap();
        if !lab.current_mode(target.output).is_some_and(Mode::is_strip)
            || !lab.current_head(target.output)
        {
            return;
        }
        let mapped = |id| lab.clients[&lab.members[&id]].mapped_root();
        if matches!(
            action,
            Shortcut::FocusColumnFirst | Shortcut::FocusColumnLast
        ) {
            let last = action == Shortcut::FocusColumnLast;
            match lab.scene.column_end(from, last, mapped) {
                Some(Neighbor::Visible(next)) => {
                    self.take_control(next);
                }
                Some(Neighbor::Reveal(request)) if lab.scene.reveal(&request) => {
                    lab.reveal = Some(request);
                    self.dirty = true;
                }
                _ => {}
            }
            return;
        }

        let area = || {
            lab.heads
                .values()
                .find(|(id, _)| *id == target.output)
                .expect("presented output")
                .1
                .area
        };
        let edit = match action {
            Shortcut::MoveColumnLeft => ColumnEdit::MoveLeft,
            Shortcut::MoveColumnRight => ColumnEdit::MoveRight,
            Shortcut::MoveColumnToFirst => ColumnEdit::MoveFirst,
            Shortcut::MoveColumnToLast => ColumnEdit::MoveLast,
            Shortcut::MoveWindowUpOrToPreviousWorkspace => ColumnEdit::MoveUp,
            Shortcut::MoveWindowDownOrToNextWorkspace => ColumnEdit::MoveDown,
            Shortcut::CenterColumn => ColumnEdit::Center(area()),
            Shortcut::CenterVisibleColumns => ColumnEdit::CenterVisible(area()),
            Shortcut::DecreaseColumnWidth => ColumnEdit::DecreaseWidth(area()),
            Shortcut::IncreaseColumnWidth => ColumnEdit::IncreaseWidth(area()),
            Shortcut::DecreaseWindowHeight => ColumnEdit::DecreaseHeight(area()),
            Shortcut::IncreaseWindowHeight => ColumnEdit::IncreaseHeight(area()),
            Shortcut::ConsumeOrExpelLeft => ColumnEdit::ConsumeOrExpelLeft,
            Shortcut::ConsumeOrExpelRight => ColumnEdit::ConsumeOrExpelRight,
            _ => unreachable!("column shortcut"),
        };
        if lab.scene.edit_column(from, edit, mapped) {
            self.navigation_changed();
        } else if matches!(edit, ColumnEdit::MoveUp | ColumnEdit::MoveDown)
            && mapped(target.placement.window)
            && lab
                .scene
                .layout(target.placement.workspace)
                .and_then(|layout| layout.column_members(target.placement.window))
                .is_some()
        {
            // Only ordinary rows can hit a column boundary. The workspace
            // move rechecks the same presented owner and capture gates.
            self.move_focused(if edit == ColumnEdit::MoveUp { -1 } else { 1 });
        }
    }
}
