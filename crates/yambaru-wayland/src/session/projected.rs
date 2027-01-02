//! The layer bounds stay in the toplevel surface's logical coordinates. Each
//! tree shares one presented fit; only the final output rasterization rounds.

use std::io;

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::surface::{
    WaylandSurfaceRenderElement, WaylandSurfaceTexture,
};
use smithay::backend::renderer::pixman::{PixmanError, PixmanFrame, PixmanRenderer};
use smithay::backend::renderer::{Bind, Color32F, Frame, Renderer, Texture, TextureFilter};
use smithay::output::Output;
use smithay::reexports::pixman::{FormatCode, Image, Operation, Solid};
use smithay::utils::{Logical, Physical, Point, Rectangle, Transform};
use smithay::wayland::compositor::{SurfaceAttributes, with_states};
use wayland_server::protocol::wl_surface::WlSurface;
use yambaru_color::style::Style;
use yambaru_core::WorkspaceId;
use yambaru_core::control::{Control, Role, Target};
use yambaru_core::geometry::Rect;
use yambaru_core::presented::{Fit, Hit};

use super::buffer;
use super::cast::paint::{BACKGROUND, Draft, Drafts};
use super::scene::Layer;

mod coverage;
mod linear;
mod sampling;

pub(super) use coverage::{body_exposed, occluded, solid_parts, union_rect};
pub(super) use linear::{Canvas, Departing, Scene, Snapshot, Visual, overlay};

#[cfg(test)]
pub(super) mod tests;

type Bounds = Rectangle<i32, Logical>;
type Location = Point<f64, Logical>;
type Pixels = Rectangle<i32, Physical>;

#[derive(Clone, Copy, Debug)]
pub(super) struct Projection {
    pub target: Target,
    pub fit: Fit,

    // Menus and dialogs can escape the parent fit, but not its moving page.
    pub page: Option<Rect>,

    // Captured alongside the fit, including for a passive preview or ghost.
    pub style: Option<Style>,

    pub popup: bool,
}

impl Projection {
    pub fn global(self, bounds: Bounds, local: Location) -> Location {
        let point = bounds.loc.to_f64() + local;
        self.fit.map(point.x, point.y).into()
    }

    pub(super) fn edges(self, bounds: Bounds) -> (Location, Location) {
        let mut local = self;
        local.fit = self.fit.untranslated();
        let a = local.global(bounds, Location::default());
        let b = local.global(bounds, bounds.size.to_f64().to_point());
        let Some(by) = self.fit.translation() else {
            return (a, b);
        };
        if self.popup {
            let shift = Location::from(by.logical());
            return (a + shift, b + shift);
        }
        let [x, y, r, b] = by.contour([a.x, a.y, b.x, b.y]);
        ((x, y).into(), (r, b).into())
    }

    // Grabs and confinement need the inverse even outside the displayed clip.
    pub fn local(self, bounds: Bounds, location: Location) -> Location {
        let root = self.fit.unmap(location.x, location.y);
        Location::from(root) - bounds.loc.to_f64()
    }

    fn page_clip(self) -> Option<[f64; 4]> {
        let page = self.page?;
        Some(match self.fit.translation() {
            Some(by) => by.clip(page),
            None => rect_edges(page),
        })
    }

    pub(super) fn visible_bounds(self, bounds: Bounds) -> (Location, Location) {
        let clip = if self.popup {
            self.page_clip()
        } else {
            Some(self.fit.clip())
        };
        Self::visible(self.edges(bounds), clip)
    }

    pub(super) fn contains(self, location: Location) -> bool {
        if !self.popup {
            return self.fit.contains(location.x, location.y);
        }
        self.page_clip().is_none_or(|[x, y, right, bottom]| {
            x <= location.x && location.x < right && y <= location.y && location.y < bottom
        })
    }

    pub(super) fn body_hit(self, bounds: Bounds, location: Location) -> Option<Location> {
        if !self.contains(location) {
            return None;
        }
        let (a, b) = self.edges(bounds);
        if !(a.x <= location.x && location.x < b.x && a.y <= location.y && location.y < b.y) {
            return None;
        }
        // The flush display edge may cover a fraction more than the
        // nominal surface. Keep the last hit inside even after subtracting
        // Smithay's focus origin and converting to Wayland's 24.8 fixed.
        let last = |end| f64::from(end) - 1. / 256.;
        let point = self.local(bounds, location);
        Some(
            (
                point.x.clamp(0., last(bounds.size.w)),
                point.y.clamp(0., last(bounds.size.h)),
            )
                .into(),
        )
    }

