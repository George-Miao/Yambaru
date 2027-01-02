use std::rc::Rc;

use smithay::utils::{Logical, Physical, Point, Rectangle};
use smithay::wayland::compositor::with_states;
use yambaru_color::style::Role;
use yambaru_core::control::Lifetime;
use yambaru_core::geometry::Rect;
use yambaru_core::motion;
use yambaru_core::presented::Fit;
use yambaru_render::effects::{Animation, Event};
use yambaru_render::{Draw, Error, Format, Layout, Texture, Window};

use super::super::{Rotation, SampleKind, buffer};
use super::{Opacity, Pixels, Receipt, Sample, Scene, State, damage};
use crate::session::layer::Band;
use crate::session::projected::{self, Projection};
use crate::session::scene::{Layer, Queued};
use crate::session::workspaces::{Visual, WorkspaceFrame};

type Bounds = Rectangle<i32, Logical>;
type Location = Point<f64, Logical>;

// Keep the original logical geometry and texel crop, not last frame's
// rounded pixels. A disappearing tree can be sampled repeatedly without
// drifting, querying the destroyed role or retaining a client buffer.
pub(super) struct Body {
    pub lifetime: Lifetime,
    parts: Vec<Part>,
}

#[derive(Clone, Copy)]
pub(super) struct Part {
    pub index: usize,
    pub bounds: Bounds,
    pub source: [f32; 4],
}

pub(super) struct Fill {
    pub rect: Pixels,
    pub color: [u8; 4],
    texture: Rc<Texture>,
}

impl Fill {
    pub fn draw(&self) -> Draw<'_> {
        Draw {
            size: [self.rect.size.w as u32, self.rect.size.h as u32],
            ..Draw::new(&self.texture, [self.rect.loc.x, self.rect.loc.y])
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct View<'a> {
    pub origin: Location,
    pub scale: f64,
    pub plan: &'a WorkspaceFrame,
    pub previous: Option<&'a Receipt>,
    hook: bool,
}

impl View<'_> {
    pub fn map(self, rect: [f64; 4], outer: Option<&Fit>) -> [f32; 4] {
        self.physical(rect, outer).map(|v| v as f32)
    }

    fn physical(self, [x, y, r, b]: [f64; 4], outer: Option<&Fit>) -> [f64; 4] {
        let (x, y) = outer.map_or((x, y), |fit| fit.map(x, y));
        let (r, b) = outer.map_or((r, b), |fit| fit.map(r, b));
        [
            x - self.origin.x,
            y - self.origin.y,
            r - self.origin.x,
            b - self.origin.y,
        ]
        .map(|v| v * self.scale)
    }

    fn group(
        self,
        first: usize,
        count: usize,
        projection: Projection,
        visual: Option<&Visual>,
        outer: Option<&Fit>,
        ghost: bool,
    ) -> Window {
        let fit = projection.fit;
        let bounds = match outer {
            Some(_) => self.map(fit.bounds(), outer),
            None => projected::body(fit, self.origin, self.scale).map(|v| v as f32),
        };
        let clip = projected::viewport(fit, self.origin, self.scale, outer);
        let scale = (self.scale * outer.map_or(1., Fit::scale)) as f32;
        let mut window = Window::plain(first, count, clip);
        if let Some(style) = projection.style {
            window.style = style;
            window.scale = scale;
            window.bounds = bounds;
            window.role = Role::Preview;
        }
        if let Some(v) = visual {
            window.role = v.role;
            window.opacity = v.sample.opacity;
            if self.hook {
                window.animation = Some(animation(v.fit, v.sample, scale));
            }
        } else if ghost {
            window.role = Role::Active;
            window.opacity = 0.55;
            window.style.ring = 0;
        }
        window
    }
}

fn edges(rect: Rect) -> [f64; 4] {
    [
        rect.origin.x.into(),
        rect.origin.y.into(),
        rect.right() as f64,
        rect.bottom() as f64,
    ]
}

fn animation(fit: Fit, sample: motion::Sample, scale: f32) -> Animation {
    let event = match sample.event {
        motion::Event::Open => Event::Open,
        motion::Event::Resize | motion::Event::Expand => Event::Resize,
        motion::Event::Close => Event::Close,
        motion::Event::Move | motion::Event::Settle | motion::Event::Stable => Event::Stable,
    };
    let [l, t, r, b] = fit.bounds();
    let stable = event == Event::Stable;
    Animation {
        event,
        progress: if stable { 1. } else { sample.progress },
        seconds: if stable {
            0.
        } else {
            sample.elapsed.as_secs_f32()
        },
        extent: [r - l, b - t].map(|v| v.min(16_777_216.) as f32),
        scale,
    }
}

