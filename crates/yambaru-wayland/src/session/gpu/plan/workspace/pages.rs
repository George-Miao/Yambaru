//! Cache only local display draws. Every submission still builds its own
//! live receipt, including exact crops for privacy, feedback and capture.
//! Nothing in this module advances presentation state.

use std::rc::Rc;

use smithay::utils::{Physical, Rectangle};
use yambaru_color::style::Role;
use yambaru_core::WorkspaceId;
use yambaru_core::geometry::{Point, Rect};
use yambaru_render::lease::Commit;
use yambaru_render::{Draw, Error, Plan, Renderer, Target, Texture, Window};

use super::super::SampleKind;
use super::layers::{Part, View, crop_source, edges};
use super::{Damage, Pass, Pixels, Receipt, Scene};
use crate::session::projected::{self, Projection};

// Two 4K working images, plus the renderer's reusable per-slot scratch.
const MAX_PIXELS: u64 = 16 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq)]
struct Tile {
    pixels: Pixels,
    source: [f32; 4],
}

struct Grid<'a> {
    view: View<'a>,
    projection: Projection,
    window: Window,
    body: Rectangle<f64, Physical>,
    slice: Slice,
    phase: [f64; 2],
    aligned: bool,
}

#[derive(Clone, Copy, PartialEq)]
struct Slice {
    src: Pixels,
    dst: Pixels,
}

struct Image {
    texture: Texture,
    target: Target,
    backdrop: bool,
}

pub(super) struct Page {
    workspace: WorkspaceId,
    first: usize,
    windows: Vec<Window>,
    tiles: Vec<Tile>,
    slice: Slice,
    phase: [f64; 2],
    aligned: bool,
    image: Option<Rc<Image>>,
}

fn clip(screen: Pixels, bounds: [f32; 4]) -> Option<Pixels> {
    let [x, y, r, b] = bounds.map(|v| (v - 0.5).ceil() as i32);
    let (x, y) = (x.max(0), y.max(0));
    let (r, b) = (r.min(screen.size.w), b.min(screen.size.h));
    (x < r && y < b).then(|| Pixels::from_extremities((x, y), (r, b)))
}

impl Slice {
    // Round the shared seam once in output coordinates, just like the hard
    // window viewport. Anchor each source to the opposite *stationary* edge
    // instead of independently scaling two logical offsets. At 170% those
    // two offsets need not sum to the physical height of the output.
    fn new(screen: Pixels, view: View<'_>, area: Rect, by: Point) -> Option<Self> {
        let local = edges(area);
        let moved = [by.x, by.y, by.x, by.y];
        let translated = std::array::from_fn(|i| local[i] + f64::from(moved[i]));
        let area = clip(screen, view.map(local, None))?;
        let moved = clip(screen, view.map(translated, None))?;
        Self::between(area, moved, by)
    }

    fn between(area: Pixels, moved: Pixels, by: Point) -> Option<Self> {
        let dst = moved.intersection(area)?;
        let mut src = Pixels::new(area.loc, dst.size);
        if by.x < 0 {
            src.loc.x += area.size.w - dst.size.w;
        }
        if by.y < 0 {
            src.loc.y += area.size.h - dst.size.h;
        }
        Some(Self { src, dst })
    }

    fn translated(self, pixels: Pixels) -> Option<Pixels> {
        let mut exposed = pixels.intersection(self.src)?;
        exposed.loc += self.dst.loc - self.src.loc;
        Some(exposed)
    }
}

