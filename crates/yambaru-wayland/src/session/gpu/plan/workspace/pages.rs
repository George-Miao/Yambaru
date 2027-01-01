//! Cache only local display draws. Every submission still builds its own
//! live receipt, including exact crops for privacy, feedback and capture.
//! Nothing in this module advances presentation state.

use std::rc::Rc;

use smithay::utils::Rectangle;
use yambaru_color::style::Role;
use yambaru_core::WorkspaceId;
use yambaru_core::geometry::{Point, Rect};
use yambaru_render::{Draw, Error, Plan, Renderer, Target, Texture, Window};

use super::super::SampleKind;
use super::layers::{Part, View, crop_source, edges};
use super::{Damage, Pass, Pixels, Receipt, Scene};
use crate::session::projected::{self, Projection};

// Two 4K working images, plus the renderer's reusable per-slot scratch.
const MAX_PIXELS: u64 = 16 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq)]
struct Tile {
    window: Window,
    pixels: Pixels,
    source: [f32; 4],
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

    fn aligned(self, tile: &Tile, bounds: [f32; 4], visible: Pixels) -> bool {
        let shift = self.dst.loc - self.src.loc;
        let delta = [shift.x, shift.y, shift.x, shift.y];
        self.translated(tile.pixels) == Some(visible)
            && tile
                .window
                .bounds
                .iter()
                .enumerate()
                .all(|(i, edge)| *edge + delta[i] as f32 == bounds[i])
    }
}

impl Tile {
    fn new(
        scene: &Scene,
        mut view: View<'_>,
        projection: Projection,
        mut window: Window,
        part: Part,
    ) -> Option<(Self, Slice, [f64; 2], bool)> {
        let (area, by, viewport) = view.plan.page_layout(projection)?;
        let sample = &scene.samples[part.index];
        if window.opacity != 1. || !matches!(sample.kind, SampleKind::Live | SampleKind::Departing)
        {
            return None;
        }
        let slice = Slice::new(scene.clip, view, area, by)?;
        let viewport = view.map(edges(viewport.intersection(area)?), None);
        let local = clip(scene.clip, viewport)?;
        if clip(scene.clip, window.clip)? != slice.translated(local)? {
            // A pane has its own moving hard clip. Never let a rigid page
            // override that boundary, even for a single physical pixel.
            return None;
        }

        // Preserve the *first* physical sampling phase across receipts.
        // At e.g. 170%, independently rounding the page displacement and
        // an inset can put the client's first row a pixel outside its hit
        // region. Keep the texture through other phases but draw them live.
        let shift = slice.dst.loc - slice.src.loc;
        let phase = view
            .previous
            .and_then(|receipt| {
                receipt
                    .pages
                    .iter()
                    .find(|page| page.workspace == projection.target.placement.workspace)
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
        let a = projection.global(part.bounds, Default::default());
        let b = projection.global(part.bounds, part.bounds.size.to_f64().to_point());
        let full = Rectangle::from_extremities(snap(a), snap(b));
        let [x, y, r, b] = projection.fit.bounds();
        let body = Rectangle::from_extremities(snap((x, y).into()), snap((r, b).into()));
        let pixels = full
            .intersection(body)?
            .intersection(local.to_f64())?
            .to_i32_round();
        let live = window.bounds;
        window.bounds = view.map(projection.fit.bounds(), None);
        window.clip = viewport;
        // The arriving page can gain focus after its first flip. Role
        // matters only for the ring and gain; retain identical unshaded
        // pixels even when that change lands on a different sample grid.
        if window.style.ring == 0
            && window.style.gain(window.role) == window.style.gain(Role::Active)
        {
            window.role = Role::Active;
        }
        let tile = Self {
            window,
            pixels,
            source: crop_source(sample, part.source, full, pixels),
        };
        let visible = scene.image.surfaces[part.index].1;
        let aligned = slice.aligned(&tile, live, visible) && {
            let local = Pixels::new(visible.loc - shift, visible.size);
            crop_source(sample, part.source, full, local) == sample.source
        };
        Some((tile, slice, phase, aligned))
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
        self.tiles == old.tiles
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
        let mut windows = Vec::with_capacity(self.tiles.len());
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
            windows.push(tile.window);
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
            &windows,
            backdrop,
        )
    }
}

impl Receipt {
    pub(super) fn page_tile(
        &mut self,
        view: View<'_>,
        projection: Projection,
        window: Window,
        part: Part,
    ) {
        let Some((mut tile, slice, phase, aligned)) =
            Tile::new(&self.scene, view, projection, window, part)
        else {
            return;
        };
        let workspace = projection.target.placement.workspace;
        if self
            .pages
            .last()
            .is_none_or(|p| p.workspace != workspace || p.end() != part.index)
        {
            self.pages.push(Page {
                workspace,
                first: part.index,
                tiles: Vec::new(),
                slice,
                phase,
                aligned,
                image: None,
            });
        }
        let page = self.pages.last_mut().unwrap();
        page.aligned &= aligned && slice == page.slice && phase == page.phase;
        tile.window.first = page.tiles.len();
        page.tiles.push(tile);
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
        let size = self.scene.clip.size;
        // No holes in the stack: popups, frozen trees, independent window
        // motion, hooks and complex trees stay on the original draw path.
        if self.pages.len() > 2
            || self
                .pages
                .windows(2)
                .any(|pair| pair[0].slice.dst.overlaps(pair[1].slice.dst))
            || self.pages.iter().map(|p| p.tiles.len()).sum::<usize>() != self.scene.overlays
            || u64::from(size.w as u32) * u64::from(size.h as u32) * self.pages.len() as u64
                > MAX_PIXELS
        {
            self.pages.clear();
            return Ok(());
        }
        // The wallpaper is stationary, so keep it out of the texture. A
        // live underlay needs a page carrying residual transmittance.
        let backdrop = self.below != 0 || !self.fills.is_empty();
        let mut capacity = None;
        for page in &mut self.pages {
            if let Some(old) = prior
                && let Some(previous) = old.pages.iter().find(|p| p.workspace == page.workspace)
            {
                if !page.matches(&self.scene, previous, &old.scene) {
                    // A changed client, new exposure, restack or appearance
                    // change is live this frame. Rebuild only if it sticks.
                    continue;
                }
                if let Some(image) = &previous.image
                    && (!backdrop || image.backdrop)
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
        let screen = Pixels::from_size((2880, 1920).into());
        let viewport = |dy: i32| {
            let rows = [17, 1129].map(|y| ((y + dy) as f64 * 1.7) as f32);
            clip(screen, [0., rows[0], 2880., rows[1]]).unwrap()
        };
        let area = viewport(0);
        for y in 1..1112 {
            let top =
                Slice::between(area, viewport(y - 1112), Point { x: 0, y: y - 1112 }).unwrap();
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
