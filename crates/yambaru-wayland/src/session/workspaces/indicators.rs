//! Display-only workspace foreground. The presentation receipt tracks visible
//! drop affordances and overview shortcuts, never the glyphs as client layers.

use std::io;

use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::output::Output;
use smithay::reexports::pixman::{Box32, Color, Image, Operation};
use smithay::utils::Rectangle;
use yambaru_core::control::Role;
use yambaru_core::drag::{Kind, Preview};
use yambaru_core::geometry::{Point, Rect, Size};
use yambaru_core::{OutputId, scene};

use super::super::cast::{Choice, Mark};
use super::super::{State, projected};
use super::hud::Canvas;
use super::labels::Font;
use super::{Hud, Targets, WorkspaceFrame, Workspaces};

mod commands;
mod dialog;
mod help;
mod jumps;
mod recent;
mod shelf;
#[cfg(all(test, feature = "test-input"))]
mod tests;

pub(super) use self::shelf::Shelf;

const ACTIVE: u32 = 0x80b5ff;
const IDLE: u32 = 0x617186;
const VIEW: u32 = 0xbf9bff;
const URGENT: u32 = 0xffb642;
const VALID: u32 = 0x4ce6c2;
const INVALID: u32 = 0xff536b;

const MARGIN: i32 = 8;
const WIDTH: i32 = 100;
const HEIGHT: i32 = 24;
const GAP: i32 = 4;

fn badge(x: i32, y: i32, width: i32) -> Rect {
    Rect {
        origin: Point { x, y },
        size: Size::new(width as u32, HEIGHT as u32).unwrap(),
    }
}

struct Foreground<'a> {
    lab: &'a Workspaces,
    head: OutputId,
    spec: scene::Output,
    canvas: Canvas<'a>,
    font: Font<'a>,
    kind: Option<Kind>,
    preview: Option<&'a Preview>,
    pointer: Point,
    idle: Option<Rect>,
    status: Option<Rect>,
}

impl State {
    pub(super) fn draw_foreground(
        &mut self,
        id: usize,
        renderer: &mut PixmanRenderer,
        output: &Output,
        image: &mut Image<'static, 'static>,
        targets: &mut Targets,
    ) -> io::Result<()> {
        if targets.picker.is_some() {
            // The picker is drawn after panels, not under them.
            return Ok(());
        }
        let ghost = self.drag_preview().and_then(|p| p.ghost);
        let lab = self.workspaces.as_mut().expect("workspace session");
        let (_, spec) = lab.heads[&id];
        if ghost.is_none() {
            lab.ghost = None;
        } else if let Some(ghost) = ghost.filter(|r| r.intersection(spec.area).is_some())
            && let Some(source) = lab.scene.control().grab().and_then(|g| g.target())
        {
            let mut layers = Vec::new();
            if lab
                .collect_passive(&mut layers, source, ghost, spec.area)
                .is_some()
            {
                projected::compose(
                    renderer,
                    output,
                    image,
                    &mut layers,
                    projected::Pass::Ghost(&mut lab.ghost, lab.profile.is_some()),
                )?;
            }
        }
        let canvas = if lab.profile.is_some() {
            Canvas::record(image.width() as i32, image.height() as i32)
        } else {
            Canvas::direct(image)
        };
        if let Some(hud) = self.indicators(id, output, canvas, targets)? {
            hud.blend(image)?;
        }
        Ok(())
    }

    pub(super) fn draw_jumps(
        &self,
        id: usize,
        output: &Output,
        image: &mut Image<'static, 'static>,
        plan: &mut WorkspaceFrame,
    ) -> io::Result<()> {
        self.jump_hud(id, output, plan, Some(image))?;
        Ok(())
    }

    pub(super) fn draw_dialog(
        &self,
        id: usize,
        output: &Output,
        image: &mut Image<'static, 'static>,
        plan: &mut WorkspaceFrame,
    ) -> io::Result<()> {
        self.dialog_hud(id, output, plan, Some(image))?;
        Ok(())
    }