impl<'a> Grid<'a> {
    fn new(
        scene: &Scene,
        mut view: View<'a>,
        projection: Projection,
        mut window: Window,
        (area, by, viewport): (Rect, Point, Rect),
    ) -> Option<Self> {
        if window.opacity != 1. {
            return None;
        }
        let slice = Slice::new(scene.clip, view, area, by)?;
        let viewport = view.map(edges(viewport.intersection(area)?), None);
        let local = clip(scene.clip, viewport)?;
        // A panel inset may round differently from the moving page seam.
        // Keep the image, but never draw across even one pixel of hard clip.
        let clip_matches = clip(scene.clip, window.clip)? == slice.translated(local)?;

        // Preserve the built image's physical phase across receipts. An
        // unaligned candidate with no image has no phase to preserve.
        // At e.g. 170%, independently rounding the page displacement and
        // an inset can put the client's first row a pixel outside its hit
        // region. Keep the texture through other phases but draw them live.
        let shift = slice.dst.loc - slice.src.loc;
        let phase = view
            .previous
            .and_then(|receipt| {
                receipt.pages.iter().find(|page| {
                    page.workspace == projection.target.placement.workspace && page.image.is_some()
                })
            })
            .map_or_else(
                || {
                    [
                        f64::from(by.x) - f64::from(shift.x) / view.scale,
                        f64::from(by.y) - f64::from(shift.y) / view.scale,
                    ]
                },
                |page| page.phase,
            );
        view.origin.x -= phase[0];
        view.origin.y -= phase[1];
        // A swipe applies its translation in the outer fit; the settling
        // slide has already placed its windows in the translated slots.
        if !view.plan.passive() {
            view.origin.x += f64::from(by.x);
            view.origin.y += f64::from(by.y);
        }
        let snap = |point| projected::pixel(point, view.origin, view.scale);
        let [x, y, r, b] = projection.fit.bounds();
        let body = Rectangle::from_extremities(snap((x, y).into()), snap((r, b).into()))
            .intersection(local.to_f64())?;
        let live = window.bounds;
        let bounds = view.physical(projection.fit.bounds(), None);
        window.bounds = bounds.map(|edge| edge as f32);
        window.clip = viewport;
        // The arriving page can gain focus after its first flip. Role
        // matters only for the ring and gain; retain identical unshaded
        // pixels even when that change lands on a different sample grid.
        if window.style.ring == 0
            && window.style.gain(window.role) == window.style.gain(Role::Active)
        {
            window.role = Role::Active;
        }
        let delta = [shift.x, shift.y, shift.x, shift.y];
        // Translate before quantizing to the renderer's f32. Rounding
        // 163.2 first and then subtracting 221 can change the last bit
        // even though the live edge is on precisely the same grid.
        let aligned = clip_matches
            && bounds
                .iter()
                .enumerate()
                .all(|(i, edge)| (*edge + f64::from(delta[i])) as f32 == live[i]);
        Some(Self {
            view,
            projection,
            window,
            body,
            slice,
            phase,
            aligned,
        })
    }

    fn tile(&mut self, scene: &Scene, part: Part) -> Option<Tile> {
        let sample = &scene.samples[part.index];
        if !matches!(sample.kind, SampleKind::Live | SampleKind::Departing) {
            return None;
        }
        let snap = |point| projected::pixel(point, self.view.origin, self.view.scale);
        let a = self.projection.global(part.bounds, Default::default());
        let b = self
            .projection
            .global(part.bounds, part.bounds.size.to_f64().to_point());
        let full = Rectangle::from_extremities(snap(a), snap(b));
        let pixels = full.intersection(self.body)?.to_i32_round();
        let visible = scene.image.surfaces[part.index].1;
        let shift = self.slice.dst.loc - self.slice.src.loc;
        self.aligned &= self.slice.translated(pixels) == Some(visible) && {
            let local = Pixels::new(visible.loc - shift, visible.size);
            crop_source(sample, part.source, full, local) == sample.source
        };
        Some(Tile {
            pixels,
            source: crop_source(sample, part.source, full, pixels),
        })
    }
}

impl Page {
    pub fn end(&self) -> usize {
        self.first + self.tiles.len()
    }

    pub fn active(&self) -> bool {
        self.aligned && self.image.is_some()
    }

    pub fn len(&self) -> usize {
        self.tiles.len()
    }

    pub fn groups(&self) -> usize {
        self.windows.len()
    }

    pub fn starts_at(&self, index: usize) -> bool {
        self.first == index
    }

