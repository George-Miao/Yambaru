//! Keyboard help is a display dialog, not a workspace layer or input target.

use std::io;

use smithay::reexports::pixman::Box32;

use super::ACTIVE;
use super::dialog::{Dialog, POSITION, position};
use crate::session::keyboard::{Guide, GuideRow, Trigger};

impl Dialog<'_> {
    pub(super) fn help(
        &mut self,
        guide: &Guide,
        blocked: impl Fn(Box32) -> bool,
    ) -> io::Result<bool> {
        let font = self.font;
        let pad = self.pad;
        let width = self.width(832.);
        let ink = width - 6 * pad;
        let cell = font.width("0");
        let total = guide.len();
        let current = (guide.selected() + 1).min(total);
        let mut buf = [0; POSITION];
        let position = position(&mut buf, current, total)?;
        let title = if ink >= font.width("Keyboard shortcuts") + pad + font.width(position) {
            "Keyboard shortcuts"
        } else {
            "Shortcuts"
        };
        if ink < (26 * cell).max(font.width(title) + pad + font.width(position)) {
            return Ok(false);
        }

        // Narrow outputs stack keys above the description. Keep the search
        // field stationary as the filtered list shrinks, including to zero.
        let stacked = ink < 64 * cell;
        let line = font.height() + if stacked { pad / 4 } else { pad + pad / 2 };
        let row = if stacked { 2 * line } else { line };
        let Some((count, panel)) = self.place(width, 3 * line, row, 16, blocked) else {
            return Ok(false);
        };
        self.fill(panel, 0x121e2c)?;
        let left = panel.x1 + 3 * pad;
        let top = panel.y1 + pad;
        self.text(left, top, ink, line, title);
        let advance = font.width(position);
        self.text(left + ink - advance, top, advance, line, position);
        let search = Box32 {
            x1: panel.x1 + pad,
            x2: panel.x2 - pad,
            y1: top + line,
            y2: top + 2 * line,
        };
        self.fill(search, 0x09131f)?;
        let prompt = "Search: ";
        self.text(left, search.y1, ink, line, prompt);
        let start = left + font.width(prompt);
        let room = left + ink - start - pad;
        if guide.query().is_empty() {
            self.text(start, search.y1, room, line, "Type to filter");
        } else {
            let used = self.tail(
                start,
                search.y1,
                room,
                line,
                guide.query(),
                font.width(guide.query()),
            );
            self.fill(
                Box32 {
                    x1: start + used + 1,
                    x2: start + used + 1 + (pad / 4).max(1),
                    y1: search.y1 + (line - font.height()) / 2,
                    y2: search.y2 - (line - font.height()) / 2,
                },
                ACTIVE,
            )?;
        }

        let footer = search.y2 + count as i32 * row;
        if total == 0 {
            let empty = "No matching shortcuts";
            let w = font.width(empty);
            self.text(
                left + (ink - w) / 2,
                search.y2,
                w,
                footer - search.y2,
                empty,
            );
        } else {
            let first = guide
                .selected()
                .saturating_sub(count / 2)
                .min(total.saturating_sub(count));
            for index in first..(first + count).min(total) {
                let item = guide.row(index).expect("matched shortcut");
                let y = search.y2 + (index - first) as i32 * row;
                let bounds = Box32 {
                    y1: y,
                    y2: y + row,
                    ..search
                };
                if index == guide.selected() {
                    self.select(bounds)?;
                }
                self.shortcut(bounds, line, item)?;
            }
        }
        let hints = [
            "Up/Down move   PageUp/PageDown scroll   Backspace edit   Esc close",
            "Up/Down   PgUp/PgDn   Backspace edit   Esc close",
            "Up/Down   PgUp/PgDn   Esc close",
            "Up/Down   Esc close",
        ];
        let hint = if total == 0 {
            "Backspace edit   Esc close"
        } else {
            hints
                .into_iter()
                .find(|hint| font.width(hint) <= ink)
                .expect("minimum panel width")
        };
        self.text(left, footer, ink, line, hint);
        Ok(true)
    }

    fn shortcut(&mut self, row: Box32, line: i32, item: &GuideRow) -> io::Result<()> {
        let pad = self.pad;
        let font = self.font;
        let left = row.x1 + 2 * pad;
        let right = row.x2 - 2 * pad;
        let ink = right - left;
        let stacked = row.y2 - row.y1 > line;
        let bottom = row.y2 - line;
        let cell = font.width("0");
        let gap = pad.min(cell);
        let mode = font.width(item.mode).min(ink / 2).min(18 * cell);
        self.text(right - mode, bottom, mode, line, item.mode);
        let mut end = if stacked { right } else { right - mode - gap };
        let inset = (line - font.height()) / 4;
        let chip = |x, width| Box32 {
            x1: x - gap / 2,
            x2: x + width + gap / 2,
            y1: row.y1 + inset,
            y2: row.y1 + line - inset,
        };
        let trigger = match item.trigger {
            Trigger::Press => "",
            Trigger::Release => "Release",
            Trigger::Repeat => "Repeat",
        };
        if !trigger.is_empty() {
            let width = font.width(trigger);
            let x = end - width;
            self.fill(chip(x, width), 0x644721)?;
            self.text(x, row.y1, width, line, trigger);
            end = x - 2 * gap;
        }
        let keys = if stacked {
            end - left
        } else {
            (ink / 3).min(26 * cell)
        };
        let width = font.width(&item.keys);
        self.fill(chip(left, width.min(keys)), 0x344258)?;
        self.tail(left, row.y1, keys, line, &item.keys, width);
        let (x, end) = if stacked {
            (left, right - mode - gap)
        } else {
            (left + keys + 2 * gap, end)
        };
        self.text(x, bottom, end - x, line, &item.title);
        Ok(())
    }

    // Preserve the last key and the active end of a query. A missing glyph's
    // Unicode escape must fit as a unit, just as it does in Font::layout.
    fn tail(&mut self, x: i32, y: i32, room: i32, line: i32, text: &str, width: i32) -> i32 {
        if width <= room {
            self.text(x, y, width, line, text);
            return width;
        }
        let ellipsis = self.font.width("…");
        let mut used = ellipsis;
        let mut start = text.len();
        for (index, _) in text.char_indices().rev() {
            let next = self.font.width(&text[index..start]);
            if used + next > room {
                break;
            }
            used += next;
            start = index;
        }
        self.text(x, y, ellipsis, line, "…");
        self.text(x + ellipsis, y, used - ellipsis, line, &text[start..]);
        used
    }
}