    /// Stage only the compositor's display overlay, after accepting the real
    /// client layers. Navigation previews replace the ordinary foreground.
    /// Ghost subtrees are rendered by the destination renderer.
    pub(in crate::session) fn workspace_hud(
        &self,
        id: usize,
        output: &Output,
        plan: &mut WorkspaceFrame,
    ) -> io::Result<Option<Hud>> {
        if self.workspaces.is_none() {
            return Ok(None);
        }
        if plan.preview.is_some() {
            return self.jump_hud(id, output, plan, None);
        }
        if plan.dialog() {
            return self.dialog_hud(id, output, plan, None);
        }
        let size = crate::session::render::upright_mode(output)
            .ok_or_else(|| io::Error::other("missing HUD mode"))?
            .size;
        let canvas = Canvas::record(size.w, size.h);
        if let Some(mark) = plan.picker() {
            return self.picker_hint(mark, output, canvas);
        }
        self.indicators(id, output, canvas, &mut plan.targets)
    }

    pub(super) fn draw_picker(
        &self,
        mark: Mark,
        output: &Output,
        image: &mut Image<'static, 'static>,
    ) -> io::Result<()> {
        image.set_clip_region32(None).map_err(io::Error::other)?;
        let mut canvas = Canvas::direct(image);
        let mut result = Ok(());
        mark.outline(|rect, white| {
            if result.is_ok() {
                let color = Color::from_u32(if white { 0xffffffff } else { Mark::INK });
                result = canvas.fill(
                    Operation::Src,
                    color,
                    [Box32 {
                        x1: rect.loc.x,
                        y1: rect.loc.y,
                        x2: rect.loc.x + rect.size.w,
                        y2: rect.loc.y + rect.size.h,
                    }],
                );
            }
        });
        result?;
        self.picker_hint(mark, output, canvas)?;
        Ok(())
    }

    // Only the text chip needs an upload. Moving an outline never requires
    // rasterizing or retaining a full-screen layer of transparent pixels.
    fn picker_hint(
        &self,
        mark: Mark,
        output: &Output,
        mut canvas: Canvas<'_>,
    ) -> io::Result<Option<Hud>> {
        let scale = output.current_scale().fractional_scale();
        let font = self.workspaces.as_ref().unwrap().labels.font(scale);
        let size = crate::session::render::upright_mode(output)
            .expect("picker output")
            .size;
        let pad = (6. * scale).round() as i32;
        let height = font.height() + 2 * pad;
        let full = "Drag region   Click window   Enter output";
        let short = "Drag  Click  Enter";
        let cursor = if mark.cursor {
            "C cursor: on"
        } else {
            "C cursor: off"
        };
        let suffix = "   Esc cancel";
        let room = size.w - 6 * pad;
        let dimensions;
        let action = if mark.choice == Choice::Region {
            dimensions = format!(
                "{} x {}   Release to save",
                mark.area.size.w, mark.area.size.h
            );
            dimensions.as_str()
        } else if font.width(full) + font.width(cursor) + font.width(suffix) < room {
            full
        } else {
            short
        };
        let extra = if font.width(action) + font.width(cursor) + font.width(suffix) < room {
            suffix
        } else {
            "   Esc"
        };
        let width = (font.width(action) + font.width(cursor) + font.width(extra) + 5 * pad)
            .min(size.w - 2 * pad);
        if width <= 2 * pad || size.h < height {
            return Ok(None);
        }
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
        canvas.fill(
            Operation::Src,
            Color::from_u32(Mark::INK),
            [Box32 {
                x1: x,
                y1: y,
                x2: x + width,
                y2: y + height,
            }],
        )?;
        let accent = if mark.cursor { VALID } else { ACTIVE };
        canvas.fill(
            Operation::Src,
            Color::from_u32(0xff000000 | accent),
            [Box32 {
                x1: x,
                y1: y,
                x2: x + pad / 2,
                y2: y + height,
            }],
        )?;
        let mut line = Rectangle::new((x + 2 * pad, y).into(), (width - 3 * pad, height).into());
        for (text, gap) in [(action, 2 * pad), (cursor, 0), (extra, 0)] {
            if line.size.w <= 0 {
                break;
            }
            canvas.text(font, line, text);
            let advance = font.width(text) + gap;
            line.loc.x += advance;
            line.size.w -= advance;
        }
        canvas.finish(font)
    }