    pub fn draw(&self) -> Draw<'_> {
        let image = self.image.as_ref().expect("active page");
        let Slice { src, dst } = self.slice;
        Draw {
            source: [src.loc.x, src.loc.y, src.size.w, src.size.h].map(|v| v as f32),
            size: [dst.size.w as u32, dst.size.h as u32],
            ..Draw::new(&image.texture, [dst.loc.x, dst.loc.y])
        }
    }

    fn matches(&self, scene: &Scene, old: &Self, prior: &Scene) -> bool {
        self.windows == old.windows
            && self.tiles == old.tiles
            && scene.samples[self.first..self.end()]
                .iter()
                .zip(&prior.samples[old.first..old.end()])
                .all(|(a, b)| {
                    Rc::ptr_eq(&a.texture, &b.texture)
                        && a.format == b.format
                        && a.transform == b.transform
                        && a.color == b.color
                        && a.private == b.private
                        && a.kind == b.kind
                })
    }

    fn compose(
        &self,
        scene: &Scene,
        renderer: &mut Renderer,
        pass: &Pass<'_>,
        backdrop: bool,
    ) -> Result<Texture, Error> {
        let mut draws = Vec::with_capacity(self.tiles.len());
        for (tile, sample) in self
            .tiles
            .iter()
            .zip(&scene.samples[self.first..self.end()])
        {
            let px = tile.pixels;
            draws.push(Draw {
                size: [px.size.w as u32, px.size.h as u32],
                source: tile.source,
                color: sample.color,
                transform: sample.transform,
                ..Draw::new(&sample.texture, [px.loc.x, px.loc.y])
            });
        }
        renderer.page(
            Plan {
                target: pass.target,
                deadline: pass.deadline,
                size: [scene.clip.size.w as u32, scene.clip.size.h as u32],
                draws: &draws,
                cursor: None,
                readback: false,
            },
            pass.destination,
            &self.windows,
            backdrop,
        )
    }
}

impl Scene {
    fn repainted(&self, index: usize, old: &Self) -> bool {
        let next = self.image.surfaces[index].0;
        let same = |(prior, _): &(Commit, Pixels)| {
            next.surface == prior.surface
                && next.generation == prior.generation
                && next.epoch == prior.epoch
        };
        let prior = &old.image.surfaces;
        // The outgoing page is painted first. When its children leave the
        // clip, the indices of all incoming surfaces shift together.
        let previous = if prior.get(index).is_some_and(same) {
            index
        } else if let Some(i) = prior.iter().position(same) {
            i
        } else {
            return false;
        };
        !Rc::ptr_eq(&self.samples[index].texture, &old.samples[previous].texture)
    }
}

impl Receipt {
    pub(super) fn page_tile(
        &mut self,
        view: View<'_>,
        projection: Projection,
        window: Window,
        parts: &[Part],
        layout: (Rect, Point, Rect),
    ) {
        // Keep a repainting tree out of its neighbors' image.
        if let Some(old) = view.previous
            && parts
                .iter()
                .any(|p| self.scene.repainted(p.index, &old.scene))
        {
            return;
        }
        let Some(mut grid) = Grid::new(&self.scene, view, projection, window, layout) else {
            return;
        };
        let workspace = projection.target.placement.workspace;
        if self
            .pages
            .last()
            .is_none_or(|p| p.workspace != workspace || p.end() != window.first)
        {
            self.pages.push(Page {
                workspace,
                first: window.first,
                windows: Vec::new(),
                tiles: Vec::with_capacity(parts.len()),
                slice: grid.slice,
                phase: grid.phase,
                aligned: true,
                image: None,
            });
        }
        let page = self.pages.last_mut().unwrap();
        // Collapse a whole renderer group or none of it. A missing child
        // cannot move the window optics onto a neighboring draw.
        let first = page.tiles.len();
        for &part in parts {
            let Some(tile) = grid.tile(&self.scene, part) else {
                page.tiles.truncate(first);
                if first == 0 {
                    self.pages.pop();
                }
                return;
            };
            page.tiles.push(tile);
        }
        page.aligned &= grid.aligned && grid.slice == page.slice && grid.phase == page.phase;
        grid.window.first = first;
        page.windows.push(grid.window);
    }

    // An incomplete tree or popup can split a workspace into several
    // independent runs. Keep one per side in paint order, preferring
    // reusable images to new GPU work.
    fn select_pages(&mut self, prior: Option<&Self>) {
        let size = self.scene.clip.size;
        let pixels = u64::from(size.w as u32) * u64::from(size.h as u32);
        if pixels > MAX_PIXELS {
            self.pages.clear();
            return;
        }
        if self.pages.len() == 1 {
            return;
        }
        let pair = pixels * 2 <= MAX_PIXELS;
        if pair
            && self.pages.len() == 2
            && !self.pages[0].slice.dst.overlaps(self.pages[1].slice.dst)
        {
            return;
        }
        let rank = |page: &&Page| {
            let cached = prior.is_some_and(|old| {
                old.pages.iter().any(|p| {
                    p.workspace == page.workspace
                        && p.image.is_some()
                        && page.matches(&self.scene, p, &old.scene)
                })
            });
            (cached, page.aligned, page.groups(), page.len())
        };
        let best = self.pages.iter().max_by_key(rank).unwrap();
        let other = self
            .pages
            .iter()
            .filter(|p| pair && !p.slice.dst.overlaps(best.slice.dst))
            .max_by_key(rank)
            .map(|p| p.first);
        let first = best.first;
        self.pages
            .retain(|p| p.first == first || Some(p.first) == other);
    }

