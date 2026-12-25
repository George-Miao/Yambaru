use std::rc::Rc;
use std::time::Instant;

use smithay::input::pointer::{CursorImageStatus, CursorImageSurfaceData};
use smithay::utils::{Buffer, Logical, Physical, Point, Rectangle, Size, Transform};
use smithay::wayland::compositor::{SurfaceData, TraversalAction, with_states};
use wayland_server::protocol::wl_surface::WlSurface;
use yambaru_render::{Draw, Error, Plan, Target, Texture, Transform as Rotation, lease::Commit};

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
    source: [f32; 4],
    transform: Rotation,
}

struct Scene {
    scale: f64,
    clip: Pixels,
    image: Image,
    samples: Vec<Sample>,
    feedback: Vec<Feedback>,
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
            feedback: Vec::new(),
        };
        let mut queued = std::mem::take(&mut state.head(self.id).queued);
        state.stage(self.id, bounds, &mut queued);
        for layer in queued.layers.iter().rev() {
            let location = (layer.bounds.loc - bounds.loc).to_f64();
            with_states(&layer.surface, |data| scene.sample(data, location));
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
        if self.image.as_ref() == Some(&scene.image) {
            self.queue.failed(target);
            queued.discard();
            state.head(self.id).queued = queued;
            return Ok(());
        }
        let mut draws = Vec::with_capacity(scene.samples.len() + 2);
        for (sample, (_, destination)) in scene.samples.iter().zip(&scene.image.surfaces) {
            draws.push(Draw {
                texture: &sample.texture,
                origin: [destination.loc.x, destination.loc.y],
                size: [destination.size.w as u32, destination.size.h as u32],
                source: sample.source,
                transform: sample.transform,
                opacity: 1.0,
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
        let frame = state.buffers.renderer().submit_sdr(Plan {
            target,
            size: [size.w as u32, size.h as u32],
            deadline,
            draws: &draws,
            cursor: None,
            readback: false,
        })?;
        #[cfg(feature = "test-input")]
        self.trace.started(start);
        self.next = start + self.refresh;
        self.queue.submit(frame, scene.feedback)?;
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
                    && self.sample(data, *origin + view.offset.to_f64())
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

    fn sample(&mut self, data: &SurfaceData, location: Point<f64, Logical>) -> bool {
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
            source: [
                src.loc.x as f32,
                src.loc.y as f32,
                src.size.w as f32,
                src.size.h as f32,
            ],
            transform,
        });
        self.image.surfaces.push((sample.commit, destination));
        if let Some(ticket) = sample.feedback {
            self.feedback.push(ticket);
        }
        true
    }
}