    fn indicators(
        &self,
        id: usize,
        output: &Output,
        canvas: Canvas<'_>,
        targets: &mut Targets,
    ) -> io::Result<Option<Hud>> {
        let kind = self.drag_kind();
        if targets.fullscreen.is_some() && kind.is_none() {
            return Ok(None);
        }
        let lab = self.workspaces.as_deref().expect("workspace session");
        let (head, spec) = lab.heads[&id];
        let pointer = self.pointer.current_location().to_i32_floor::<i32>();
        let mut foreground = Foreground {
            lab,
            head,
            spec,
            canvas,
            font: lab.labels.font(output.current_scale().fractional_scale()),
            kind,
            preview: self.drag_preview(),
            idle: None,
            status: None,
            pointer: Point {
                x: pointer.x,
                y: pointer.y,
            },
        };
        foreground.feedback()?;
        // A resize on a different head must not bring back idle labels
        // here. Move and share still need their visible drop targets.
        if targets.fullscreen.is_none() || matches!(kind, Some(Kind::Move | Kind::Share)) {
            foreground.destinations(targets)?;
        }
        if targets.fullscreen.is_none() {
            if self.idle.presenting && kind.is_none() {
                foreground.status(URGENT, "", "PRESENTING")?;
            }
            foreground.roles(targets)?;
        }
        foreground.canvas.finish(foreground.font)
    }
}

