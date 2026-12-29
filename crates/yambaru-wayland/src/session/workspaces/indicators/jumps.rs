//! Keep the full decimal shortcut beside its card, outside the preview fit.

use std::io::{self, Write};

use smithay::output::Output;
use smithay::reexports::pixman::{Box32, Color, Image, Operation};
use smithay::utils::Rectangle;
use yambaru_core::geometry::Rect;
use yambaru_core::navigation::Preview;
use yambaru_core::scene;

use super::{ACTIVE, Canvas, Font, Hud, IDLE, MARGIN, State, WorkspaceFrame};
use crate::session::layer::Band;
use crate::session::projected;

impl State {
    pub(super) fn jump_hud(
        &self,
        id: usize,
        output: &Output,
        plan: &mut WorkspaceFrame,
        image: Option<&mut Image<'static, 'static>>,
    ) -> io::Result<Option<Hud>> {
        if !matches!(plan.preview, Some(Preview::Overview { .. }))
            || self.locked()
            || self.picking()
            || plan.picker().is_some()
        {
            return Ok(None);
        }
        let lab = self.workspaces.as_ref().expect("workspace session");
        let font = lab.labels.font(output.current_scale().fractional_scale());
        let (mut canvas, size) = if let Some(image) = image {
            // The chips are opaque, so styled heads need no intermediate blend.
            image.set_clip_region32(None).map_err(io::Error::other)?;
            let size = [image.width() as i32, image.height() as i32];
            (Canvas::direct(image), size)
        } else {
            let size = crate::session::render::upright_mode(output)
                .ok_or_else(|| io::Error::other("missing HUD mode"))?
                .size;
            (Canvas::record(size.w, size.h), [size.w, size.h])
        };
        // Top and overlay surfaces composite after the HUD. Treat even a
        // click-through or translucent overlap as obscured on both backends.
        let blocked = |chip: &Box32| {
            let origin = output.current_location().to_f64();
            let scale = output.current_scale().fractional_scale();
            self.layer_surfaces(id, Band::Above, plan.fullscreen())
                .any(|item| {
                    let start = item.bounds.loc.to_f64();
                    let end = start + item.bounds.size.to_f64().to_point();
                    let a = projected::pixel(start, origin, scale);
                    let b = projected::pixel(end, origin, scale);
                    a.x < f64::from(chip.x2)
                        && a.y < f64::from(chip.y2)
                        && b.x > f64::from(chip.x1)
                        && b.y > f64::from(chip.y1)
                })
        };
        if !draw(
            &mut canvas,
            size,
            lab.heads[&id].1,
            font,
            plan.jump_cards(),
            blocked,
        )? {
            return Ok(None);
        }
        let hud = canvas.finish(font)?;
        plan.show_jumps();
        Ok(hud)
    }
}

struct Chip<'a> {
    bounds: Box32,
    accent: u32,
    text: &'a str,
    ink: i32,
}

