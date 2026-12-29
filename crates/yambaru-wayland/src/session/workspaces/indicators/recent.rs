//! Display-only switcher. A selection is presentable only with a visible row.

use std::io::{self, Write};

use smithay::output::Output;
use smithay::reexports::pixman::{Box32, Color, Image, Operation};
use smithay::utils::Rectangle;

use super::{ACTIVE, Canvas, Font, Hud, State, WorkspaceFrame};
use crate::session::layer::Band;
use crate::session::projected;

impl State {
    pub(super) fn recent_hud(
        &self,
        id: usize,
        output: &Output,
        plan: &mut WorkspaceFrame,
        image: Option<&mut Image<'static, 'static>>,
    ) -> io::Result<Option<Hud>> {
        if plan.recent().is_none() || self.locked() || self.picking() || plan.picker().is_some() {
            return Ok(None);
        }
        let scale = output.current_scale().fractional_scale();
        let lab = self.workspaces.as_ref().expect("workspace session");
        let font = lab.labels.font(scale);
        let (mut canvas, size) = if let Some(image) = image {
            image.set_clip_region32(None).map_err(io::Error::other)?;
            let size = [image.width() as i32, image.height() as i32];
            (Canvas::direct(image), size)
        } else {
            let size = crate::session::render::upright_mode(output)
                .ok_or_else(|| io::Error::other("missing HUD mode"))?
                .size;
            (Canvas::record(size.w, size.h), [size.w, size.h])
        };
        let origin = output.current_location().to_f64();
        let blocked = |panel: Box32| {
            self.layer_surfaces(id, Band::Above, plan.fullscreen())
                .any(|item| {
                    let start = item.bounds.loc.to_f64();
                    let end = start + item.bounds.size.to_f64().to_point();
                    let a = projected::pixel(start, origin, scale);
                    let b = projected::pixel(end, origin, scale);
                    a.x < f64::from(panel.x2)
                        && a.y < f64::from(panel.y2)
                        && b.x > f64::from(panel.x1)
                        && b.y > f64::from(panel.y1)
                })
        };
        if !draw(&mut canvas, size, scale, font, self.recent_rows(), blocked)? {
            return Ok(None);
        }
        let hud = canvas.finish(font)?;
        plan.show_recent();
        Ok(hud)
    }
}

fn draw(
    canvas: &mut Canvas<'_>,
    [width, height]: [i32; 2],
    scale: f64,
    font: Font<'_>,
    (selected, rows): (usize, &[String]),
    blocked: impl Fn(Box32) -> bool,
) -> io::Result<bool> {
    const CAPACITY: usize = 2 * (usize::MAX.ilog10() as usize + 1) + 3;
    let mut buf = [0; CAPACITY];
    let mut out = &mut buf[..];
    write!(out, "{} / {}", selected + 1, rows.len())?;
    let used = CAPACITY - out.len();
    let position = str::from_utf8(&buf[..used]).expect("decimal position");
    let pixels = |n: f64| (n * scale).round() as i32;
    let pad = pixels(8.).max(2);
    let line = font.height() + 2 * pixels(6.);
    let w = pixels(480.).min(width - 2 * pad);
    let ink = w - 5 * pad;
    if ink < font.width(position).max(12 * font.width("0")) {
        return Ok(false);
    }
    // Preflight the entire panel before touching a direct target. If a shell
    // surface covers the center, try the edges, then fewer neighboring rows.
    let x = (width - w) / 2;
    let placement = (1..=rows.len().min(5)).rev().find_map(|count| {
        let h = (count as i32 + 1) * line + 2 * pad;
        if h + 2 * pad > height {
            return None;
        }
        [(height - h) / 2, pad, height - h - pad]
            .into_iter()
            .map(|y| Box32 {
                x1: x,
                x2: x + w,
                y1: y,
                y2: y + h,
            })
            .find(|&b| !blocked(b))
            .map(|panel| (count, panel))
    });
    let Some((count, panel)) = placement else {
        return Ok(false);
    };
    canvas.fill(Operation::Src, Color::from_u32(0xff121e2c), [panel])?;
    let mut y = panel.y1 + pad;
    let left = x + 3 * pad;
    let text = |x, y, w| Rectangle::new((x, y).into(), (w, line).into());
    canvas.text(font, text(left, y, ink), position);
    let room = ink - font.width(position) - 2 * pad;
    for hint in [
        "Tab next   Release Alt to select   Esc cancel",
        "Release Alt to select   Esc cancel",
        "Esc cancel",
    ] {
        let advance = font.width(hint);
        if advance <= room {
            canvas.text(font, text(left + ink - advance, y, advance), hint);
            break;
        }
    }
    let first = selected.saturating_sub(count / 2).min(rows.len() - count);
    for (i, label) in rows[first..first + count].iter().enumerate() {
        y += line;
        if first + i == selected {
            let row = Box32 {
                x1: x + pad,
                x2: x + w - pad,
                y1: y,
                y2: y + line,
            };
            canvas.fill(Operation::Src, Color::from_u32(0xff264971), [row])?;
            canvas.fill(
                Operation::Src,
                Color::from_u32(0xff000000 | ACTIVE),
                [Box32 {
                    x2: row.x1 + pad / 2,
                    ..row
                }],
            )?;
        }
        canvas.text(font, text(left, y, ink), label);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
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
            let mut canvas = Canvas::record(360, 240);
            let shown = draw(&mut canvas, [360, 240], 1.5, font, (6, &rows), |panel| {
                panel.y2 > available
            })
            .unwrap();
            (shown, canvas.finish(font).unwrap())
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
