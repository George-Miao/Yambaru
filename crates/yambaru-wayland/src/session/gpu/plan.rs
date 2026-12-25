use std::rc::Rc;
use std::time::Instant;

use smithay::input::pointer::{CursorImageStatus, CursorImageSurfaceData};
use smithay::reexports::pixman::{Box32, Overlap, Region32};
use smithay::utils::{Buffer, Logical, Physical, Point, Rectangle, Size, Transform};
use smithay::wayland::compositor::{
    RectangleKind, RegionAttributes, SurfaceData, TraversalAction, with_states,
};
use wayland_server::protocol::wl_surface::WlSurface;
use yambaru_color::Color;
use yambaru_render::{
    Draw, Error, Format, Plan, Target, Texture, Transform as Rotation, lease::Commit,
};

use super::super::{State, buffer, presentation::Feedback, scene::Queued, subsurface};
use super::Head;

type Pixels = Rectangle<i32, Physical>;

// The key contains no client objects or texture handles. It prevents unrelated
// commits, including animation entirely on another head, from driving Vulkan.
#[derive(Default, PartialEq)]
pub(super) struct Image {
    surfaces: Vec<(Commit, Pixels)>,
    cross: Option<Point<i32, Physical>>,
}

struct Sample {
    texture: Rc<Texture>,
    color: Color,
    source: [f32; 4],
    transform: Rotation,
    opaque: Opacity,
    feedback: Option<Feedback>,
}

enum Opacity {
    Full,
    Region(RegionAttributes, Size<i32, Logical>),
    Unknown,
}

struct Scene {
    scale: f64,
    clip: Pixels,
    image: Image,
    samples: Vec<Sample>,
    members: super::membership::Surfaces,
}

impl Head {
    pub(super) fn compose(
        &mut self,
        state: &mut State,
        target: Target,
        deadline: Instant,
        cursor: &Texture,
    ) -> Result<(), Error> {
        let start = Instant::now();
        let bounds = state.space.output_geometry(&self.output).unwrap();
        let size = self.output.current_mode().unwrap().size;
        let mut scene = Scene {
            scale: self.output.current_scale().fractional_scale(),
            clip: Rectangle::from_size(size),
            image: Image::default(),
            samples: Vec::new(),
            members: self.members.stage(),
        };
        let mut queued = std::mem::take(&mut state.head(self.id).queued);
        state.stage(self.id, bounds, &mut queued);
        for layer in queued.layers.iter().rev() {
            let location = (layer.bounds.loc - bounds.loc).to_f64();
            with_states(&layer.surface, |data| {
                scene.sample(&layer.surface, data, location)
            });
        }
        let pointer = state.pointer.current_location() - bounds.loc.to_f64();
        if let Some(icon) = state.drag_icon() {
            scene.overlay(
                icon,
                pointer + state.drag_icon_offset().to_f64(),
                &mut queued,
            );
        }
        match state.visible_cursor() {
            CursorImageStatus::Surface(surface) => {
                let hotspot = with_states(surface, |data| {
                    data.data_map
                        .get::<CursorImageSurfaceData>()
                        .map(|attrs| attrs.lock().unwrap().hotspot)
                        .unwrap_or_default()
                });
                scene.overlay(surface, pointer - hotspot.to_f64(), &mut queued);
            }
            CursorImageStatus::Named(_) => {
                let hot = pointer.to_physical(scene.scale).to_i32_round();
                if cross(hot).iter().any(|rect| rect.overlaps(scene.clip)) {
                    scene.image.cross = Some(hot);
                }
            }
            CursorImageStatus::Hidden => (),
        }
        self.members.queued = std::mem::take(&mut scene.members);
        if self.image.as_ref() == Some(&scene.image) {
            self.queue.failed(target);
            queued.discard();
            state.head(self.id).queued = queued;
            return Ok(());
        }
        let feedback = scene.visible_feedback();
        let mut draws = Vec::with_capacity(scene.samples.len() + 2);
        for (sample, (_, destination)) in scene.samples.iter().zip(&scene.image.surfaces) {
            draws.push(Draw {
                size: [destination.size.w as u32, destination.size.h as u32],
                source: sample.source,
                transform: sample.transform,
                color: sample.color,
                ..Draw::new(&sample.texture, [destination.loc.x, destination.loc.y])
            });
        }
        if let Some(hot) = scene.image.cross {
            for rect in cross(hot) {
                draws.push(Draw {
                    size: [rect.size.w as u32, rect.size.h as u32],
                    ..Draw::new(cursor, [rect.loc.x, rect.loc.y])
                });
            }
        }
        let plan = Plan {
            target,
            size: [size.w as u32, size.h as u32],
            deadline,
            draws: &draws,
            cursor: None,
            readback: false,
        };
        let frame = state
            .buffers
            .renderer()
            .resolve(plan, self.destination, 0)?;
        #[cfg(feature = "test-input")]
        self.trace.started(start);
        self.next = start + self.refresh;
        self.queue.submit(frame, feedback)?;
        queued.rendering = Some(target);
        state.head(self.id).queued = queued;
        self.image = Some(scene.image);
        Ok(())
    }
}

