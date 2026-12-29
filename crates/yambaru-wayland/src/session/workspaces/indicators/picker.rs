//! Only the text chip needs an upload. Moving an outline never requires
//! rasterizing or retaining a full-screen layer of transparent pixels.

use std::io;

use smithay::output::Output;
use smithay::reexports::pixman::{Box32, Color, Operation};
use smithay::utils::{Physical, Rectangle, Size};

use super::{ACTIVE, Canvas, Font, Hud, INVALID, Mark, State, VALID};
use crate::session::cast::{Choice, Prompt};
use crate::session::render::upright_mode;

struct Instruction<'a> {
    action: &'a str,
    status: &'static str,
    accent: u32,
    swatch: Option<[u8; 3]>,
}

impl<'a> Instruction<'a> {
    const fn new(action: &'a str, status: &'static str, accent: u32) -> Self {
        Self {
            action,
            status,
            accent,
            swatch: None,
        }
    }

    fn sample(action: &'a str, rgb: [u8; 3]) -> Self {
        Self {
            swatch: Some(rgb),
            ..Self::new(action, "Enter shares color", VALID)
        }
    }
}

const PICK: Instruction<'static> =
    Instruction::new("Click to pick a window", "Then Enter shares ID", ACTIVE);
const SHARE: Instruction<'static> =
    Instruction::new("Window selected", "Enter shares window ID", VALID);
const UNAVAILABLE: Instruction<'static> =
    Instruction::new("Window picker", "Unavailable here", INVALID);

const PICK_COLOR: Instruction<'static> =
    Instruction::new("Click to sample color", "Then Enter shares color", ACTIVE);
const READING: Instruction<'static> =
    Instruction::new("Color picker", "Reading sRGB sample", ACTIVE);
const NO_COLOR: Instruction<'static> =
    Instruction::new("Color picker", "Unavailable here", INVALID);

fn sample_label(rgb: [u8; 3]) -> [u8; 12] {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut label = *b"sRGB #000000";
    for (pair, channel) in label[6..].as_chunks_mut::<2>().0.iter_mut().zip(rgb) {
        pair[0] = HEX[usize::from(channel >> 4)];
        pair[1] = HEX[usize::from(channel & 15)];
    }
    label
}

struct Picker<'a> {
    font: Font<'a>,
    size: Size<i32, Physical>,
    scale: f64,
    pad: i32,
}

struct Hint<'a> {
    width: i32,
    height: i32,
    accent: u32,
    swatch: Option<[u8; 3]>,
    labels: [(&'a str, i32, i32); 3],
}

impl State {
    fn picker_layout(&self, output: &Output) -> Option<Picker<'_>> {
        let scale = output.current_scale().fractional_scale();
        Some(Picker {
            font: self.workspaces.as_ref()?.labels.font(scale),
            size: upright_mode(output)?.size,
            scale,
            pad: (6. * scale).round() as i32,
        })
    }

    pub(in crate::session) fn window_prompt_fits(&self, output: &Output) -> bool {
        self.picker_layout(output).is_some_and(|picker| {
            [PICK, SHARE, UNAVAILABLE]
                .into_iter()
                .all(|hint| picker.prompt(hint).is_some())
        })
    }

    pub(in crate::session) fn color_prompt_fits(&self, output: &Output) -> bool {
        self.picker_layout(output).is_some_and(|picker| {
            // Every sRGB value occupies the same twelve ASCII cells.
            let share = Instruction::sample("sRGB #FFFFFF", [255; 3]);
            [PICK_COLOR, NO_COLOR, READING, share]
                .into_iter()
                .all(|hint| picker.prompt(hint).is_some())
        })
    }

    pub(super) fn picker_hint(
        &self,
        mark: Mark,
        output: &Output,
        mut canvas: Canvas<'_>,
    ) -> io::Result<Option<Hud>> {
        let picker = self
            .picker_layout(output)
            .ok_or_else(|| io::Error::other("missing picker layout"))?;
        let dimensions;
        let label;
        let hint = if mark.prompt == Prompt::Screenshot {
            dimensions = (mark.choice == Choice::Region).then(|| {
                format!(
                    "{} x {}   Release to save",
                    mark.area.size.w, mark.area.size.h
                )
            });
            let Some(hint) = picker.screenshot(mark.cursor, dimensions.as_deref()) else {
                return Ok(None);
            };
            hint
        } else {
            let instruction = match (mark.prompt, mark.choice) {
                (Prompt::PickWindow, Choice::Window(_)) => PICK,
                (Prompt::ShareWindow, Choice::Window(_)) => SHARE,
                (Prompt::PickColor, Choice::Window(_)) => PICK_COLOR,
                (Prompt::ReadingColor, Choice::Window(_)) => READING,
                (Prompt::ShareColor(rgb), Choice::Window(_)) => {
                    label = sample_label(rgb);
                    Instruction::sample(str::from_utf8(&label).expect("ASCII sRGB label"), rgb)
                }
                (Prompt::PickColor | Prompt::ReadingColor | Prompt::ShareColor(_), _) => NO_COLOR,
                _ => UNAVAILABLE,
            };
            picker
                .prompt(instruction)
                .ok_or_else(|| io::Error::other("picker prompt does not fit"))?
        };
        let Hint {
            width,
            height,
            accent,
            swatch,
            labels,
        } = hint;
        let Picker {
            font,
            size,
            scale,
            pad,
        } = picker;
        let x = (size.w - width) / 2;
        let pointer = self.pointer.current_location() - output.current_location().to_f64();
        // Keep a small selection visible even if the pointer crosses the
        // middle of the screen. When neither side fits, avoid the pointer.
        let above = mark.area.loc.y;
        let below = size.h - above - mark.area.size.h;
        let y = if above.max(below) >= height {
            if above > below {
                pad.min(above - height)
            } else {
                size.h - height - pad.min(below - height)
            }
        } else if pointer.y * scale >= f64::from(size.h) * 0.5 {
            pad.min(size.h - height)
        } else {
            (size.h - pad - height).max(0)
        };
        let chip = Box32 {
            x1: x,
            y1: y,
            x2: x + width,
            y2: y + height,
        };
        canvas.fill(Operation::Src, Color::from_u32(Mark::INK), [chip])?;
        canvas.fill(
            Operation::Src,
            Color::from_u32(0xff000000 | accent),
            [Box32 {
                x2: x + pad / 2,
                ..chip
            }],
        )?;
        if let Some([r, g, b]) = swatch {
            let left = x + 2 * pad;
            let top = y + pad;
            let right = left + font.height();
            let bottom = top + font.height();
            canvas.fill(
                Operation::Src,
                Color::from_u32(0xffffffff),
                [Box32 {
                    x1: left,
                    y1: top,
                    x2: right,
                    y2: bottom,
                }],
            )?;
            canvas.fill(
                Operation::Src,
                Color::from_u32(u32::from_be_bytes([255, r, g, b])),
                [Box32 {
                    x1: left + 1,
                    y1: top + 1,
                    x2: right - 1,
                    y2: bottom - 1,
                }],
            )?;
        }
        for (text, dx, dy) in labels {
            let room = width - 3 * pad - dx;
            if room <= 0 {
                break;
            }
            let line = Rectangle::new(
                (x + 2 * pad + dx, y + pad + dy).into(),
                (room, font.height()).into(),
            );
            canvas.text(font, line, text);
        }
        canvas.finish(font)
    }
}

