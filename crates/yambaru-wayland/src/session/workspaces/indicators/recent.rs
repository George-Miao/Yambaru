//! Display-only switcher. A selection is presentable only with a visible row.

use std::io;

use smithay::reexports::pixman::Box32;

use super::dialog::{Dialog, POSITION, position};

impl Dialog<'_> {
    pub(super) fn recent(
        &mut self,
        (selected, rows): (usize, &[String]),
        blocked: impl Fn(Box32) -> bool,
    ) -> io::Result<bool> {
        let mut buf = [0; POSITION];
        let position = position(&mut buf, selected + 1, rows.len())?;
        let font = self.font;
        let pad = self.pad;
        let line = font.height() + 2 * self.pixels(6.);
        let w = self.width(480.);
        let ink = w - 5 * pad;
        if ink < font.width(position).max(12 * font.width("0")) {
            return Ok(false);
        }
        let Some((count, panel)) = self.place(w, line, line, rows.len().min(5), blocked) else {
            return Ok(false);
        };
        self.fill(panel, 0x121e2c)?;
        let mut y = panel.y1 + pad;
        let left = panel.x1 + 3 * pad;
        self.text(left, y, ink, line, position);
        let room = ink - font.width(position) - 2 * pad;
        for hint in [
            "Tab next   Release Alt to select   Esc cancel",
            "Release Alt to select   Esc cancel",
            "Esc cancel",
        ] {
            let advance = font.width(hint);
            if advance <= room {
                self.text(left + ink - advance, y, advance, line, hint);
                break;
            }
        }
        let first = selected.saturating_sub(count / 2).min(rows.len() - count);
        for (i, label) in rows[first..first + count].iter().enumerate() {
            y += line;
            if first + i == selected {
                self.select(Box32 {
                    x1: panel.x1 + pad,
                    x2: panel.x2 - pad,
                    y1: y,
                    y2: y + line,
                })?;
            }
            self.text(left, y, ink, line, label);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{ACTIVE, Canvas};
    use super::*;
    use crate::session::workspaces::labels::Labels;

    #[test]
    fn constrained_panel_keeps_the_last_selection_whole_or_draws_nothing() {
        let labels = Labels::new().unwrap();
        let font = labels.font(1.5);
        let rows = [
            "A",
            "B",
            "C",
            "D",
            "E",
            "F",
            "月α very long title on the last window",
        ]
        .map(String::from);
        let record = |available| {
            let mut dialog = Dialog::new(Canvas::record(360, 240), [360, 240], 1.5, font);
            let shown = dialog
                .recent((6, &rows), |panel| panel.y2 > available)
                .unwrap();
            (shown, dialog.canvas.finish(font).unwrap())
        };
        assert!(matches!(record(125), (false, None)));
        let (true, Some(hud)) = record(126) else {
            panic!("one unobscured row and position fit");
        };
        assert_eq!(hud.origin, [12, 12]);
        assert_eq!(hud.size, [336, 114]);
        let offset = 57 * hud.stride as usize + 12 * 4;
        assert_eq!(
            &hud.pixels()[offset..offset + 4],
            &(0xff000000 | ACTIVE).to_ne_bytes()
        );
    }
}