fn cross(hot: Point<i32, Physical>) -> [Pixels; 2] {
    [(13, 3), (3, 13)]
        .map(|(w, h)| Rectangle::new(hot - Point::from((w / 2, h / 2)), (w, h).into()))
}

impl Scene {
    // Walk the submitted stack from front to back. Only known opacity
    // occludes. A hidden request stays on its sample for a later reveal;
    // frame callbacks were captured independently when staging the scene.
    fn visible_feedback(&mut self) -> Vec<Feedback> {
        let Some(first) = self.samples.iter().position(|s| s.feedback.is_some()) else {
            return Vec::new();
        };
        let mut covered = Region32::default();
        if let Some(hot) = self.image.cross {
            for rect in cross(hot) {
                covered = union_rect(&covered, rect);
            }
        }
        let mut feedback = Vec::new();
        for i in (first..self.samples.len()).rev() {
            let sample = &mut self.samples[i];
            let destination = self.image.surfaces[i].1;
            let rect = destination.intersection(self.clip).unwrap();
            if covered.contains_rectangle(Box32 {
                x1: rect.loc.x,
                y1: rect.loc.y,
                x2: rect.loc.x + rect.size.w,
                y2: rect.loc.y + rect.size.h,
            }) == Overlap::In
            {
                continue;
            }
            if let Some(ticket) = sample.feedback.take() {
                feedback.push(ticket);
            }
            if i != first {
                match &sample.opaque {
                    Opacity::Full => covered = union_rect(&covered, rect),
                    Opacity::Region(region, size) => {
                        covered = covered.union(&opaque_region(region, *size, destination));
                    }
                    Opacity::Unknown => (),
                }
            }
        }
        feedback
    }

    fn overlay(&mut self, root: &WlSurface, origin: Point<f64, Logical>, queued: &mut Queued) {
        let first = self.samples.len();
        buffer::with_tree(
            root,
            origin,
            |_, data, origin| match buffer::view(data) {
                Some(view) if subsurface::visible(data) => {
                    TraversalAction::DoChildren(*origin + view.offset.to_f64())
                }
                _ => TraversalAction::SkipChildren,
            },
            |surface, data, origin| {
                if let Some(view) = buffer::view(data)
                    && subsurface::visible(data)
                    && self.sample(surface, data, *origin + view.offset.to_f64())
                {
                    queued.pace(surface, data);
                }
            },
            |_, _, _| true,
        );
        // Smithay walks front to back; composition runs in the other direction.
        self.samples[first..].reverse();
        self.image.surfaces[first..].reverse();
    }

