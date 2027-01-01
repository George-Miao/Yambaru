//! The opt-in workspace keeps Smithay in charge of SHM access and sampling.
//! Each sampled layer goes through an isolated transparent ARGB scratch, never
//! over another encoded layer. Resolve the resulting linear scene once.

mod pixels;
mod shade;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::rc::Rc;
use std::{io, mem};

use smithay::backend::renderer::element::{Element, Id, RenderElement, UnderlyingStorage};
use smithay::backend::renderer::pixman::{PixmanError, PixmanRenderer};
use smithay::backend::renderer::utils::CommitCounter;
use smithay::backend::renderer::{Bind, Color32F, Frame, Renderer, TextureFilter};
use smithay::output::Output;
use smithay::reexports::pixman::{FormatCode, Image, Operation};
use smithay::utils::{Physical, Rectangle, Transform};
use yambaru_color::style::{Role, Style};
use yambaru_core::WorkspaceId;
use yambaru_core::control::Target;
use yambaru_core::geometry::PixelRect;
use yambaru_core::presented::Fit;

pub(in crate::session) use self::pixels::overlay;
use self::pixels::{Light, Plane, Repaint, screen, solid};
pub(in crate::session) use self::shade::Snapshot;
use self::shade::View;
use super::{Draft, Drafts, Layer, Location, Pass, Pixels, Sample, pixel, prepare};

type Bitmap = Image<'static, 'static>;

#[derive(Clone)]
pub(in crate::session) struct Visual {
    pub target: Target,
    pub fit: Fit,
    pub role: Role,
    pub style: Style,
    pub opacity: f32,
    pub snapshot: Option<Snapshot>,
}

/// A paint-only stack below the incoming workspace. Kept out of the
/// admitted layer list, cast monitors and retained closing-image cache.
#[derive(Default)]
pub(in crate::session) struct Departing {
    pub layers: Vec<Layer>,
    pub visuals: Vec<Visual>,
}

pub(in crate::session) struct Scene<'a> {
    pub visuals: &'a [Visual],
    pub departing: &'a mut Departing,
    pub damage: &'a [PixelRect],
    pub backdrop: &'a mut [Option<Sample>],
    pub cast: Option<&'a mut Drafts>,
}

struct Cached {
    keys: Vec<Key>,
    snapshot: Snapshot,
}

// Smithay advances the damage serial only for non-empty damage. Match the
// attachment too: a new buffer can change coverage (ARGB to XRGB) without
// changing geometry. Never combine a cached body with a new opacity proof.
#[derive(PartialEq)]
struct Key {
    id: Id,
    buffer: Id,
    commit: CommitCounter,
    alpha: f32,
    visible: Pixels,
    full: Rectangle<f64, Physical>,
    transform: Transform,
    source: Rectangle<f64, Physical>,
}

impl Key {
    fn new(renderer: &mut PixmanRenderer, (element, raster, transform, source): &Sample) -> Self {
        let Some(UnderlyingStorage::Wayland(buffer)) = element.underlying_storage(renderer) else {
            unreachable!("Wayland surface element without Wayland storage")
        };
        Self {
            id: element.id().clone(),
            buffer: Id::from_wayland_resource(&**buffer),
            commit: element.current_commit(),
            alpha: element.alpha(),
            visible: raster.visible,
            full: raster.full,
            transform: *transform,
            source: *source,
        }
    }

    fn changed(
        renderer: &mut PixmanRenderer,
        previous: &[Self],
        samples: &[Option<Sample>],
    ) -> Option<Vec<Self>> {
        let current = samples.iter().flatten();
        if previous.len() == current.clone().count()
            && previous
                .iter()
                .zip(current.clone())
                .all(|(old, sample)| *old == Self::new(renderer, sample))
        {
            return None;
        }
        Some(current.map(|sample| Self::new(renderer, sample)).collect())
    }
}