#[cfg(test)]
mod tests {
    use smithay::reexports::pixman::{FormatCode, Image, Operation};

    use super::super::{Canvas, Font, Hud};
    use super::*;
    use crate::session::workspaces::labels::Labels;

    fn shortcut() -> GuideRow {
        GuideRow {
            keys: "Super+Control+Shift+Alt+月".into(),
            title: "α日  A long label that must not cover the mode".into(),
            mode: "Screenshot picker",
            trigger: Trigger::Release,
        }
    }

    fn record(font: Font<'_>, guide: &Guide) -> Hud {
        let mut dialog = Dialog::new(Canvas::record(320, 180), [320, 180], 1., font);
        assert!(dialog.help(guide, |_| false).unwrap());
        dialog.canvas.finish(font).unwrap().unwrap()
    }

    #[test]
    fn a_clipped_or_obscured_panel_emits_no_private_ink() {
        let labels = Labels::new().unwrap();
        let font = labels.font(1.);
        let guide = Guide::new(vec![shortcut()]);
        let render = |w, h, above| {
            let mut dialog = Dialog::new(Canvas::record(w, h), [w, h], 1., font);
            let visible = dialog.help(&guide, |panel| panel.y1 < above).unwrap();
            (visible, dialog.canvas.finish(font).unwrap())
        };
        assert!(matches!(render(192, 180, 0), (false, None)));
        assert!(matches!(render(320, 96, 0), (false, None)));
        assert!(matches!(render(320, 180, 120), (false, None)));
        let (true, Some(hud)) = render(320, 180, 48) else {
            panic!("one unobscured result fits below the panel");
        };
        assert!(hud.origin[1] >= 48);
        assert!(hud.origin[1] + hud.size[1] as i32 <= 180);
    }

