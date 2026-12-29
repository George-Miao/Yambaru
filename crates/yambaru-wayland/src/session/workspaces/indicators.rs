//! Foreground of the workspace lab. Only the visible drop affordances go
//! into the presentation receipt. Labels, the ghost and guides never become
//! client layers or change the slot being presented.

use std::io;

use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::output::Output;
use smithay::reexports::pixman::{Box32, Color, Image, Operation};
use smithay::utils::Rectangle;
use yambaru_core::control::Role;
use yambaru_core::drag::{Kind, Preview};
use yambaru_core::geometry::{Point, Rect, Size};
use yambaru_core::{OutputId, scene};

use super::super::{State, projected};
use super::hud::Canvas;
use super::labels::Font;
use super::{Hud, Targets, WorkspaceFrame, Workspaces};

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
                    projected::Pass::Ghost(&mut lab.ghost, lab.profile.map(|p| p.style)),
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

    /// Stage only the compositor's display overlay, after accepting the real
    /// client layers. Navigation previews, unlike drag projections, suppress
    /// all chips. Ghost subtrees are rendered by the destination renderer.
    pub(in crate::session) fn workspace_hud(
        &self,
        id: usize,
        output: &Output,
        plan: &mut WorkspaceFrame,
    ) -> io::Result<Option<Hud>> {
        if plan.preview.is_some() || self.workspaces.is_none() {
            return Ok(None);
        }
        let size = output
            .current_mode()
            .ok_or_else(|| io::Error::other("missing HUD mode"))?
            .size;
        self.indicators(
            id,
            output,
            Canvas::record(size.w, size.h),
            &mut plan.targets,
        )
    }

    fn indicators(
        &self,
        id: usize,
        output: &Output,
        canvas: Canvas<'_>,
        targets: &mut Targets,
    ) -> io::Result<Option<Hud>> {
        let kind = self.drag_kind();
        if targets.fullscreen && kind.is_none() {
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
        if !targets.fullscreen || matches!(kind, Some(Kind::Move | Kind::Share)) {
            foreground.destinations(targets)?;
        }
        if !targets.fullscreen {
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
                self.stroke(self.pixels(guide), VALID)?;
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
            let bounds = badge(
                area.origin.x + MARGIN,
                (area.bottom() - i64::from(HEIGHT + MARGIN)) as i32,
                self.width(prefix, action),
            );
            self.status = Some(bounds);
            self.label(bounds, color, prefix, action)?;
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