impl Scene {
    fn sample_band(
        &mut self,
        state: &State,
        id: usize,
        band: Band,
        origin: Location,
        queued: &mut Queued,
    ) {
        let fullscreen = queued
            .workspace
            .as_ref()
            .expect("staged workspace")
            .fullscreen();
        for placement in state.layer_surfaces(id, band, fullscreen) {
            let surface = &placement.surface;
            let location = placement.bounds.loc.to_f64() - origin;
            with_states(surface, |data| {
                if self.sample(surface, data, location, false) {
                    queued.pace(surface, data);
                    queued.shell.push(placement.clone());
                }
            });
        }
    }

    pub(super) fn shell(
        &mut self,
        state: &State,
        id: usize,
        origin: Location,
        queued: &mut Queued,
    ) {
        // Policy and input receipts are front-to-back. Reverse only sampled
        // draws; compositor and client callbacks stay in receipt order.
        self.sample_band(state, id, Band::Above, origin, queued);
        let above = self.samples.len();
        self.sample_band(state, id, Band::Below, origin, queued);
        self.samples.reverse();
        self.image.surfaces.reverse();
        self.overlays = self.samples.len() - above;
    }
}

impl Receipt {
    pub(super) fn layers(
        &mut self,
        state: &mut State,
        origin: Location,
        plan: &WorkspaceFrame,
        layers: &mut Vec<Layer>,
        previous: Option<&Self>,
    ) -> Result<(), Error> {
        let view = View {
            origin,
            plan,
            previous,
            scale: self.scene.scale,
            hook: state.window_hook.is_some(),
        };
        for &(rect, color) in plan.preview_fills() {
            let [l, t, r, b] = view
                .map(edges(rect), None)
                .map(|v| (v + 0.5).floor() as i32);
            let Some(rect) = Pixels::from_extremities((l, t), (r, b)).intersection(self.scene.clip)
            else {
                continue;
            };
            let [r, g, b, a] = color.components().map(|c| (c * 255.).round() as u8);
            let color = [b, g, r, a];
            let texture = match self
                .fills
                .iter()
                .chain(previous.into_iter().flat_map(|p| &p.fills))
                .find(|f| f.color == color)
            {
                Some(fill) => fill.texture.clone(),
                None => Rc::new(state.buffers.renderer().upload(
                    Layout {
                        size: [1, 1],
                        format: Format::Argb8888,
                        stride: 4,
                        offset: 0,
                    },
                    &color,
                )?),
            };
            self.fills.push(Fill {
                rect,
                color,
                texture,
            });
        }

        self.departing(view);
        // Stage and receipt order is front-to-back; Vulkan consumes the
        // opposite order. A disappearing body occupies its old stack slot,
        // never the place of a new occupant of a recycled window id.
        let mut accepted = Vec::with_capacity(layers.len());
        let mut remaining = 32 * 1024 * 1024u64;
        let mut chunks = layers
            .chunk_by(|a, b| projection(a).target == projection(b).target)
            .rev()
            .peekable();
        for visual in plan.visuals().iter().rev() {
            if visual.frozen {
                if let Some(previous) = previous {
                    self.frozen(view, visual, previous, &mut remaining);
                }
                continue;
            }
            if let Some(tree) = chunks.next_if(|tree| projection(&tree[0]).target == visual.target)
            {
                self.live(state, view, tree, Some(visual), None, &mut accepted);
            }
        }
        for tree in chunks {
            let workspace = projection(&tree[0]).target.placement.workspace;
            let outer = plan
                .preview_fits()
                .iter()
                .find(|(id, _)| *id == workspace)
                .map(|(_, fit)| fit);
            self.live(state, view, tree, None, outer, &mut accepted);
        }
        layers.retain(|_| accepted.pop().unwrap());
        self.scene.overlays = self.scene.samples.len();
        let first = self.scene.overlays;
        let members = self.scene.members.take();
        for layer in plan.ghost_layers().iter().rev() {
            self.project(view, layer, None, true);
        }
        self.scene.members = members;
        let count = self.scene.samples.len() - first;
        if count > 0 {
            let ghost = projection(&plan.ghost_layers()[0]);
            self.windows
                .push(view.group(first, count, ghost, None, None, true));
        }
        Ok(())
    }