// Traverse front-to-back. An insertion/removal doesn't damage every surface
// whose index shifted. Only reversed pairs of otherwise unchanged surfaces
// can change their overlap. Keep at most one such box per surface.
fn panel_damage(previous: &[Key], current: &[Key]) -> Vec<Pixels> {
    let mut damage = Vec::new();
    // Aligned ends cannot cross another panel. Account for revisions there
    // even when a different surface was inserted or retired in the middle.
    let mut aligned = |old: &Key, new: &Key| {
        if old.id != new.id {
            return false;
        }
        if old != new {
            damage.push(old.visible);
            if old.visible != new.visible {
                damage.push(new.visible);
            }
        }
        true
    };
    let prefix = previous
        .iter()
        .zip(current)
        .take_while(|&(a, b)| aligned(a, b))
        .count();
    let previous = &previous[prefix..];
    let current = &current[prefix..];
    let suffix = previous
        .iter()
        .rev()
        .zip(current.iter().rev())
        .take_while(|&(a, b)| aligned(a, b))
        .count();
    let previous = &previous[..previous.len() - suffix];
    let current = &current[..current.len() - suffix];

    // Only a restacked middle needs pairwise comparisons. A changed sample
    // counts as a new placement here; retire its unmatched old box below.
    let mut seen = BTreeMap::<usize, Pixels>::new();
    for panel in current {
        let visible = panel.visible;
        let Some(z) = previous.iter().position(|old| old == panel) else {
            damage.push(visible);
            continue;
        };
        if let Some(crossed) = seen
            .range(z..)
            .filter_map(|(_, area)| area.intersection(visible))
            .reduce(Pixels::merge)
        {
            damage.push(crossed);
        }
        seen.insert(z, visible);
    }
    for (z, old) in previous.iter().enumerate() {
        if !seen.contains_key(&z) {
            damage.push(old.visible);
        }
    }
    damage
}

/// One per output. Discard with a rejected plan or removed output. Only the
/// display base contains Bottom/Background; body snapshots stay isolated.
#[derive(Default)]
pub(in crate::session) struct Canvas {
    base: Option<Bitmap>,
    backdrop: Vec<Key>,
    scratch: Option<Bitmap>,
    live: BTreeMap<Target, Cached>,
}

impl Canvas {
    pub(in crate::session) fn draw(
        &mut self,
        renderer: &mut PixmanRenderer,
        output: &Output,
        image: &mut Bitmap,
        layers: &mut Vec<Layer>,
        scene: Scene<'_>,
    ) -> io::Result<Vec<(Target, Snapshot)>> {
        let repaint = self.repaint(renderer, output, image, layers, scene)?;
        self.resolve(image, repaint);
        Ok(self
            .live
            .iter()
            .map(|(&id, entry)| (id, entry.snapshot.clone()))
            .collect())
    }

    fn repaint(
        &mut self,
        renderer: &mut PixmanRenderer,
        output: &Output,
        image: &Bitmap,
        layers: &mut Vec<Layer>,
        scene: Scene<'_>,
    ) -> io::Result<Repaint> {
        let full = screen(image);
        let mut base = self.base.take().filter(|image| screen(image) == full);
        let fresh = base.is_none();
        if fresh {
            base = Some(
                Image::new(FormatCode::X8R8G8B8, image.width(), image.height(), true)
                    .map_err(io::Error::other)?,
            );
            self.live.clear();
        }
        let mut painter = Painter::new(renderer, output, &mut self.scratch, full);
        let mut repaint = loop {
            let changed = Key::changed(painter.renderer, &self.backdrop, scene.backdrop);
            let mut repaint = if fresh {
                Repaint::single(Plane::new(full, background())?)
            } else {
                let extra = changed
                    .as_ref()
                    .map_or_else(Vec::new, |current| panel_damage(&self.backdrop, current));
                Repaint::damaged(scene.damage, full, &extra, background())?
            };
            let expected = changed.as_ref().unwrap_or(&self.backdrop).len();
            if expected != 0 && repaint.planes().next().is_some() {
                painter.panels(&mut repaint, scene.backdrop)?;
                // A read refusal retires the entire sample, not just this
                // damage tile. Rebuild from the same prior base and surviving
                // stack; each rejection removes at least one candidate.
                if scene.backdrop.iter().flatten().count() < expected {
                    continue;
                }
            }
            if let Some(current) = changed {
                self.backdrop = current;
            }
            break repaint;
        };
        if !scene.departing.layers.is_empty() {
            painter.render(
                &mut scene.departing.layers,
                &scene.departing.visuals,
                &[],
                &mut repaint,
                None,
            )?;
        }
        let mut monitors = scene
            .cast
            .into_iter()
            .flat_map(Drafts::iter_mut)
            .filter_map(|draft| Monitor::new(draft, full));
        let mut cache = Cache {
            previous: mem::take(&mut self.live),
            current: &mut self.live,
            remaining: 32 * 1024 * 1024,
            first: monitors.next(),
            others: monitors.collect(),
        };
        painter.render(layers, scene.visuals, &[], &mut repaint, Some(&mut cache))?;
        for monitor in cache.monitors() {
            monitor.pixels.store(&mut monitor.draft.image);
        }
        self.base = base;
        Ok(repaint)
    }