    pub(super) fn prepare_pages(
        &mut self,
        renderer: &mut Renderer,
        pass: &Pass<'_>,
        prior: Option<&Self>,
        scanout: bool,
    ) -> Result<(), Error> {
        if self.pages.is_empty() {
            return Ok(());
        }
        self.select_pages(prior);
        let size = self.scene.clip.size;
        // A stationary wallpaper or preceding live group can show through
        // a run. Preserve transmitted light even when no panel is present.
        let backdrop = self.below != 0
            || !self.fills.is_empty()
            || self.pages.iter().map(Page::len).sum::<usize>() != self.scene.overlays;
        let mut capacity = None;
        for page in &mut self.pages {
            if let Some(old) = prior
                && let Some(previous) = old.pages.iter().find(|p| p.workspace == page.workspace)
                && let Some(image) = &previous.image
            {
                if !page.matches(&self.scene, previous, &old.scene) {
                    // New exposure, restacking and style changes invalidate
                    // an existing image. Draw live on the transition frame.
                    continue;
                }
                if (!backdrop || image.backdrop)
                    && old.scene.clip == self.scene.clip
                    && old.scene.scale == self.scene.scale
                    && old.resolve.destination.white() == pass.destination.white()
                    && image.target.epoch == pass.target.epoch
                    && image.target.output == pass.target.output
                    && image.target.generation == pass.target.generation
                {
                    page.image = Some(image.clone());
                    continue;
                }
            }
            if !page.aligned {
                continue;
            }
            if capacity.is_none() {
                capacity = Some(renderer.reserve_page_display(
                    [size.w as u32, size.h as u32],
                    pass.destination,
                    scanout,
                    self.clock.is_some(),
                    &self.windows,
                )?);
            }
            if capacity == Some(false) {
                continue;
            }
            match page.compose(&self.scene, renderer, pass, backdrop) {
                Ok(texture) => {
                    page.image = Some(Rc::new(Image {
                        texture,
                        target: pass.target,
                        backdrop,
                    }))
                }
                Err(Error::Busy) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    // Keep ordinary overlay damage when the same pages are used. An
    // admission change must not retain pixels from another composition.
    pub(super) fn page_damage<'a>(
        &self,
        previous: &Self,
        damage: Damage<'a>,
    ) -> Option<Damage<'a>> {
        let mut shown = previous.pages.iter().filter(|p| p.active());
        for page in self.pages.iter().filter(|p| p.active()) {
            let old = shown.next()?;
            if !Rc::ptr_eq(page.image.as_ref()?, old.image.as_ref()?) {
                return None;
            }
        }
        if shown.next().is_some() {
            return None;
        }
        Some(damage)
    }
}

#[cfg(all(test, feature = "test-input"))]
impl super::Workspace {
    pub(in crate::session::gpu) fn page_frame(&self, id: WorkspaceId) -> Option<(u64, usize)> {
        let page = self
            .shown
            .as_ref()?
            .pages
            .iter()
            .find(|p| p.workspace == id && p.active())?;
        Some((page.image.as_ref()?.target.frame, page.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractional_switch_crops_opposite_ends_at_one_physical_seam() {
        const HEIGHT: i32 = 1209;
        const PANEL: i32 = 17;
        let screen = Pixels::from_size((1024, 2056).into());
        let viewport = |dy: i32| {
            let rows = [PANEL, HEIGHT].map(|y| ((y + dy) as f64 * 1.7) as f32);
            clip(screen, [0., rows[0], 1024., rows[1]]).unwrap()
        };
        let area = viewport(0);
        for y in 1..HEIGHT - PANEL {
            let offset = y - (HEIGHT - PANEL);
            let top = Slice::between(area, viewport(offset), Point { x: 0, y: offset }).unwrap();
            let bottom = Slice::between(area, viewport(y), Point { x: 0, y }).unwrap();
            assert_eq!(top.dst.loc, area.loc);
            assert_eq!(top.dst.loc.y + top.dst.size.h, bottom.dst.loc.y);
            assert_eq!(
                bottom.dst.loc.y + bottom.dst.size.h,
                area.loc.y + area.size.h
            );
            assert_eq!(top.src.loc.y + top.src.size.h, area.loc.y + area.size.h);
            assert_eq!(bottom.src.loc, area.loc);
        }
    }
}