fn draw(
    canvas: &mut Canvas<'_>,
    size: [i32; 2],
    spec: scene::Output,
    font: Font<'_>,
    cards: impl Iterator<Item = (usize, Rect, bool)>,
    blocked: impl Fn(&Box32) -> bool,
) -> io::Result<bool> {
    // Preflight previous, selected and next before touching even a direct
    // canvas. A clipped shortcut must not leave any of the others active.
    const DIGITS: usize = usize::MAX.ilog10() as usize + 1;
    let mut buffers = [[0; DIGITS]; 3];
    let mut buffers = buffers.iter_mut();
    let mut chips: [Option<Chip<'_>>; 3] = [const { None }; 3];
    let border = spec.scale.edge(2).max(1) as i32;
    for (i, (number, frame, selected)) in cards.enumerate() {
        let Some(buf) = buffers.next() else {
            return Ok(false);
        };
        let mut out = &mut buf[..];
        write!(out, "{number}")?;
        let used = DIGITS - out.len();
        let text = str::from_utf8(&buf[..used]).expect("decimal digits");
        let ink = font.width(text);
        let Some(bounds) = bounds(spec, size, frame, ink) else {
            return Ok(false);
        };
        if blocked(&bounds)
            || bounds.x2 - bounds.x1 < ink + 2 * border
            || bounds.y2 - bounds.y1 < font.height() + 2 * border
            || chips[..i]
                .iter()
                .flatten()
                .any(|old| old.bounds.y2 > bounds.y1 && old.bounds.y1 < bounds.y2)
        {
            return Ok(false);
        }
        chips[i] = Some(Chip {
            bounds,
            accent: if selected { ACTIVE } else { IDLE },
            text,
            ink,
        });
    }
    if chips[0].is_none() {
        return Ok(false);
    }
    for chip in chips.into_iter().flatten() {
        let b = chip.bounds;
        canvas.fill(
            Operation::Src,
            Color::from_u32(0xff000000 | chip.accent),
            [b],
        )?;
        canvas.fill(
            Operation::Src,
            Color::from_u32(0xff121e2c),
            [Box32 {
                x1: b.x1 + border,
                x2: b.x2 - border,
                y1: b.y1 + border,
                y2: b.y2 - border,
            }],
        )?;
        let x = b.x1 + (b.x2 - b.x1 - chip.ink) / 2;
        let line = Rectangle::new((x, b.y1).into(), (chip.ink, b.y2 - b.y1).into());
        canvas.text(font, line, chip.text);
    }
    Ok(true)
}

fn bounds(spec: scene::Output, size: [i32; 2], frame: Rect, ink: i32) -> Option<Box32> {
    let area = spec.area;
    let x = frame.right() - i64::from(area.origin.x) + i64::from(MARGIN);
    let y = i64::from(frame.origin.y) - i64::from(area.origin.y)
        + i64::from(frame.size.height() / 2)
        - 14;
    let width = (ink as u64 * 120).div_ceil(u64::from(spec.scale.units())) + 12;
    let right = x + width.max(32) as i64;
    let bottom = y + 28;
    if x < 0
        || y < 0
        || right > i64::from(area.size.width())
        || bottom > i64::from(area.size.height())
    {
        return None;
    }
    // A rounded logical mode can extend past the last physical pixel.
    let edge = |value| i32::try_from(spec.scale.edge(value)).ok();
    let b = Box32 {
        x1: edge(x)?,
        x2: edge(right)?,
        y1: edge(y)?,
        y2: edge(bottom)?,
    };
    (b.x2 <= size[0] && b.y2 <= size[1]).then_some(b)
}

#[cfg(test)]
mod tests {
    use yambaru_core::control::ColorKey;
    use yambaru_core::geometry::{Point, Scale, Size};

    use super::*;
    use crate::session::workspaces::labels::Labels;

    #[test]
    fn wider_neighbor_must_fit_the_physical_crop_in_full() {
        let labels = Labels::new().unwrap();
        let font = labels.font(1.5);
        let origin = Point {
            x: i32::MAX - 135,
            y: i32::MIN,
        };
        let spec = scene::Output {
            area: Rect {
                origin,
                size: Size::new(136, 480).unwrap(),
            },
            scale: Scale::new(180).unwrap(),
            color: ColorKey(1),
        };
        let frame = |y| Rect {
            origin: Point {
                x: origin.x + 44,
                y: origin.y + y,
            },
            size: Size::new(48, 152).unwrap(),
        };
        let cards = [(99, frame(4), false), (100, frame(164), true)];
        let record = |width| {
            let mut canvas = Canvas::record(width, 720);
            let shown = draw(
                &mut canvas,
                [width, 720],
                spec,
                font,
                cards.into_iter(),
                |_| false,
            )
            .unwrap();
            (shown, canvas.finish(font).unwrap())
        };
        assert!(matches!(record(203), (false, None)));
        let (true, Some(hud)) = record(204) else {
            panic!("both complete numbers fit");
        };
        assert_eq!(hud.origin, [150, 99]);
        assert_eq!(hud.size, [54, 282]);
    }
}