    fn departing(&mut self, view: View<'_>) {
        let plan = view.plan;
        let page = plan.departing();
        if page.layers.is_empty() {
            return;
        }
        // Render the outgoing page locally, never in captures, mirrors,
        // membership, presentation feedback or the next closing snapshot.
        let members = self.scene.members.take();
        let mut trees = page
            .layers
            .chunk_by(|a, b| projection(a).target == projection(b).target)
            .rev()
            .peekable();
        let mut parts = Vec::new();
        for visual in page.visuals.iter().rev() {
            let Some(tree) = trees.next_if(|tree| projection(&tree[0]).target == visual.target)
            else {
                continue;
            };
            let first = self.scene.samples.len();
            let p = projection(&tree[0]);
            let cacheable = !view.hook && plan.cacheable(p);
            parts.clear();
            for layer in tree.iter().rev() {
                if let Some(part) = self.project(view, layer, None, true) {
                    self.scene.samples[part.index].kind = SampleKind::Departing;
                    if cacheable {
                        parts.push(part);
                    }
                }
            }
            let count = self.scene.samples.len() - first;
            if count > 0 {
                let mut window = view.group(first, count, p, None, None, false);
                window.role = visual.role;
                window.opacity = visual.opacity;
                if view.hook
                    && let Some(sample) = plan.departing_sample(visual.target)
                {
                    window.animation = Some(animation(visual.fit, sample, window.scale));
                }
                if count == tree.len() && cacheable {
                    self.page_tile(view, p, window, &parts);
                }
                self.windows.push(window);
            }
        }
        self.scene.members = members;
    }

    fn live(
        &mut self,
        state: &State,
        view: View<'_>,
        tree: &[Layer],
        visual: Option<&Visual>,
        outer: Option<&Fit>,
        accepted: &mut Vec<bool>,
    ) {
        let first = self.scene.samples.len();
        let body = projection(&tree[tree.len() - 1]);
        let cacheable = !view.hook && body.style.is_some() && view.plan.cacheable(body);
        let mut count = 0;
        let mut parts = Vec::new();
        for layer in tree.iter().rev() {
            let p = projection(layer);
            let private = self.scene.members.is_none() || state.private_window(&layer.window);
            let part = self.project(view, layer, outer, private);
            // A local shortcut can select this receipt later without ever
            // starting a portal stream. Preserve its original restrictions.
            if (state.desktop() || self.indicator.is_some())
                && !private
                && let Some(part) = &part
                && (p.popup || state.transient_window(&layer.window))
            {
                self.scene.samples[part.index].kind = SampleKind::Transient;
            }
            accepted.push(part.is_some());
            if !p.popup
                && let Some(part) = part
            {
                count += 1;
                if visual.is_some() || cacheable {
                    parts.push(part);
                }
            }
        }
        if count == 0 {
            return;
        }
        if body.style.is_some() {
            let window = view.group(first, count, body, visual, outer, false);
            // Popups and incomplete trees keep their live draw indices.
            if count == tree.len() && cacheable {
                self.page_tile(view, body, window, &parts);
            }
            self.windows.push(window);
        }
        if let Some(visual) = visual {
            self.bodies.push(Body {
                lifetime: visual.lifetime,
                parts,
            });
        }
    }

    fn project(
        &mut self,
        view: View<'_>,
        layer: &Layer,
        outer: Option<&Fit>,
        private: bool,
    ) -> Option<Part> {
        let mut p = projection(layer);
        // A slide cuts coverage, not the sampling transform. Crop once in
        // stationary space, then move the entire draw behind the scissor.
        // Recomputing a clipped f32 source can select a different texel on
        // a magnified viewport, even with an integer displacement.
        let page = if !p.popup
            && outer.is_none()
            && let Some(mut by) = p.fit.translation()
        {
            let delta = Point::<i32, Physical>::from((by.pixels.x, by.pixels.y));
            let extent =
                Pixels::from_size((by.size.width() as i32, by.size.height() as i32).into());
            by.pixels = Default::default();
            p.fit = p.fit.translated(by);
            Some((delta, extent))
        } else {
            None
        };
        let mut raster = if p.style.is_some() || self.scene.members.is_none() {
            p.grouped(
                layer.bounds,
                view.origin,
                view.scale,
                self.scene.clip,
                outer,
            )
        } else {
            p.raster(
                layer.bounds,
                view.origin,
                view.scale,
                self.scene.clip,
                outer,
            )
        }?;
        let mut destination = raster.visible;
        if let Some((delta, extent)) = page {
            destination.loc += delta;
            raster.full.loc += delta.to_f64();
            raster.visible = destination.intersection(extent)?;
            // The upright mode may include a final pixel beyond the page.
            // Never extend the scissor into that strip.
            if destination.intersection(self.scene.clip) != Some(raster.visible) {
                destination = raster.visible;
            }
        }
        let index = self.scene.samples.len();
        let patch = with_states(&layer.surface, |data| {
            let sample = buffer::sample(data)?;
            let patch = sample
                .damage_base
                .and_then(|base| damage::project(&sample, &raster).map(|rect| (base, rect)));
            self.scene
                .push(&layer.surface, data, sample, destination, private)
                .then_some(patch)
        })?;
        let sample = &mut self.scene.samples[index];
        sample.patch = patch;
        let source = sample.source;
        crop(sample, raster.full, destination);
        if self.scene.members.is_none() {
            sample.feedback = None;
        }
        Some(Part {
            index,
            bounds: layer.bounds,
            source,
        })
    }