    fn resolve(&mut self, image: &mut Bitmap, mut repaint: Repaint) {
        let full = screen(image);
        let base = self.base.as_mut().expect("prepared display base");
        repaint.store(base);
        // Presentation may rotate through different scanout images. Labels,
        // methods, front panels, drag and cursor are applied after this copy.
        image.composite32(
            Operation::Src,
            base,
            None,
            (0, 0),
            (0, 0),
            (0, 0),
            (full.size.w, full.size.h),
        );
    }
}

fn cropped(rect: PixelRect, full: Pixels) -> Option<Pixels> {
    let x = |v: i64| v.clamp(0, full.size.w.into()) as i32;
    let y = |v: i64| v.clamp(0, full.size.h.into()) as i32;
    let a = (x(rect.left), y(rect.top));
    let b = (x(rect.right), y(rect.bottom));
    (a.0 < b.0 && a.1 < b.1).then(|| Pixels::from_extremities(a, b))
}

fn background() -> pixels::Light {
    solid(Color32F::new(0.05, 0.07, 0.09, 1.))
}

struct Cache<'a> {
    previous: BTreeMap<Target, Cached>,
    current: &'a mut BTreeMap<Target, Cached>,
    remaining: usize,

    // Keep the ordinary single export or mirror inline.
    first: Option<Monitor<'a>>,
    others: Vec<Monitor<'a>>,
}

impl<'a> Cache<'a> {
    fn monitors(&mut self) -> impl Iterator<Item = &mut Monitor<'a>> {
        self.first.iter_mut().chain(&mut self.others)
    }
}

// Only the current, unstyled and detached body can be shared between the
// passes. Resolve it over a fresh permitted backdrop, never a screen cache.
struct Monitor<'a> {
    draft: &'a mut Draft,
    pixels: Repaint,
    // Store depth alongside the actual mask, not the display sample: a
    // texture may fail rasterization after its redaction has been painted.
    blocks: Vec<(usize, Pixels)>,
}

impl<'a> Monitor<'a> {
    fn new(draft: &'a mut Draft, full: Pixels) -> Option<Self> {
        let Ok(plane) = Plane::new(full, background()) else {
            draft.failed = true;
            return None;
        };
        Some(Self {
            draft,
            pixels: Repaint::single(plane),
            blocks: Vec::new(),
        })
    }

    fn mask(&mut self, depth: usize, samples: &[Option<Sample>]) {
        for (_, raster, ..) in samples.iter().flatten() {
            let area = raster.visible;
            self.blocks.push((depth, area));
            for mut dst in self.pixels.planes() {
                for y in area.loc.y..area.loc.y + area.size.h {
                    dst.row(area.loc.x, y, area.size.w).fill(background());
                }
            }
        }
    }

    fn occlude(
        &mut self,
        depth: usize,
        view: View,
        visual: &Visual,
        viewport: [f32; 4],
        body: &[Option<Sample>],
    ) {
        let style = visual.style;
        if visual.opacity < 1. || style.opacity < 255 {
            return;
        }
        let Some(clip) = super::hard_clip(viewport, screen(&self.draft.image)) else {
            return;
        };
        let bounds = view.bounds(visual.fit);
        let radius = visual.fit.radius() * view.scale;
        let push = |area| self.blocks.push((depth, area));
        if style.backdrop_dim == 255 {
            super::solid_parts(bounds, radius, None, clip, push);
            return;
        }
        if style.ring != 0 {
            super::solid_parts(
                bounds,
                radius,
                Some(f64::from(style.ring) * view.scale),
                clip,
                push,
            );
        }
        for (element, raster, ..) in body.iter().flatten() {
            if super::opaque(element) {
                super::solid_parts(bounds, radius, None, raster.visible, |area| {
                    self.blocks.push((depth, area))
                });
            }
        }
    }
}