    #[test]
    fn narrow_rows_keep_the_final_key_title_mode_and_trigger_distinct() {
        let labels = Labels::new().unwrap();
        let render = |row| record(labels.font(1.), &Guide::new(vec![row]));
        let original = render(shortcut());
        let mut row = shortcut();
        row.keys.pop();
        row.keys.push('日');
        assert!(original != render(row));
        assert!(
            original
                != render(GuideRow {
                    title: "β日".into(),
                    ..shortcut()
                })
        );
        assert!(
            original
                != render(GuideRow {
                    mode: "Overview",
                    ..shortcut()
                })
        );
        assert!(
            original
                != render(GuideRow {
                    trigger: Trigger::Repeat,
                    ..shortcut()
                })
        );
    }

    #[test]
    fn empty_filter_removes_old_labels_and_keeps_the_query_tail_visible() {
        let labels = Labels::new().unwrap();
        let font = labels.font(1.);
        let render = |title: &str, last| {
            let mut guide = Guide::new(vec![GuideRow {
                title: title.into(),
                ..shortcut()
            }]);
            for ch in ['月', '月', '月', '月', last] {
                guide.input(30, Some(ch));
            }
            assert_eq!(guide.len(), 0);
            record(font, &guide)
        };
        let empty = render("Terminal", 'a');
        assert!(empty == render("Files", 'a'));
        assert!(empty != render("Terminal", 'b'));
        let pixels = empty.pixels();
        assert!(
            pixels[pixels.len() / 3..2 * pixels.len() / 3]
                .windows(4)
                .any(|pixel| pixel == [255; 4])
        );
    }

    #[test]
    fn scrolling_to_the_end_matches_the_direct_display_at_both_font_sizes() {
        let labels = Labels::new().unwrap();
        let rows = (0..32)
            .map(|n| GuideRow {
                title: format!("Action {n}"),
                ..shortcut()
            })
            .collect::<Vec<_>>();
        let mut guide = Guide::new(rows);
        assert!(guide.input(107, None));
        for (w, h, scale) in [(320, 180, 1.), (400, 225, 1.25), (960, 720, 1.5)] {
            let font = labels.font(scale);
            let size = [w as i32, h as i32];
            let mut image = Image::new(FormatCode::A8R8G8B8, w, h, true).unwrap();
            let mut direct = Dialog::new(Canvas::direct(&mut image), size, scale, font);
            assert!(direct.help(&guide, |_| false).unwrap());
            assert!(direct.canvas.finish(font).unwrap().is_none());

            let mut staged = Dialog::new(Canvas::record(size[0], size[1]), size, scale, font);
            assert!(staged.help(&guide, |_| false).unwrap());
            let hud = staged.canvas.finish(font).unwrap().unwrap();
            let mut pixels = vec![0u32; w * h];
            Image::from_slice_mut(FormatCode::A8R8G8B8, w, h, &mut pixels, w * 4, false)
                .unwrap()
                .composite32(
                    Operation::Src,
                    &image,
                    None,
                    (0, 0),
                    (0, 0),
                    (0, 0),
                    size.into(),
                );
            let [x, y] = hud.origin.map(|n| n as usize);
            let [width, height] = hud.size.map(|n| n as usize);
            assert_eq!(pixels.iter().filter(|&&p| p != 0).count(), width * height);
            let crop = pixels
                .chunks_exact(w)
                .skip(y)
                .take(height)
                .flat_map(|row| &row[x..x + width]);
            assert!(
                crop.flat_map(|p| p.to_ne_bytes())
                    .eq(hud.pixels().iter().copied())
            );
            let selection = pixels
                .chunks_exact(w)
                .rposition(|row| row.contains(&(0xff000000 | ACTIVE)));
            assert!(selection.is_some_and(|row| row > y + height / 2));
        }
    }
}
