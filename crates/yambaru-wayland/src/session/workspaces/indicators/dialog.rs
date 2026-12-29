//! Opaque display dialogs. Both renderers must agree on an unobscured panel
//! before the first pixel is written or a presentation receipt is marked.

use std::io::{self, Write};

use smithay::output::Output;
use smithay::reexports::pixman::{Box32, Color, Image, Operation};
use smithay::utils::Rectangle;

use super::{ACTIVE, Canvas, Font, Hud, State, WorkspaceFrame};
use crate::session::layer::Band;
use crate::session::{cast, projected};

impl State {
    pub(super) fn dialog_hud(
        &self,
        id: usize,
        output: &Output,
        plan: &mut WorkspaceFrame,
        image: Option<&mut Image<'static, 'static>>,
    ) -> io::Result<Option<Hud>> {
        if !plan.dialog() || self.locked() || self.picking() || plan.picker().is_some() {
            return Ok(None);
        }
        let scale = output.current_scale().fractional_scale();
        let lab = self.workspaces.as_ref().expect("workspace session");
        let font = lab.labels.font(scale);
        let (canvas, size) = if let Some(image) = image {
            image.set_clip_region32(None).map_err(io::Error::other)?;
            let size = [image.width() as i32, image.height() as i32];
            (Canvas::direct(image), size)
        } else {
            let size = crate::session::render::upright_mode(output)
                .ok_or_else(|| io::Error::other("missing HUD mode"))?
                .size;
            (Canvas::record(size.w, size.h), [size.w, size.h])
        };
        let mut dialog = Dialog::new(canvas, size, scale, font);
        let origin = output.current_location().to_f64();
        let sharing = self.cast_frame(id).is_some();
        let blocked = |panel: Box32| {
            // The sharing stencil is painted last, including over the cursor.
            if sharing {
                let mut covered = false;
                cast::indicator(size.map(|n| n as u32), |[x, y, w, h], _| {
                    covered |= x < panel.x2 as u32
                        && y < panel.y2 as u32
                        && x + w > panel.x1 as u32
                        && y + h > panel.y1 as u32;
                });
                if covered {
                    return true;
                }
            }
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
        let visible = if plan.key_mode() {
            let Some((name, guide)) = self.command_list() else {
                return Ok(None);
            };
            dialog.commands(name, guide, blocked)?
        } else if plan.help() {
            let Some(guide) = self.shortcut_guide() else {
                return Ok(None);
            };
            dialog.help(guide, blocked)?
        } else {
            dialog.recent(self.recent_rows(), blocked)?
        };
        if !visible {
            return Ok(None);
        }
        let hud = dialog.canvas.finish(font)?;
        plan.show_dialog();
        Ok(hud)
    }
}

pub(super) const POSITION: usize = 2 * (usize::MAX.ilog10() as usize + 1) + 3;

pub(super) fn position(buf: &mut [u8; POSITION], current: usize, total: usize) -> io::Result<&str> {
    let mut out = &mut buf[..];
    write!(out, "{current} / {total}")?;
    let used = POSITION - out.len();
    Ok(str::from_utf8(&buf[..used]).expect("decimal position"))
}

pub(super) struct Dialog<'a> {
    pub canvas: Canvas<'a>,
    pub font: Font<'a>,
    pub pad: i32,
    size: [i32; 2],
    scale: f64,
}

impl<'a> Dialog<'a> {
    pub fn new(canvas: Canvas<'a>, size: [i32; 2], scale: f64, font: Font<'a>) -> Self {
        Self {
            canvas,
            font,
            pad: ((8. * scale).round() as i32).max(2),
            size,
            scale,
        }
    }

    pub fn pixels(&self, logical: f64) -> i32 {
        (logical * self.scale).round() as i32
    }

    pub fn width(&self, logical: f64) -> i32 {
        self.pixels(logical).min(self.size[0] - 2 * self.pad)
    }

    // Prefer the center, then either edge, then fewer neighboring rows.
    pub fn place(
        &self,
        width: i32,
        fixed: i32,
        row: i32,
        limit: usize,
        blocked: impl Fn(Box32) -> bool,
    ) -> Option<(usize, Box32)> {
        (1..=limit).rev().find_map(|count| {
            self.panel(width, count as i32 * row + fixed, &blocked)
                .map(|panel| (count, panel))
        })
    }

    pub fn panel(
        &self,
        width: i32,
        content: i32,
        blocked: impl Fn(Box32) -> bool,
    ) -> Option<Box32> {
        let [w, h] = self.size;
        let x = (w - width) / 2;
        let height = content + 2 * self.pad;
        if height + 2 * self.pad > h {
            return None;
        }
        [(h - height) / 2, self.pad, h - height - self.pad]
            .into_iter()
            .map(|y| Box32 {
                x1: x,
                x2: x + width,
                y1: y,
                y2: y + height,
            })
            .find(|&b| !blocked(b))
    }

    pub fn fill(&mut self, rect: Box32, rgb: u32) -> io::Result<()> {
        self.canvas
            .fill(Operation::Src, Color::from_u32(0xff000000 | rgb), [rect])
    }

    pub fn select(&mut self, row: Box32) -> io::Result<()> {
        self.fill(row, 0x264971)?;
        self.fill(
            Box32 {
                x2: row.x1 + self.pad / 2,
                ..row
            },
            ACTIVE,
        )
    }

    pub fn text(&mut self, x: i32, y: i32, width: i32, height: i32, text: &str) {
        let line = Rectangle::new((x, y).into(), (width, height).into());
        self.canvas.text(self.font, line, text);
    }
}

#[cfg(test)]
pub(super) fn compare(
    font: Font<'_>,
    [w, h]: [usize; 2],
    scale: f64,
    draw: impl Fn(&mut Dialog<'_>) -> io::Result<bool>,
) -> Hud {
    use smithay::reexports::pixman::FormatCode;

    let size = [w as i32, h as i32];
    let mut image = Image::new(FormatCode::A8R8G8B8, w, h, true).unwrap();
    let mut direct = Dialog::new(Canvas::direct(&mut image), size, scale, font);
    assert!(draw(&mut direct).unwrap());
    assert!(direct.canvas.finish(font).unwrap().is_none());

    let mut staged = Dialog::new(Canvas::record(size[0], size[1]), size, scale, font);
    assert!(draw(&mut staged).unwrap());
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
    hud
}