    fn sample(
        &mut self,
        surface: &WlSurface,
        data: &SurfaceData,
        location: Point<f64, Logical>,
    ) -> bool {
        let Some(sample) = buffer::sample(data) else {
            return false;
        };
        let start = location.to_physical(self.scale).to_i32_round();
        let end = (location + sample.view.dst.to_point().to_f64())
            .to_physical(self.scale)
            .to_i32_round();
        let destination = Rectangle::new(start, (end - start).to_size());
        if !destination.overlaps(self.clip) {
            return false;
        }
        let Some(texture) = sample.content.texture() else {
            buffer::discard(data, sample.commit);
            return false;
        };
        let [width, height] = texture.size();
        let raw: Size<f64, Buffer> = (width as f64, height as f64).into();
        let scale = sample.scale as f64;
        let area = raw.to_logical(scale, sample.transform);
        // wl_output transforms describe the client's counterclockwise
        // rotation. Smithay rectangle coordinates rotate clockwise; convert
        // only the crop, since the shader consumes the protocol transform.
        let (crop, transform) = match sample.transform {
            Transform::Normal => (Transform::Normal, Rotation::Normal),
            Transform::_90 => (Transform::_270, Rotation::Rotate90),
            Transform::_180 => (Transform::_180, Rotation::Rotate180),
            Transform::_270 => (Transform::_90, Rotation::Rotate270),
            Transform::Flipped => (Transform::Flipped, Rotation::Flipped),
            Transform::Flipped90 => (Transform::Flipped270, Rotation::Flipped90),
            Transform::Flipped180 => (Transform::Flipped180, Rotation::Flipped180),
            Transform::Flipped270 => (Transform::Flipped90, Rotation::Flipped270),
        };
        let src = sample.view.src.to_buffer(scale, crop, &area);
        self.samples.push(Sample {
            texture,
            color: sample.color,
            source: [
                src.loc.x as f32,
                src.loc.y as f32,
                src.size.w as f32,
                src.size.h as f32,
            ],
            transform,
            opaque: match (sample.content.layout.format, sample.opaque) {
                (Format::Xrgb8888 | Format::Xrgb2101010, _) => Opacity::Full,
                (_, Some(region)) => Opacity::Region(region, sample.view.dst),
                _ => Opacity::Unknown,
            },
            feedback: sample.feedback,
        });
        self.members
            .insert(sample.commit.generation, surface.clone());
        // Damage belongs to the latched commit. No partial reuse: even a
        // metadata-only commit invalidates the entire linear working image.
        self.image.surfaces.push((sample.commit, destination));
        true
    }
}

fn union_rect(region: &Region32, rect: Pixels) -> Region32 {
    region.union_rect(
        rect.loc.x,
        rect.loc.y,
        rect.size.w as u32,
        rect.size.h as u32,
    )
}

// Opaque regions are already in surface coordinates, after the transform
// and viewport. Use the same rounded destination as the draw and include
// exactly the pixel centers inside each half-open logical rectangle.
fn opaque_region(attrs: &RegionAttributes, size: Size<i32, Logical>, dst: Pixels) -> Region32 {
    fn edge(value: i32, logical: i32, pixels: i32) -> i32 {
        ((i64::from(value) * i64::from(pixels) + i64::from(logical - 1) / 2) / i64::from(logical))
            as i32
    }
    let mut opaque = Region32::default();
    for (op, rect) in &attrs.rects {
        let Some(rect) = rect.intersection(Rectangle::from_size(size)) else {
            continue;
        };
        let x = |v| edge(v, size.w, dst.size.w);
        let y = |v| edge(v, size.h, dst.size.h);
        let start = (x(rect.loc.x), y(rect.loc.y));
        let end = (x(rect.loc.x + rect.size.w), y(rect.loc.y + rect.size.h));
        let range = Region32::init_rect(
            dst.loc.x + start.0,
            dst.loc.y + start.1,
            (end.0 - start.0) as u32,
            (end.1 - start.1) as u32,
        );
        opaque = match op {
            RectangleKind::Add => opaque.union(&range),
            RectangleKind::Subtract => opaque.subtract(&range),
        };
    }
    opaque
}