struct Painter<'a> {
    renderer: &'a mut PixmanRenderer,
    output: &'a Output,
    scratch: &'a mut Option<Bitmap>,
    view: View,
    full: Pixels,
}

impl<'a> Painter<'a> {
    fn new(
        renderer: &'a mut PixmanRenderer,
        output: &'a Output,
        scratch: &'a mut Option<Bitmap>,
        full: Pixels,
    ) -> Self {
        let view = View {
            origin: output.current_location().to_f64(),
            scale: output.current_scale().fractional_scale(),
        };
        Self {
            renderer,
            output,
            scratch,
            view,
            full,
        }
    }

    fn render(
        &mut self,
        layers: &mut Vec<Layer>,
        visuals: &[Visual],
        workspaces: &[(WorkspaceId, Fit)],
        repaint: &mut Repaint,
        mut cache: Option<&mut Cache<'_>>,
    ) -> io::Result<()> {
        let mut samples = prepare(
            self.renderer,
            self.output,
            self.full,
            layers,
            workspaces,
            true,
        )?;
        self.renderer
            .upscale_filter(TextureFilter::Nearest)
            .map_err(io::Error::other)?;
        let result = (|| {
            // Both lists are front-to-back, with each tree contiguous. An
            // outgoing visual has no layers at all, even if its ID is reused.
            let mut end = layers.len();
            for visual in visuals.iter().rev() {
                let outer = workspaces
                    .iter()
                    .find(|(id, _)| *id == visual.target.placement.workspace)
                    .map(|(_, fit)| fit);
                let view = outer.map_or(self.view, |fit| self.view.workspace(fit));
                let viewport =
                    super::viewport(visual.fit, self.view.origin, self.view.scale, outer);
                if let Some(copy) = &visual.snapshot {
                    for mut dst in repaint.planes() {
                        view.paint(&mut dst, visual, copy, viewport);
                    }
                    continue;
                }
                let mut start = end;
                while start > 0
                    && layers[start - 1]
                        .projection
                        .is_some_and(|p| p.target == visual.target)
                {
                    start -= 1;
                }
                let behind = end;
                let group = &mut samples[start..end];
                let split = layers[start..end]
                    .partition_point(|layer| layer.projection.is_some_and(|p| p.popup));
                end = start;
                let (popups, body) = group.split_at_mut(split);
                for monitor in cache.as_deref_mut().into_iter().flat_map(Cache::monitors) {
                    if !monitor.draft.allowed.contains_key(&visual.target) {
                        monitor.mask(start + split, body);
                    }
                }
                if visual.opacity == 0. || visual.style.opacity == 0 {
                    body.fill_with(|| None);
                } else if let Some(copy) = self.body(visual, view, body, cache.as_deref_mut())? {
                    for mut dst in repaint.planes() {
                        view.paint(&mut dst, visual, &copy, viewport);
                    }
                    for monitor in cache.as_deref_mut().into_iter().flat_map(Cache::monitors) {
                        if !monitor.draft.allowed.contains_key(&visual.target) {
                            continue;
                        }
                        let visual = Visual {
                            style: monitor.draft.style(visual.style),
                            snapshot: None,
                            ..*visual
                        };
                        for mut dst in monitor.pixels.planes() {
                            view.paint(&mut dst, &visual, &copy, viewport);
                        }
                        monitor.occlude(behind, view, &visual, viewport, body);
                    }
                }
                // Menus and dialogs follow the pose but do not inherit the
                // silhouette. They must never enter the retained close image.
                if !popups.is_empty() {
                    for monitor in cache.as_deref_mut().into_iter().flat_map(Cache::monitors) {
                        monitor.mask(start, popups);
                    }
                    for mut dst in repaint.planes() {
                        self.layers(&mut dst, popups)?;
                    }
                }
            }
            if end != 0 {
                return Err(io::Error::other(
                    "workspace layers do not match the visual stack",
                ));
            }
            Ok(())
        })();
        self.renderer
            .upscale_filter(TextureFilter::Linear)
            .map_err(io::Error::other)?;
        result?;
        for monitor in cache.into_iter().flat_map(Cache::monitors) {
            monitor.draft.record(
                layers,
                &samples,
                mem::take(&mut monitor.blocks),
                |p, area, covered| {
                    let ring = f64::from(p.style.expect("styled projection").ring);
                    if p.fit.radius() == 0. && ring == 0. {
                        return !super::occluded(covered, area);
                    }
                    let view = self.view;
                    super::body_exposed(covered, area, view.bounds(p.fit), |x, y| {
                        let d = p.fit.distance(
                            view.origin.x + x / view.scale,
                            view.origin.y + y / view.scale,
                        );
                        (d + ring) * view.scale < 0.5
                    })
                },
            );
        }
        let mut drawn = samples.into_iter();
        layers.retain(|_| drawn.next().unwrap().is_some());
        Ok(())
    }