    // The caller already selected the output. A popup can extend beyond its
    // parent but must not become a transfer target after ownership changes.
    pub fn hit(self, bounds: Bounds, location: Location, control: &Control) -> Option<Hit> {
        let point = self.body_hit(bounds, location)?;
        match control.role(self.target)? {
            Role::Preview if self.popup => None,
            Role::Preview => Some(Hit::Preview),
            Role::Owner => Some(Hit::Owner {
                x: point.x,
                y: point.y,
            }),
        }
    }

    fn visible(
        (mut a, mut b): (Location, Location),
        clip: Option<[f64; 4]>,
    ) -> (Location, Location) {
        if let Some([x, y, right, bottom]) = clip {
            a.x = a.x.max(x);
            a.y = a.y.max(y);
            b.x = b.x.min(right);
            b.y = b.y.min(bottom);
        }
        (a, b)
    }

    pub(super) fn raster(
        self,
        bounds: Bounds,
        origin: Location,
        scale: f64,
        output: Pixels,
        workspace: Option<&Fit>,
    ) -> Option<Raster> {
        let (output, clip) = if self.popup {
            let crop = match self.page {
                Some(page) => hard_clip(
                    rect_viewport(page, self.fit, origin, scale, workspace),
                    output,
                )?,
                None => output,
            };
            (crop, None)
        } else if self.fit.translation().is_some() {
            return self.grouped(bounds, origin, scale, output, workspace);
        } else {
            (output, Some(self.fit.clip()))
        };
        self.snapped(bounds, origin, scale, output, workspace, clip)
    }

    // Group clips apply at pixel centers, unlike the source texel grid. Do
    // this before importing the surface and leave the source phase intact.
    pub(super) fn grouped(
        self,
        bounds: Bounds,
        origin: Location,
        scale: f64,
        output: Pixels,
        workspace: Option<&Fit>,
    ) -> Option<Raster> {
        if self.popup {
            return self.raster(bounds, origin, scale, output, workspace);
        }
        let crop = hard_clip(viewport(self.fit, origin, scale, workspace), output)?;
        self.snapped(
            bounds,
            origin,
            scale,
            crop,
            workspace,
            Some(self.fit.untranslated().bounds()),
        )
    }

    fn snapped(
        self,
        bounds: Bounds,
        origin: Location,
        scale: f64,
        output: Pixels,
        workspace: Option<&Fit>,
        clip: Option<[f64; 4]>,
    ) -> Option<Raster> {
        // Round both ends in output space. Half ties go toward the positive
        // axis, including for surfaces beginning left of a scrolled clip.
        let shift = displacement(self.fit);
        let edge = |point: Location| {
            let point = match workspace {
                Some(fit) => Location::from(fit.map(point.x, point.y)),
                None => point,
            };
            pixel(point, origin, scale) + shift
        };
        let local = Self {
            fit: self.fit.untranslated(),
            ..self
        };
        let ends = local.edges(bounds);
        let (a, b) = Self::visible(ends, clip);
        // Clip before constructing an integer rectangle. A surface spanning
        // both ends of the output may be wider than i32::MAX in pixels.
        let mut a = edge(a).to_i32_round::<i32>();
        let mut b = edge(b).to_i32_round::<i32>();
        a.x = a.x.max(output.loc.x);
        a.y = a.y.max(output.loc.y);
        b.x = b.x.min(output.loc.x + output.size.w);
        b.y = b.y.min(output.loc.y + output.size.h);
        if a.x >= b.x || a.y >= b.y {
            return None;
        }
        let visible = Rectangle::from_extremities(a, b);
        let full = Rectangle::from_extremities(edge(ends.0), edge(ends.1));
        Some(Raster { full, visible })
    }
}

fn displacement(fit: Fit) -> Point<f64, Physical> {
    fit.translation().map_or_else(Point::default, |by| {
        (f64::from(by.pixels.x), f64::from(by.pixels.y)).into()
    })
}

// Snap the texel grid and evaluate the body contour in stationary space.
// Move both by the same integer before quantizing renderer coordinates.
pub(super) fn body(fit: Fit, origin: Location, scale: f64) -> [f64; 4] {
    let delta = displacement(fit);
    let stationary = match fit.translation() {
        Some(mut by) => {
            by.pixels = Default::default();
            fit.translated(by)
        }
        None => fit,
    };
    let [x, y, r, b] = stationary.bounds();
    [
        (x - origin.x) * scale + delta.x,
        (y - origin.y) * scale + delta.y,
        (r - origin.x) * scale + delta.x,
        (b - origin.y) * scale + delta.y,
    ]
}