impl Foreground<'_> {
    // Subtract the output origin *before* snapping both logical edges. A
    // crossing ghost keeps its original border; never stroke the output seam.
    fn pixels(&self, rect: Rect) -> Box32 {
        let origin = self.spec.area.origin;
        let edge = |v: i64, start| {
            self.spec
                .scale
                .edge(v - i64::from(start))
                .clamp(i32::MIN.into(), i32::MAX.into()) as i32
        };
        Box32 {
            x1: edge(rect.origin.x.into(), origin.x),
            y1: edge(rect.origin.y.into(), origin.y),
            x2: edge(rect.right(), origin.x),
            y2: edge(rect.bottom(), origin.y),
        }
    }

    fn stroke(&mut self, b: Box32, rgb: u32) -> io::Result<()> {
        let t = self.spec.scale.edge(2).max(1) as i32;
        let color = Color::from_u32(0xff000000 | rgb);
        if b.x1.saturating_add(2 * t) >= b.x2 || b.y1.saturating_add(2 * t) >= b.y2 {
            return self.canvas.fill(Operation::Src, color, [b]);
        }
        let strips = [
            Box32 { y2: b.y1 + t, ..b },
            Box32 { y1: b.y2 - t, ..b },
            Box32 { x2: b.x1 + t, ..b },
            Box32 { x1: b.x2 - t, ..b },
        ];
        self.canvas.fill(Operation::Src, color, strips)
    }

    fn label(&mut self, rect: Rect, accent: u32, prefix: &str, text: &str) -> io::Result<()> {
        let b = self.pixels(rect);
        self.canvas
            .fill(Operation::Over, Color::from_u32(0xe6121e2c), [b])?;
        self.stroke(b, accent)?;
        let pad = self.spec.scale.edge(6) as i32;
        let mut line = Rectangle::new(
            (b.x1 + pad, b.y1).into(),
            (b.x2 - b.x1 - 2 * pad, b.y2 - b.y1).into(),
        );
        self.canvas.text(self.font, line, prefix);
        let advance = self.font.width(prefix);
        line.loc.x += advance;
        line.size.w -= advance;
        self.canvas.text(self.font, line, text);
        Ok(())
    }

    fn feedback(&mut self) -> io::Result<()> {
        let (Some(kind), Some(preview)) = (self.kind, self.preview) else {
            return Ok(());
        };
        let area = self.spec.area;
        if let Some(ghost) = preview.ghost.filter(|r| r.intersection(area).is_some()) {
            self.stroke(
                self.pixels(ghost),
                if preview.valid { ACTIVE } else { INVALID },
            )?;
        }
        for &guide in preview.guides.iter().flatten() {
            if guide.intersection(area).is_some() {
                let bounds = self.pixels(guide);
                if preview.fill_guides {
                    self.canvas.fill(
                        Operation::Src,
                        Color::from_u32(0xff000000 | VALID),
                        [bounds],
                    )?;
                } else {
                    self.stroke(bounds, VALID)?;
                }
            }
        }
        if area.contains(self.pointer) && area.size.height() >= 120 && area.size.width() >= 116 {
            let action = match kind {
                Kind::Move => "MOVE",
                Kind::Share => "SHARE",
                Kind::Resize => "RESIZE",
                Kind::Pan => "PAN",
            };
            let (color, prefix) = if preview.valid {
                (VALID, "")
            } else {
                (INVALID, "NO ")
            };
            self.status(color, prefix, action)?;
        }
        Ok(())
    }

    fn status(&mut self, color: u32, prefix: &str, text: &str) -> io::Result<()> {
        let area = self.spec.area;
        let width = self.width(prefix, text);
        if area.size.height() < (HEIGHT + 2 * MARGIN) as u32
            || area.size.width() < (width + 2 * MARGIN) as u32
        {
            return Ok(());
        }
        let bounds = badge(
            area.origin.x + MARGIN,
            (area.bottom() - i64::from(HEIGHT + MARGIN)) as i32,
            width,
        );
        self.status = Some(bounds);
        self.label(bounds, color, prefix, text)
    }

    fn width(&self, prefix: &str, text: &str) -> i32 {
        let physical = self
            .font
            .width(prefix)
            .saturating_add(self.font.width(text));
        (physical as u64 * 120)
            .div_ceil(u64::from(self.spec.scale.units()))
            .min((i32::MAX - 12) as u64) as i32
            + 12
    }

    fn roles(&mut self, targets: &Targets) -> io::Result<()> {
        let passive = targets.is_passive();
        for (i, (view, fit, _)) in targets.tiles.iter().enumerate() {
            let [left, top, right, bottom] = fit.clip();
            let owner = !passive && self.lab.scene.control().role(view.target) == Some(Role::Owner);
            let urgent = self.lab.urgent(view.target.placement.window);
            let color = if urgent {
                URGENT
            } else if owner {
                VALID
            } else {
                VIEW
            };
            let text = if owner { "CONTROL" } else { "VIEW" };
            let mark = if urgent { "!" } else { "" };
            let width = self.width(mark, text);
            if right.floor() - left.ceil() < f64::from(width + 2 * MARGIN)
                || bottom.floor() - top.ceil() < f64::from(HEIGHT + 2 * MARGIN)
            {
                continue;
            }
            let x = right.floor() as i32 - width - MARGIN;
            let y = top.ceil() as i32 + MARGIN;
            for y in [y, bottom.floor() as i32 - HEIGHT - MARGIN] {
                let rect = badge(x, y, width);
                let covered = self.status.is_some_and(|r| r.intersection(rect).is_some())
                    || self.idle.is_some_and(|r| r.intersection(rect).is_some())
                    || targets
                        .indicators
                        .iter()
                        .any(|(r, _)| r.intersection(rect).is_some())
                    || targets
                        .obstructions
                        .iter()
                        .any(|r| r.intersection(rect).is_some())
                    || targets.tiles[..i].iter().any(|(_, fit, _)| {
                        let [l, t, r, b] = fit.clip();
                        l < rect.right() as f64
                            && t < rect.bottom() as f64
                            && r > f64::from(x)
                            && b > f64::from(y)
                    });
                if !covered {
                    self.label(rect, color, mark, text)?;
                    break;
                }
            }
        }
        Ok(())
    }
}
