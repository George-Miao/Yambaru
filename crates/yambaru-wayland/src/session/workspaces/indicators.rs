//! Keep displayed drop targets and overview shortcuts in the same receipt
//! as their pixels. Display-only counters never participate in hit testing.

use std::io;

use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::output::Output;
use smithay::reexports::pixman::{Box32, Color, Image, Operation};
use smithay::utils::Rectangle;
use yambaru_core::drag::{Kind, Preview};
use yambaru_core::geometry::{Point, Rect, Size};
use yambaru_core::{OutputId, scene};

use super::super::cast::Mark;
use super::super::{State, projected};
use super::hud::Canvas;
use super::labels::Font;
use super::{Hud, Targets, WorkspaceFrame, Workspaces};

mod commands;
mod dialog;
mod fps;
mod help;
mod jumps;
mod picker;
mod recent;
mod shelf;
#[cfg(all(test, feature = "test-input"))]
mod tests;

pub(super) use self::fps::Counter;
pub(super) use self::shelf::Shelf;

const ACTIVE: u32 = 0x80b5ff;
const IDLE: u32 = 0x617186;
const VIEW: u32 = 0xbf9bff;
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
    preview: &'a Preview,
    pointer: Point,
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
        let size = [image.width() as i32, image.height() as i32];
        let hud = if self.drag_active() {
            let canvas = if self.scene_profile().is_some() {
                Canvas::record(size[0], size[1])
            } else {
                Canvas::direct(image)
            };
            self.drag_hud(id, output, canvas, targets)?
        } else {
            self.fps_hud(id, output, size, targets)?
        };
        if let Some(hud) = hud {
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
        &mut self,
        id: usize,
        output: &Output,
        plan: &mut WorkspaceFrame,
    ) -> io::Result<Option<Hud>> {
        let Some(lab) = &self.workspaces else {
            return Ok(None);
        };
        if plan.preview.is_some() {
            return self.jump_hud(id, output, plan, None);
        }
        if plan.dialog() {
            return self.dialog_hud(id, output, plan, None);
        }
        if plan.picker().is_none() && !self.drag_active() && lab.fps.is_none() {
            return Ok(None);
        }
        let size = crate::session::render::upright_mode(output)
            .ok_or_else(|| io::Error::other("missing HUD mode"))?
            .size;
        if let Some(mark) = plan.picker() {
            return self.picker_hint(mark, output, Canvas::record(size.w, size.h));
        }
        if self.drag_active() {
            return self.drag_hud(
                id,
                output,
                Canvas::record(size.w, size.h),
                &mut plan.targets,
            );
        }
        self.fps_hud(id, output, [size.w, size.h], &plan.targets)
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

    fn drag_hud(
        &self,
        id: usize,
        output: &Output,
        canvas: Canvas<'_>,
        targets: &mut Targets,
    ) -> io::Result<Option<Hud>> {
        let Some(preview) = self.drag_preview() else {
            return Ok(None);
        };
        let lab = self.workspaces.as_deref().expect("workspace session");
        let (head, spec) = lab.heads[&id];
        let pointer = self.pointer.current_location().to_i32_floor::<i32>();
        let mut foreground = Foreground {
            lab,
            head,
            spec,
            canvas,
            font: lab.labels.font(output.current_scale().fractional_scale()),
            preview,
            pointer: Point {
                x: pointer.x,
                y: pointer.y,
            },
        };
        foreground.feedback()?;
        if let Some(kind @ (Kind::Move | Kind::Share)) = self.drag_kind() {
            foreground.destinations(targets, kind)?;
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
        let preview = self.preview;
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
        Ok(())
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
}