// Keep the exact same f32 viewport at command admission, rasterization and
// resolve. Neither the owner silhouette nor its effects can escape this crop.
pub(super) fn viewport(
    fit: Fit,
    origin: Location,
    scale: f64,
    workspace: Option<&Fit>,
) -> [f32; 4] {
    rect_viewport(fit.untranslated().viewport(), fit, origin, scale, workspace)
}

fn rect_edges(rect: Rect) -> [f64; 4] {
    [
        f64::from(rect.origin.x),
        f64::from(rect.origin.y),
        rect.right() as f64,
        rect.bottom() as f64,
    ]
}

fn rect_viewport(
    crop: Rect,
    fit: Fit,
    origin: Location,
    scale: f64,
    workspace: Option<&Fit>,
) -> [f32; 4] {
    if let Some(by) = fit.translation() {
        let rect = by.crop(crop);
        return [rect.left, rect.top, rect.right, rect.bottom].map(|v| v as f32);
    }
    let [x, y, right, bottom] = rect_edges(crop);
    let mut a = (x, y);
    let mut b = (right, bottom);
    if let Some(outer) = workspace {
        a = outer.map(a.0, a.1);
        b = outer.map(b.0, b.1);
        let [l, t, r, bottom] = outer.clip();
        a = (a.0.max(l), a.1.max(t));
        b = (b.0.min(r), b.1.min(bottom));
    }
    [
        a.0 - origin.x,
        a.1 - origin.y,
        b.0 - origin.x,
        b.1 - origin.y,
    ]
    .map(|d| (d * scale) as f32)
}

fn hard_clip(viewport: [f32; 4], crop: Pixels) -> Option<Pixels> {
    let [l, t, r, b] = viewport.map(|v| (v - 0.5).ceil() as i32);
    let left = l.max(crop.loc.x);
    let top = t.max(crop.loc.y);
    let right = r.min(crop.loc.x + crop.size.w);
    let bottom = b.min(crop.loc.y + crop.size.h);
    (left < right && top < bottom).then(|| Pixels::from_extremities((left, top), (right, bottom)))
}

pub(super) fn pixel(point: Location, origin: Location, scale: f64) -> Point<f64, Physical> {
    let p = (point - origin).to_physical(scale);
    Point::from(((p.x + 0.5).floor(), (p.y + 0.5).floor()))
}

#[derive(Clone, Copy)]
pub(super) struct Raster {
    pub full: Rectangle<f64, Physical>,
    pub visible: Pixels,
}

pub(super) fn draw(
    renderer: &mut PixmanRenderer,
    output: &Output,
    image: &mut Image<'static, 'static>,
    layers: &mut Vec<Layer>,
    backdrop: &mut [Option<Sample>],
    cast: Option<&mut Drafts>,
) -> io::Result<()> {
    compose(
        renderer,
        output,
        image,
        layers,
        Pass::Workspace(&[], &[], false, backdrop, cast),
    )
}

pub(super) enum Pass<'a> {
    Workspace(
        &'a [(WorkspaceId, Fit)],
        &'a [(Rect, Color32F)],
        bool,
        &'a mut [Option<Sample>],
        Option<&'a mut Drafts>,
    ),
    Ghost(&'a mut Option<Image<'static, 'static>>, bool),
    Overlay(bool),
}