    fn frozen(&mut self, view: View<'_>, visual: &Visual, previous: &Self, remaining: &mut u64) {
        let Some(body) = previous
            .bodies
            .iter()
            .find(|body| body.lifetime == visual.lifetime)
        else {
            return;
        };
        let mut budget = *remaining;
        let first = self.scene.samples.len();
        let mut parts = Vec::new();
        let p = Projection {
            target: visual.target,
            fit: visual.fit,
            style: Some(visual.style),
            page: None,
            popup: false,
        };
        for part in &body.parts {
            let Some(raster) =
                p.grouped(part.bounds, view.origin, view.scale, self.scene.clip, None)
            else {
                continue;
            };
            let old = &previous.scene.samples[part.index];
            let [w, h] = old.texture.size();
            let Some(left) = budget.checked_sub(u64::from(w) * u64::from(h) * 4) else {
                // Admission is all-or-nothing for a surviving subtree.
                self.scene.samples.truncate(first);
                self.scene.image.surfaces.truncate(first);
                return;
            };
            budget = left;
            let mut sample = Sample {
                texture: old.texture.clone(),
                format: old.format,
                patch: None,
                color: old.color,
                source: part.source,
                transform: old.transform,
                private: true,
                kind: SampleKind::Exit,
                feedback: None,
                opaque: Opacity::Unknown,
            };
            crop(&mut sample, raster.full, raster.visible);
            let commit = previous.scene.image.surfaces[part.index].0;
            parts.push(Part {
                index: self.scene.samples.len(),
                ..*part
            });
            self.scene.image.surfaces.push((commit, raster.visible));
            self.scene.samples.push(sample);
        }
        if !parts.is_empty() {
            *remaining = budget;
            self.windows
                .push(view.group(first, parts.len(), p, Some(visual), None, false));
            self.bodies.push(Body {
                lifetime: visual.lifetime,
                parts,
            });
        }
    }
}

fn projection(layer: &Layer) -> Projection {
    layer.projection.expect("workspace layer")
}

// Clip in the presented orientation, then undo the buffer transform. In
// particular a 90-degree buffer's left edge is its final raw texture row.
fn crop(sample: &mut Sample, full: Rectangle<f64, Physical>, visible: Pixels) {
    if full == visible.to_f64() {
        return;
    }
    sample.source = crop_source(sample, sample.source, full, visible);
    if matches!(sample.opaque, Opacity::Region(..)) {
        sample.opaque = Opacity::Unknown;
    }
}

fn crop_source(
    sample: &Sample,
    source: [f32; 4],
    full: Rectangle<f64, Physical>,
    visible: Pixels,
) -> [f32; 4] {
    if full == visible.to_f64() {
        return source;
    }
    let rect = visible.to_f64();
    let delta = rect.loc - full.loc;
    let x = [delta.x / full.size.w, (delta.x + rect.size.w) / full.size.w];
    let y = [delta.y / full.size.h, (delta.y + rect.size.h) / full.size.h];
    let flip = |[a, b]: [f64; 2]| [1. - b, 1. - a];
    let (u, v) = match sample.transform {
        Rotation::Normal => (x, y),
        Rotation::Rotate90 => (y, flip(x)),
        Rotation::Rotate180 => (flip(x), flip(y)),
        Rotation::Rotate270 => (flip(y), x),
        Rotation::Flipped => (flip(x), y),
        Rotation::Flipped90 => (y, x),
        Rotation::Flipped180 => (x, flip(y)),
        Rotation::Flipped270 => (flip(y), flip(x)),
    };
    let [x, y, w, h] = source;
    let edge = |start: f32, length: f32, [a, b]: [f64; 2]| {
        let min = (f64::from(start) + a * f64::from(length)) as f32;
        (
            min.min((start + length).next_down()),
            ((b - a) * f64::from(length)) as f32,
        )
    };
    let (x, w) = edge(x, w, u);
    let (y, h) = edge(y, h, v);
    let [width, height] = sample.texture.size();
    [x, y, w.min(width as f32 - x), h.min(height as f32 - y)]
}
