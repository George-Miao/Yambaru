//! The page describes live key bindings. There is no selection or search field.

use std::io;

use smithay::reexports::pixman::Box32;

use super::dialog::{Dialog, POSITION, position};
use crate::session::keyboard::Guide;

impl Dialog<'_> {
    pub(super) fn commands(
        &mut self,
        name: &str,
        guide: &Guide,
        blocked: impl Fn(Box32) -> bool,
    ) -> io::Result<bool> {
        let font = self.font;
        let pad = self.pad;
        let width = self.width(832.);
        let ink = width - 2 * pad;
        let page = guide.selected() / Guide::PAGE;
        let first = page * Guide::PAGE;
        let count = (guide.len() - first).min(Guide::PAGE);
        let rows = (first..first + count).map(|i| guide.row(i).expect("command on this page"));
        let Some(keys) = rows.clone().map(|row| font.width(&row.keys)).max() else {
            return Ok(false);
        };
        let mut buf = [0; POSITION];
        let pages = guide.len().div_ceil(Guide::PAGE);
        let number = position(&mut buf, page + 1, pages)?;
        let advance = font.width(number);
        let title = font.width(name);
        if keys > ink || title > ink {
            return Ok(false);
        }
        // Never elide part of a mode name. On narrow outputs move the
        // counter down beside the controls instead.
        let below = title + pad + advance > ink;
        let room = if below { ink - advance - pad } else { ink };
        let hints = [
            "Press a shortcut to run   PageUp/PageDown browse   Esc cancel",
            "Press a key   PgUp/PgDn   Esc cancel",
            "Press key PgUp/PgDn Esc cancel",
        ];
        let Some(hint) = hints.into_iter().find(|hint| font.width(hint) <= room) else {
            return Ok(false);
        };

        // Page keys move by a whole chunk. Dropping neighboring rows as in
        // search results would skip commands. Try tighter spacing and then
        // two columns instead. Never abbreviate a modifier or the final key.
        // Even the longest escaped scalar followed by an ellipsis must fit.
        let inline = keys + pad + 11 * font.width("0");
        let stacked = inline > ink;
        let lines = if stacked { 2 } else { 1 };
        let layout = [1, 2].into_iter().find_map(|columns| {
            let column = (ink - (columns - 1) * 2 * pad) / columns;
            if columns > 1 && (column < inline || count < 2) {
                return None;
            }
            let height = count.div_ceil(columns as usize) as i32;
            [pad, pad / 4].into_iter().find_map(|spacing| {
                let line = font.height() + spacing;
                let content = (2 + height * lines) * line;
                self.panel(width, content, &blocked)
                    .map(|panel| (panel, column, height, line))
            })
        });
        let Some((panel, column, height, line)) = layout else {
            return Ok(false);
        };

        self.fill(panel, 0x121e2c)?;
        let left = panel.x1 + pad;
        let top = panel.y1 + pad;
        self.fill(
            Box32 {
                y2: top + line,
                ..panel
            },
            0x20515b,
        )?;
        let prefix = "Mode: ";
        let start = font.width(prefix);
        let mut x = left;
        if !below && start + title + pad + advance <= ink {
            self.text(x, top, start, line, prefix);
            x += start;
        }
        self.text(x, top, title, line, name);
        let footer = panel.y2 - pad - line;
        let y = if below { footer } else { top };
        self.text(left + ink - advance, y, advance, line, number);
        self.text(left, footer, room, line, hint);

        let inset = ((line - font.height()) / 4).max(1);
        for (index, row) in rows.enumerate() {
            let index = index as i32;
            let x = left + (index / height) * (column + 2 * pad);
            let y = top + line + (index % height) * lines * line;
            let width = font.width(&row.keys);
            self.fill(
                Box32 {
                    x1: x - pad / 2,
                    x2: x + width + pad / 2,
                    y1: y + inset,
                    y2: y + line - inset,
                },
                0x344258,
            )?;
            self.text(x, y, width, line, &row.keys);
            if stacked {
                self.text(x, y + line, column, line, &row.title);
            } else {
                self.text(x + keys + pad, y, column - keys - pad, line, &row.title);
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::super::Canvas;
    use super::super::dialog::compare;
    use super::*;
    use crate::session::keyboard::{GuideRow, Trigger};
    use crate::session::workspaces::labels::Labels;

    fn command(i: usize) -> GuideRow {
        GuideRow {
            keys: char::from(b'A' + i as u8).into(),
            title: format!("Action {i}"),
            mode: "Mode",
            trigger: Trigger::Press,
        }
    }

    #[test]
    fn a_page_is_fully_visible_or_leaves_no_ink() {
        let labels = Labels::new().unwrap();
        let font = labels.font(1.);
        let guide = Guide::new((0..8).map(command).collect::<Vec<_>>());
        let render = |w, h, above| {
            let mut dialog = Dialog::new(Canvas::record(w, h), [w, h], 1., font);
            let shown = dialog
                .commands("Arrange", &guide, |panel| panel.y1 < above)
                .unwrap();
            (shown, dialog.canvas.finish(font).unwrap())
        };
        assert!(matches!(render(192, 180, 0), (false, None)));
        assert!(matches!(render(320, 120, 0), (false, None)));
        assert!(matches!(render(320, 180, 60), (false, None)));
        let (true, Some(hud)) = render(320, 180, 32) else {
            panic!("all eight shortcuts fit below the obstruction");
        };
        assert!(hud.origin[1] >= 32);
        assert!(hud.origin[1] + hud.size[1] as i32 <= 180);
    }

    #[test]
    fn short_displays_show_every_key_and_label_on_its_own_page() {
        let labels = Labels::new().unwrap();
        let font = labels.font(1.);
        let render = |guide: &Guide| {
            let mut dialog = Dialog::new(Canvas::record(320, 180), [320, 180], 1., font);
            assert!(dialog.commands("Arrange", guide, |_| false).unwrap());
            dialog.canvas.finish(font).unwrap().unwrap()
        };
        let commands = || (0..18).map(command).collect::<Vec<_>>();
        let mut guide = Guide::new(commands());
        let first = render(&guide);
        assert!(guide.input(109, None));
        let second = render(&guide);
        assert!(guide.input(109, None));
        let last = render(&guide);
        assert!(guide.input(104, None));
        assert!(render(&guide) == second);
        assert!(guide.input(104, None));
        assert!(render(&guide) == first);
        for i in 0..18 {
            for change_key in [true, false] {
                let mut rows = commands();
                if change_key {
                    rows[i].keys = "Z".into();
                } else {
                    rows[i].title = "Different".into();
                }
                let mut changed = Guide::new(rows);
                assert_eq!(render(&changed) != first, i < 8);
                changed.input(109, None);
                assert_eq!(render(&changed) != second, (8..16).contains(&i));
                changed.input(109, None);
                assert_eq!(render(&changed) != last, i >= 16);
            }
        }
    }

    #[test]
    fn command_pages_match_direct_pixels_at_both_font_sizes() {
        let labels = Labels::new().unwrap();
        let guide = Guide::new((0..12).map(command).collect::<Vec<_>>());
        for (size, scale) in [([320, 180], 1.), ([400, 225], 1.25), ([960, 720], 1.5)] {
            let draw = |name| {
                compare(labels.font(scale), size, scale, |dialog| {
                    dialog.commands(name, &guide, |_| false)
                })
            };
            assert!(draw("Arrange") != draw("Another"));
        }
    }

    #[test]
    fn long_chords_stack_without_hiding_the_first_modifier() {
        let labels = Labels::new().unwrap();
        let font = labels.font(1.);
        let draw = |keys: &str, name| {
            let guide = Guide::new(vec![GuideRow {
                keys: keys.into(),
                title: "月 Move to another workspace".into(),
                ..command(0)
            }]);
            let mut dialog = Dialog::new(Canvas::record(320, 180), [320, 180], 1., font);
            let shown = dialog.commands(name, &guide, |_| false).unwrap();
            (shown, dialog.canvas.finish(font).unwrap())
        };
        let name = "Long-mode-name-ending-in-digit-1";
        let chord = "Alt+Super+Ctrl+Shift+Backspace";
        let (true, Some(alt)) = draw(chord, name) else {
            panic!("the full combination fits above its label");
        };
        let (true, Some(plain)) = draw("Super+Ctrl+Shift+Backspace", name) else {
            panic!("the shorter combination fits too");
        };
        assert!(alt != plain);
        let (true, Some(other)) = draw(chord, "Long-mode-name-ending-in-digit-2") else {
            panic!("both mode names fit in full");
        };
        assert!(alt != other);
        assert!(matches!(
            draw("Alt+Super+Ctrl+Shift+XF86AudioLowerVolume", name),
            (false, None)
        ));
    }
}