// Workspace fits act on the solved global edges, including the clip. Do not
// round to a temporary surface or solve at thumbnail dimensions.
pub(super) fn compose(
    renderer: &mut PixmanRenderer,
    output: &Output,
    image: &mut Image<'static, 'static>,
    layers: &mut Vec<Layer>,
    pass: Pass<'_>,
) -> io::Result<()> {
    let (workspaces, fills, cache, cast) = match pass {
        Pass::Workspace(fits, fills, false, backdrop, cast) => {
            (fits, Some((fills, backdrop)), None, cast)
        }
        Pass::Ghost(cache, false) => (&[][..], None, Some(cache), None),
        Pass::Overlay(false) => (&[][..], None, None, None),
        _ => return linear::pass(renderer, output, image, layers, pass),
    };
    let size = (image.width() as i32, image.height() as i32).into();
    let screen = Rectangle::from_size(size);
    let scale = output.current_scale().fractional_scale();
    let origin = output.current_location().to_f64();
    let mut elements = prepare(renderer, output, screen, layers, workspaces, false)?;

    // Smithay uses Src for XRGB even with an alpha mask. Composite the whole
    // tree before fading it, including overlapping children. Bound the scratch
    // image to visible pixels and translate *after* snapping both edges.
    let clear_scratch = cache.is_some();
    let mut ghost = None;
    let (target, size) = if let Some(cache) = cache {
        let Some(bounds) = elements
            .iter()
            .flatten()
            .map(|(_, raster, ..)| raster.visible)
            .reduce(Pixels::merge)
        else {
            layers.clear();
            return Ok(());
        };
        for (_, raster, ..) in elements.iter_mut().flatten() {
            raster.full.loc -= bounds.loc.to_f64();
            raster.visible.loc -= bounds.loc;
        }
        let w = bounds.size.w as usize;
        let h = bounds.size.h as usize;
        if cache
            .as_ref()
            .is_none_or(|image| image.width() < w || image.height() < h)
        {
            *cache = Some(Image::new(FormatCode::A8R8G8B8, w, h, false).map_err(io::Error::other)?);
        }
        let scratch = cache.as_mut().unwrap();
        let (target, _) = ghost.insert((scratch, bounds));
        (&mut **target, bounds.size)
    } else {
        (&mut *image, size)
    };

    // Repeat::None plus bilinear filtering mixes transparent pixels into
    // adjacent scaled surfaces. Confine nearest sampling to the fitted pass.
    renderer
        .upscale_filter(TextureFilter::Nearest)
        .map_err(io::Error::other)?;
    let paint = (|| {
        let mut target = renderer.bind(target)?;
        let mut frame = renderer.render(&mut target, size, Transform::Normal)?;
        if let Some((fills, backdrop)) = fills {
            frame.clear(Color32F::new(0.05, 0.07, 0.09, 1.0), &[screen])?;
            paint_samples(&mut frame, backdrop)?;
            for &(bounds, color) in fills {
                let edge = |x, y| pixel((x, y).into(), origin, scale).to_i32_round::<i32>();
                let start = edge(f64::from(bounds.origin.x), f64::from(bounds.origin.y));
                let end = edge(bounds.right() as f64, bounds.bottom() as f64);
                if let Some(rect) = screen.intersection(Rectangle::from_extremities(start, end)) {
                    frame.clear(color, &[rect])?;
                }
            }
        } else if clear_scratch {
            frame.clear(Color32F::new(0., 0., 0., 0.), &[Pixels::from_size(size)])?;
        }
        paint_samples(&mut frame, &mut elements)?;
        frame.finish()
    })();
    if paint.is_ok()
        && let Some(drafts) = cast
    {
        for draft in drafts.iter_mut() {
            match paint_monitor(renderer, draft, layers, &elements, screen) {
                Ok(blocks) => draft.record(layers, &elements, blocks, |_, area, covered| {
                    !occluded(covered, area)
                }),
                Err(_) => draft.failed = true,
            }
        }
    }
    renderer
        .upscale_filter(TextureFilter::Linear)
        .map_err(io::Error::other)?;
    let _ = paint.map_err(io::Error::other)?;
    if let Some((scratch, bounds)) = ghost {
        let opacity = Solid::new([0., 0., 0., 0.55]).map_err(io::Error::other)?;
        image.composite32(
            Operation::Over,
            scratch,
            Some(&opacity),
            (0, 0),
            (0, 0),
            (bounds.loc.x, bounds.loc.y),
            (bounds.size.w, bounds.size.h),
        );
    }
    let mut drawn = elements.into_iter();
    layers.retain(|_| drawn.next().unwrap().is_some());
    Ok(())
}

// These formats force alpha to one on import. In particular, do not
// consult the wl_surface opaque region for an ARGB buffer.
fn opaque(element: &WaylandSurfaceRenderElement<PixmanRenderer>) -> bool {
    matches!(element.texture(), WaylandSurfaceTexture::Texture(texture) if matches!(texture.format(),Some(Fourcc::Xrgb8888 | Fourcc::Xbgr8888)))
}

// Reuse the successful imports and the exact display crop while the source
// buffers are still held. Never import an excluded surface for the monitor.
fn paint_monitor(
    renderer: &mut PixmanRenderer,
    draft: &mut Draft,
    layers: &[Layer],
    elements: &[Option<Sample>],
    screen: Pixels,
) -> Result<Vec<(usize, Pixels)>, PixmanError> {
    let mut blocks = Vec::new();
    let mut target = renderer.bind(&mut draft.image)?;
    let mut frame = renderer.render(&mut target, screen.size, Transform::Normal)?;
    for (index, (layer, sample)) in layers.iter().zip(elements).enumerate().rev() {
        let Some((element, raster, orientation, source)) = sample else {
            continue;
        };
        if layer
            .projection
            .is_some_and(|p| !p.popup && draft.allowed.contains_key(&p.target))
        {
            raster.paint(element, &mut frame, orientation.invert(), *source)?;
            if opaque(element) {
                blocks.push((index + 1, raster.visible));
            }
        } else {
            blocks.push((index + 1, raster.visible));
            let [_, r, g, b] = BACKGROUND.to_be_bytes().map(|c| f32::from(c) / 255.);
            frame.clear(Color32F::new(r, g, b, 1.), &[raster.visible])?;
        }
    }
    let _ = frame.finish()?;
    Ok(blocks)
}