    fn body(
        &mut self,
        visual: &Visual,
        view: View,
        samples: &mut [Option<Sample>],
        mut cache: Option<&mut Cache<'_>>,
    ) -> io::Result<Option<Snapshot>> {
        let Some(area) = extent(samples) else {
            return Ok(None);
        };
        let bounds = view.bounds(visual.fit);
        if let Some(cache) = cache.as_mut()
            && let Some(old) = cache.previous.remove(&visual.target)
            && old.snapshot.bounds == bounds
            && old.snapshot.bytes() <= cache.remaining
            && old.keys.len() == samples.iter().flatten().count()
            && old
                .keys
                .iter()
                .zip(samples.iter().flatten())
                .all(|(k, s)| *k == Key::new(self.renderer, s))
        {
            cache.remaining -= old.snapshot.bytes();
            let copy = old.snapshot.clone();
            cache.current.insert(visual.target, old);
            return Ok(Some(copy));
        }
        let mut body = Plane::new(area, [0.; 4])?;
        self.layers(&mut body, samples)?;
        if samples.iter().all(Option::is_none) {
            return Ok(None);
        }
        let copy = Snapshot {
            body: Rc::new(body),
            bounds,
        };
        if let Some(cache) = cache
            && copy.bytes() <= cache.remaining
        {
            cache.remaining -= copy.bytes();
            cache.current.insert(
                visual.target,
                Cached {
                    keys: samples
                        .iter()
                        .flatten()
                        .map(|sample| Key::new(self.renderer, sample))
                        .collect(),
                    snapshot: copy.clone(),
                },
            );
        }
        Ok(Some(copy))
    }

    fn panels(&mut self, repaint: &mut Repaint, samples: &mut [Option<Sample>]) -> io::Result<()> {
        if samples.is_empty() {
            return Ok(());
        }
        self.renderer
            .upscale_filter(TextureFilter::Nearest)
            .map_err(io::Error::other)?;
        let result = repaint
            .planes()
            .try_for_each(|mut plane| self.layers(&mut plane, samples));
        self.renderer
            .upscale_filter(TextureFilter::Linear)
            .map_err(io::Error::other)?;
        result
    }

    fn layers<T: AsMut<[Light]> + AsRef<[Light]>>(
        &mut self,
        dst: &mut Plane<T>,
        layers: &mut [Option<Sample>],
    ) -> io::Result<()> {
        for pending in layers.iter_mut().rev() {
            let Some((element, raster, orientation, source)) = pending else {
                continue;
            };
            let Some(area) = raster.visible.intersection(dst.area) else {
                continue;
            };
            let (w, h) = (area.size.w as usize, area.size.h as usize);
            if self
                .scratch
                .as_ref()
                .is_none_or(|s| s.width() < w || s.height() < h)
            {
                *self.scratch =
                    Some(Image::new(FormatCode::A8R8G8B8, w, h, false).map_err(io::Error::other)?);
            }
            let scratch = self.scratch.as_mut().unwrap();
            let mut local = *raster;
            local.full.loc -= area.loc.to_f64();
            local.visible = Pixels::from_size(area.size);
            let paint = (|| {
                let mut target = self.renderer.bind(scratch)?;
                let mut frame = self
                    .renderer
                    .render(&mut target, area.size, Transform::Normal)?;
                frame.clear(Color32F::TRANSPARENT, &[local.visible])?;
                local.paint(element, &mut frame, orientation.invert(), *source)?;
                frame.finish()
            })();
            match paint {
                Ok(_) => dst.blend(scratch, area),
                Err(
                    PixmanError::BufferAccessError(_)
                    | PixmanError::BufferDestroyed
                    | PixmanError::Unsupported,
                ) => *pending = None,
                Err(error) => return Err(io::Error::other(error)),
            }
        }
        Ok(())
    }
}

