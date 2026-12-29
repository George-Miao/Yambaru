use std::io::{self, Write};

use smithay::output::Output;
use smithay::reexports::pixman::{Box32, Color, Operation};
use smithay::utils::Rectangle;

use super::{Canvas, Font, Hud, State, Targets};
use crate::session::native;

// Reuse the immutable crop through cursor updates and in-flight submissions.
// A change replaces it rather than modifying a prior frame's damage history.
pub(in crate::session::workspaces) struct Counter {
    rate: Option<u32>,
    size: [i32; 2],
    height: i32,
    hud: Option<Hud>,
}

impl State {
    pub(super) fn fps_hud(
        &mut self,
        id: usize,
        output: &Output,
        size: [i32; 2],
        targets: &Targets,
    ) -> io::Result<Option<Hud>> {
        let lab = self.workspaces.as_ref().expect("workspace session");
        if lab.fps.is_none()
            || self.locked()
            || self.picking()
            || self.dragging()
            || lab.dialog.is_some()
            || lab.navigation.active()
            || !targets.obstructions.is_empty()
        {
            return Ok(None);
        }
        let lab = self.workspaces.as_mut().unwrap();
        let counters = lab.fps.as_mut().unwrap();
        let rate = native::fps(output);
        let font = lab.labels.font(output.current_scale().fractional_scale());
        let height = font.height();
        if let Some(previous) = counters.get(&id)
            && previous.rate == rate
            && previous.size == size
            && previous.height == height
        {
            return Ok(previous.hud.clone());
        }
        let hud = draw(font, size, rate)?;
        counters.insert(
            id,
            Counter {
                rate,
                size,
                height,
                hud: hud.clone(),
            },
        );
        Ok(hud)
    }
}

fn draw(font: Font<'_>, [width, height]: [i32; 2], rate: Option<u32>) -> io::Result<Option<Hud>> {
    const LEN: usize = u32::MAX.ilog10() as usize + 1 + " FPS".len();
    let mut buf = [0; LEN];
    let text = if let Some(rate) = rate {
        let mut out = &mut buf[..];
        write!(out, "{rate} FPS")?;
        let used = LEN - out.len();
        str::from_utf8(&buf[..used]).expect("decimal frame rate")
    } else {
        "-- FPS"
    };
    let pad = font.height() / 3;
    let margin = 2 * pad;
    let w = font.width(text);
    let h = font.height() + pad;
    let rect = Box32 {
        x1: margin,
        y1: height - margin - h,
        x2: margin + w + 2 * pad,
        y2: height - margin,
    };
    if rect.x2 > width || rect.y1 < 0 {
        return Ok(None);
    }
    let mut canvas = Canvas::record(width, height);
    canvas.fill(Operation::Src, Color::from_u32(0xff121e2c), [rect])?;
    let line = Rectangle::new((margin + pad, rect.y1).into(), (w, h).into());
    canvas.text(font, line, text);
    canvas.finish(font)
}