pub(super) fn front(
    renderer: &mut PixmanRenderer,
    output: &Output,
    image: &mut Image<'static, 'static>,
    samples: &mut [Option<Sample>],
    styled: bool,
) -> io::Result<()> {
    if samples.is_empty() {
        return Ok(());
    }
    if styled {
        return linear::front(renderer, output, image, samples);
    }
    let size = (image.width() as i32, image.height() as i32).into();
    renderer
        .upscale_filter(TextureFilter::Nearest)
        .map_err(io::Error::other)?;
    let result = (|| {
        let mut target = renderer.bind(image)?;
        let mut frame = renderer.render(&mut target, size, Transform::Normal)?;
        paint_samples(&mut frame, samples)?;
        frame.finish()
    })();
    renderer
        .upscale_filter(TextureFilter::Linear)
        .map_err(io::Error::other)?;
    let _ = result.map_err(io::Error::other)?;
    Ok(())
}

fn paint_samples(
    frame: &mut PixmanFrame<'_, '_>,
    samples: &mut [Option<Sample>],
) -> Result<(), PixmanError> {
    for pending in samples.iter_mut().rev() {
        let Some((element, raster, orientation, source)) = pending else {
            continue;
        };
        // Surface transforms rotate counter-clockwise. Smithay rectangle
        // coordinates rotate clockwise.
        match raster.paint(element, frame, orientation.invert(), *source) {
            Ok(()) => {}
            // Unrepresentable source transforms and inaccessible images
            // cannot become input targets or fail other clients' frames.
            Err(
                PixmanError::BufferAccessError(_)
                | PixmanError::BufferDestroyed
                | PixmanError::Unsupported,
            ) => *pending = None,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub(super) type Sample = (
    WaylandSurfaceRenderElement<PixmanRenderer>,
    Raster,
    Transform,
    Rectangle<f64, Physical>,
);

fn prepare(
    renderer: &mut PixmanRenderer,
    output: &Output,
    screen: Pixels,
    layers: &[Layer],
    workspaces: &[(WorkspaceId, Fit)],
    grouped: bool,
) -> io::Result<Vec<Option<Sample>>> {
    let scale = output.current_scale().fractional_scale();
    let origin = output.current_location().to_f64();
    let mut elements = Vec::with_capacity(layers.len());
    for layer in layers {
        let Some(raster) = layer.projection.and_then(|p| {
            let workspace = workspaces
                .iter()
                .find(|(id, _)| *id == p.target.placement.workspace);
            let workspace = workspace.map(|(_, fit)| fit);
            if grouped {
                p.grouped(layer.bounds, origin, scale, screen, workspace)
            } else {
                p.raster(layer.bounds, origin, scale, screen, workspace)
            }
        }) else {
            elements.push(None);
            continue;
        };
        elements.push(sample(renderer, &layer.surface, raster)?);
    }
    Ok(elements)
}

pub(super) fn sample(
    renderer: &mut PixmanRenderer,
    surface: &WlSurface,
    raster: Raster,
) -> io::Result<Option<Sample>> {
    let element = with_states(surface, |data| {
        let Some(view) = buffer::projected_view(data) else {
            return Ok(None);
        };
        let Some(element) = WaylandSurfaceRenderElement::from_surface(
            renderer,
            surface,
            data,
            raster.full.loc,
            1.,
            Kind::Unspecified,
        )?
        else {
            return Ok(None);
        };
        // RendererSurfaceState caches these on attach; the client can
        // also change either on a commit with no new buffer.
        let mut attrs = data.cached_state.get::<SurfaceAttributes>();
        let current = attrs.current();
        Ok(Some((
            element,
            raster,
            Transform::from(current.buffer_transform),
            view.src.to_physical(f64::from(current.buffer_scale)),
        )))
    });
    match element {
        Err(
            PixmanError::BufferAccessError(_)
            | PixmanError::BufferDestroyed
            | PixmanError::Unsupported,
        ) => Ok(None),
        other => other.map_err(io::Error::other),
    }
}