impl Picker<'_> {
    // Wrap only between complete instructions. Admission must leave enough
    // room to move the whole prompt to the side away from the pointer.
    fn prompt<'a>(&self, hint: Instruction<'a>) -> Option<Hint<'a>> {
        let room = self.size.w - 5 * self.pad;
        let mut labels = [("", 0, 0); 3];
        let (mut x, mut y, mut width) = (0, 0, 0);
        let inset = if hint.swatch.is_some() {
            self.font.height() + self.pad
        } else {
            0
        };
        let parts = [(hint.action, inset), (hint.status, 0), ("Esc cancels", 0)];
        for (label, (text, offset)) in labels.iter_mut().zip(parts) {
            let advance = offset + self.font.width(text);
            if advance > room {
                return None;
            }
            if x + advance > room {
                x = 0;
                y += self.font.height();
            }
            *label = (text, x + offset, y);
            x += advance;
            width = width.max(x);
            x += 2 * self.pad;
        }
        let height = y + self.font.height() + 2 * self.pad;
        (self.size.h >= 2 * (height + 2 * self.pad)).then_some(Hint {
            width: width + 3 * self.pad,
            height,
            accent: hint.accent,
            swatch: hint.swatch,
            labels,
        })
    }

    fn screenshot<'a>(&self, cursor: bool, dimensions: Option<&'a str>) -> Option<Hint<'a>> {
        let font = self.font;
        let pad = self.pad;
        let height = font.height() + 2 * pad;
        let accent = if cursor { VALID } else { ACTIVE };
        let cursor = if cursor {
            "C cursor: on"
        } else {
            "C cursor: off"
        };
        let suffix = "   Esc cancel";
        let full = "Drag region   Click window   Enter output";
        let room = self.size.w - 6 * pad;
        let trailing = font.width(cursor) + font.width(suffix);
        let action = match dimensions {
            Some(text) => text,
            None if font.width(full) + trailing < room => full,
            None => "Drag  Click  Enter",
        };
        let first = font.width(action);
        let extra = if first + trailing < room {
            suffix
        } else {
            "   Esc"
        };
        let second = first + 2 * pad;
        let third = second + font.width(cursor);
        let width = (third + font.width(extra) + 3 * pad).min(self.size.w - 2 * pad);
        (width > 2 * pad && self.size.h >= height).then_some(Hint {
            width,
            height,
            accent,
            swatch: None,
            labels: [(action, 0, 0), (cursor, second, 0), (extra, third, 0)],
        })
    }
}