fn extent(samples: &[Option<Sample>]) -> Option<Pixels> {
    samples
        .iter()
        .flatten()
        .map(|(_, raster, ..)| raster.visible)
        .reduce(Pixels::merge)
}

// Keep sparse notifications and panels in a transient, damage-bounded pass.
// Each pixel is loaded and resolved once, even across overlapping trees.
pub(super) fn front(
    renderer: &mut PixmanRenderer,
    output: &Output,
    image: &mut Bitmap,
    samples: &mut [Option<Sample>],
) -> io::Result<()> {
    let areas = samples
        .iter()
        .flatten()
        .map(|(_, raster, ..)| raster.visible);
    let mut repaint = Repaint::regions(areas, [0.; 4])?;
    for mut plane in repaint.planes() {
        plane.load(image);
    }
    Painter::new(renderer, output, &mut None, screen(image)).panels(&mut repaint, samples)?;
    repaint.store(image);
    Ok(())
}

// Passive workspace previews, drag feedback and IME overlays consume the same
// layer sampler and linear group compositor without publishing snapshots.
pub(super) fn pass(
    renderer: &mut PixmanRenderer,
    output: &Output,
    image: &mut Bitmap,
    layers: &mut Vec<Layer>,
    pass: Pass<'_>,
) -> io::Result<()> {
    let mut temporary = None;
    let (fits, fills, scratch, ghost) = match pass {
        Pass::Workspace(fits, fills, true, backdrop, None) => {
            (fits, Some((fills, backdrop)), &mut temporary, false)
        }
        Pass::Ghost(cache, true) => (&[][..], None, cache, true),
        Pass::Overlay(true) => (&[][..], None, &mut temporary, false),
        _ => unreachable!("the legacy Pixman path handles unstyled passes"),
    };
    let full = screen(image);
    let mut painter = Painter::new(renderer, output, scratch, full);
    let mut visuals = Vec::new();
    let mut shadow = 0;
    for group in
        layers.chunk_by(|a, b| a.projection.map(|p| p.target) == b.projection.map(|p| p.target))
    {
        let Some(p) = group[0].projection else {
            continue;
        };
        let mut style = p.style.expect("styled projection");
        if ghost {
            style.ring = 0;
            shadow = shadow.max(style.shadow);
        }
        visuals.push(Visual {
            target: p.target,
            fit: p.fit,
            style,
            role: if ghost { Role::Active } else { Role::Preview },
            opacity: if ghost { 0.55 } else { 1. },
            snapshot: None,
        });
    }
    let mut repaint = if let Some((fills, backdrop)) = fills {
        let mut repaint = Repaint::single(Plane::new(full, background())?);
        painter.panels(&mut repaint, backdrop)?;
        for mut plane in repaint.planes() {
            for &(rect, color) in fills {
                if let Some(area) = painter.view.rect(rect, full) {
                    let value = solid(color);
                    for y in area.loc.y..area.loc.y + area.size.h {
                        plane.row(area.loc.x, y, area.size.w).fill(value);
                    }
                }
            }
        }
        repaint
    } else {
        let Some(area) = layers
            .iter()
            .filter_map(|l| {
                l.projection?
                    .grouped(
                        l.bounds,
                        painter.view.origin,
                        painter.view.scale,
                        full,
                        None,
                    )
                    .map(|r| r.visible)
            })
            .reduce(Pixels::merge)
        else {
            layers.clear();
            return Ok(());
        };
        let outset = (f64::from(shadow) * painter.view.scale).ceil() as i64;
        let region = PixelRect {
            left: i64::from(area.loc.x) - outset,
            top: i64::from(area.loc.y) - outset,
            right: i64::from(area.loc.x + area.size.w) + outset,
            bottom: i64::from(area.loc.y + area.size.h) + outset,
        };
        let mut plane = Plane::new(cropped(region, full).expect("visible overlay"), [0.; 4])?;
        plane.load(image);
        Repaint::single(plane)
    };
    painter.render(layers, &visuals, fits, &mut repaint, None)?;
    repaint.store(image);
    Ok(())
}
