use std::rc::Rc;
use std::time::Instant;

use smithay::input::pointer::CursorImageStatus;
use smithay::reexports::pixman::Region32;
use smithay::utils::{Buffer, Logical, Physical, Point, Rectangle, Size, Transform};
use smithay::wayland::compositor::{
    RectangleKind, RegionAttributes, SurfaceData, TraversalAction, with_states,
};
use wayland_server::protocol::wl_surface::WlSurface;
use yambaru_color::{Color, Target as Destination};
use yambaru_render::effects::{Panel, Privacy};
use yambaru_render::lease::Commit;
use yambaru_render::{
    DisplayCalibration, Draw, Error, Format, Frame, Plan, Renderer, Target, Texture,
    Transform as Rotation, WindowScene,
};

use super::super::presentation::Feedback;
use super::super::projected::{occluded, union_rect};
use super::super::render::{crosshair, upright_mode};
use super::super::scene::Queued;
use super::super::{State, buffer, cast, shell, subsurface};
use super::Head;
use super::privacy::{Node, Sources};

mod coverage;
mod workspace;

pub(super) use workspace::{Evidence, Workspace};

type Pixels = Rectangle<i32, Physical>;

// The key contains no client objects or texture handles. It prevents unrelated
// commits, including animation entirely on another head, from driving Vulkan.
#[derive(Default, PartialEq)]
pub(super) struct Image {
    surfaces: Vec<(Commit, Pixels)>,
    cross: Option<Point<i32, Physical>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SampleKind {
    Live,
    Transient,
    Exit,
    Departing,
}

impl SampleKind {
    // Outgoing pages are display-only. Closing snapshots still mask
    // captures, except on mirrors where they are local decoration.
    fn omitted(self, share: Option<Share<'_>>) -> bool {
        self == Self::Departing || self == Self::Exit && matches!(share, Some(Share::Mirror(_)))
    }
}

struct Sample {
    texture: Rc<Texture>,
    format: Format,
    patch: Option<(u64, [i32; 4])>,
    color: Color,
    private: bool,
    kind: SampleKind,
    source: [f32; 4],
    transform: Rotation,
    opaque: Opacity,
    feedback: Option<Feedback>,
}

#[derive(Default)]
struct Contributors {
    windows: Vec<u64>,
    overlays: Vec<WlSurface>,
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
    members: Option<super::membership::Surfaces>,
    overlays: usize,
}

#[derive(Default)]
pub(super) struct Display<'a> {
    pub primary: Option<super::primary::Primary<'a>>,
    pub scanout: Option<&'a yambaru_render::Scanout>,
}

pub(super) struct Pass<'a> {
    pub target: Target,
    pub deadline: Instant,
    pub destination: Destination,
    pub cursor: &'a Texture,
    pub calibration: Option<&'a DisplayCalibration>,
}

#[derive(Clone, Copy)]
enum Share<'a> {
    Cast(&'a cast::Ticket),
    Mirror(usize),
}

impl Share<'_> {
    fn cursor(self) -> bool {
        matches!(self, Self::Cast(ticket) if ticket.cursor())
    }
}

impl Head {
    pub(super) fn compose(
        &mut self,
        state: &mut State,
        target: Target,
        deadline: Instant,
        cursor: &Texture,
        clock: Option<f32>,
        display: Display<'_>,
    ) -> Result<(), Error> {
        if self.workspace.is_some() {
            return self.compose_workspace(state, target, deadline, cursor, clock, display);
        }
        let start = Instant::now();
        let mut queued = std::mem::take(&mut state.head(self.id).queued);
        let mut scene = if self.cover.is_some() {
            self.cover_scene(state, &mut queued)
        } else {
            self.collect(state, &mut queued, None)
        };
        queued.lock = Some(state.lock_frame(self.id));
        self.members.queued = scene.members.take().unwrap();
        if !self.scanout_requested && self.image.as_ref() == Some(&scene.image) {
            self.queue.failed(target);
            queued.discard();
            state.head(self.id).queued = queued;
            return Ok(());
        }
        let feedback = scene.visible_feedback(&[], None, [], false);
        let frame = scene.render(
            state.buffers.renderer(),
            Pass {
                destination: self.destination,
                target,
                deadline,
                cursor,
                calibration: self.calibration.as_ref(),
            },
            clock,
            display.scanout,
        )?;
        #[cfg(feature = "test-input")]
        self.trace.started(start);
        self.next = start + self.refresh;
        self.queue.submit(frame, feedback)?;
        queued.rendering = Some(target);
        state.head(self.id).queued = queued;
        self.image = Some(scene.image);
        Ok(())
    }

    pub(super) fn capture(
        &mut self,
        state: &mut State,
        target: Target,
        deadline: Instant,
        cursor: &Texture,
        clock: Option<f32>,
    ) -> Result<(Frame, Sources), Error> {
        let destination =
            Destination::capture(self.destination.white()).expect("validated output white");
        if self.workspace.is_some() {
            return self.capture_workspace(state, destination, target, deadline, cursor);
        }
        let mut sources = Contributors::default();
        let scene = self.collect(state, &mut Queued::default(), Some(&mut sources));
        let frame = scene.render(
            state.buffers.renderer(),
            Pass {
                destination,
                target,
                deadline,
                cursor,
                calibration: None,
            },
            clock,
            None,
        )?;
        Ok((frame, scene.sources(&sources, clock.is_some())))
    }

    fn clip(&self) -> Pixels {
        Rectangle::from_size(upright_mode(&self.output).unwrap().size)
    }

    pub(super) fn cursor_visible(&self, state: &State) -> bool {
        let placement = state.output_cursor(&self.output, Default::default());
        let clip = self.clip();
        if let Some(hot) = placement.marker {
            return crosshair(hot).iter().any(|rect| rect.overlaps(clip));
        }
        if let Some(location) = placement.surface
            && let CursorImageStatus::Surface(surface) = state.visible_cursor()
        {
            // A cursor tree can straddle the display without any of its
            // surfaces touching it. Use the same corners as Scene::sample.
            let scale = self.output.current_scale().fractional_scale();
            let mut visible = false;
            buffer::with_tree(
                surface,
                location,
                |_, data, origin| {
                    let Some(view) = buffer::view(data).filter(|_| subsurface::visible(data))
                    else {
                        return TraversalAction::SkipChildren;
                    };
                    let origin = *origin + view.offset.to_f64();
                    if destination(origin, view.dst, scale).overlaps(clip) {
                        visible = true;
                        TraversalAction::Break
                    } else {
                        TraversalAction::DoChildren(origin)
                    }
                },
                |_, _, _| {},
                |_, _, _| true,
            );
            return visible;
        }
        false
    }

    fn scene(&mut self, capture: bool) -> Scene {
        Scene {
            scale: self.output.current_scale().fractional_scale(),
            clip: self.clip(),
            image: Image::default(),
            samples: Vec::new(),
            members: (!capture).then(|| self.members.stage()),
            overlays: 0,
        }
    }

    // A plain resolve clears the entire linear target and resolves over
    // opaque black. Bind only the committed locker tree; a synchronized
    // indicator can change independently of the retained root attachment.
    fn cover_scene(&mut self, state: &State, queued: &mut Queued) -> Scene {
        queued.discard();
        let mut scene = self.scene(false);
        if let Some(root) = state.lock_surface(self.id) {
            scene.overlay(root, Point::default(), queued, false, true, None);
        }
        scene
    }

    fn collect(
        &mut self,
        state: &State,
        queued: &mut Queued,
        mut sources: Option<&mut Contributors>,
    ) -> Scene {
        let capture = sources.is_some();
        let bounds = state.space.output_geometry(&self.output).unwrap();
        let mut scene = self.scene(capture);
        state.stage(self.id, bounds, queued);
        let mut owner = None;
        let mut private = false;
        for layer in queued.layers.iter().rev() {
            if capture && owner != Some(&layer.window) {
                owner = Some(&layer.window);
                private = state.private_window(&layer.window);
            }
            let location = (layer.bounds.loc - bounds.loc).to_f64();
            let sampled = with_states(&layer.surface, |data| {
                scene.sample(&layer.surface, data, location, private)
            });
            if sampled && let Some(sources) = &mut sources {
                sources.windows.push(shell::key(&layer.window));
            }
        }
        scene.overlays = scene.samples.len();
        Self::overlays(
            state,
            &mut scene,
            queued,
            bounds.loc.to_f64(),
            capture,
            sources.map(|s| &mut s.overlays),
        );
        scene
    }

    fn overlays(
        state: &State,
        scene: &mut Scene,
        queued: &mut Queued,
        origin: Point<f64, Logical>,
        capture: bool,
        mut sources: Option<&mut Vec<WlSurface>>,
    ) -> usize {
        if let Some(icon) = state.drag_icon() {
            scene.overlay(
                icon,
                state.pointer.current_location() - origin + state.drag_icon_offset().to_f64(),
                queued,
                capture && state.private_overlay(icon),
                false,
                sources.as_deref_mut(),
            );
        }
        let cursor = scene.samples.len();
        let view = queued
            .workspace
            .as_ref()
            .map(|plan| plan.magnification)
            .unwrap_or_default();
        let placement = state.place_cursor(origin, scene.scale, view);
        if let Some(location) = placement.surface
            && let CursorImageStatus::Surface(surface) = state.visible_cursor()
        {
            scene.overlay(
                surface,
                location,
                queued,
                capture && state.private_overlay(surface),
                false,
                sources,
            );
        } else if let Some(hot) = placement.marker
            && crosshair(hot).iter().any(|rect| rect.overlaps(scene.clip))
        {
            scene.image.cross = Some(hot);
        }
        cursor
    }
}

fn destination(location: Point<f64, Logical>, size: Size<i32, Logical>, scale: f64) -> Pixels {
    let start = location.to_physical(scale).to_i32_round();
    let end = (location + size.to_point().to_f64())
        .to_physical(scale)
        .to_i32_round();
    Rectangle::new(start, (end - start).to_size())
}

impl Scene {
    fn render(
        &self,
        renderer: &mut Renderer,
        pass: Pass<'_>,
        clock: Option<f32>,
        scanout: Option<&yambaru_render::Scanout>,
    ) -> Result<Frame, Error> {
        let Pass {
            destination,
            target,
            deadline,
            cursor,
            calibration,
        } = pass;
        let mut draws = Vec::with_capacity(self.samples.len() + 2);
        for index in 0..self.samples.len() {
            draws.push(self.draw(index, cursor, self.samples[index].private));
        }
        self.crosshair(&mut draws, cursor);
        let size = [self.clip.size.w as u32, self.clip.size.h as u32];
        let plan = Plan {
            target,
            size,
            deadline,
            draws: &draws,
            cursor: None,
            readback: false,
        };
        let scene = WindowScene {
            panel: clock.map(|seconds| panel(size, seconds)),
            calibration,
            ..Default::default()
        };
        match scanout {
            Some(out) => renderer.windows_scanout(plan, destination, 0, scene, out),
            None => renderer.windows(plan, destination, 0, scene),
        }
    }
}

fn panel(size: [u32; 2], seconds: f32) -> Panel {
    Panel {
        origin: size.map(|extent| (extent / 4) as i32),
        size: size.map(|extent| (extent / 2).max(1)),
        seconds,
        progress: seconds.fract(),
    }
}

impl Scene {
    fn draw<'a>(&'a self, index: usize, blank: &'a Texture, private: bool) -> Draw<'a> {
        let destination = self.image.surfaces[index].1;
        let origin = [destination.loc.x, destination.loc.y];
        let mut draw = if private {
            // Redaction is decided before binding sources. No descriptor in
            // the export pass can address a protected image.
            Draw::new(blank, origin)
        } else {
            let sample = &self.samples[index];
            Draw {
                source: sample.source,
                transform: sample.transform,
                color: sample.color,
                ..Draw::new(&sample.texture, origin)
            }
        };
        draw.size = [destination.size.w as u32, destination.size.h as u32];
        draw.overlay = index >= self.overlays;
        draw.privacy = Privacy {
            private,
            parent: None,
        };
        draw
    }

    fn crosshair<'a>(&self, draws: &mut Vec<Draw<'a>>, cursor: &'a Texture) {
        if let Some(hot) = self.image.cross {
            for rect in crosshair(hot) {
                draws.push(Draw {
                    size: [rect.size.w as u32, rect.size.h as u32],
                    overlay: true,
                    ..Draw::new(cursor, [rect.loc.x, rect.loc.y])
                });
            }
        }
    }

    fn sources(&self, owners: &Contributors, panel: bool) -> Sources {
        let mut sources = Sources::default();
        self.contributors(
            &[],
            coverage::Stack::File {
                glass: panel,
                hook: None,
            },
            |i| self.samples[i].private,
            |i| {
                if i < self.overlays {
                    sources.window(owners.windows[i]);
                } else {
                    sources.overlay(Node::path(&owners.overlays[i - self.overlays]));
                }
            },
        );
        sources
    }

    // Walk the submitted stack from front to back. Only known opacity
    // occludes. A hidden request stays on its sample for a later reveal;
    // frame callbacks were captured independently when staging the scene.
    fn visible_feedback(
        &mut self,
        windows: &[yambaru_render::Window],
        shell: Option<(&mut Scene, usize)>,
        opaque_fills: impl IntoIterator<Item = Pixels>,
        indicator: bool,
    ) -> Vec<Feedback> {
        let first = self.samples.iter().position(|s| s.feedback.is_some());
        let shell_first = shell
            .as_ref()
            .and_then(|(s, _)| s.samples.iter().position(|s| s.feedback.is_some()));
        if first.is_none() && shell_first.is_none() {
            return Vec::new();
        }
        let mut covered = Region32::default();
        if indicator {
            let size = [self.clip.size.w as u32, self.clip.size.h as u32];
            cast::indicator(size, |[x, y, w, h], _| {
                covered = covered.union_rect(x as i32, y as i32, w, h);
            });
        }
        if let Some(hot) = self.image.cross {
            for rect in crosshair(hot) {
                covered = union_rect(&covered, rect);
            }
        }
        let mut feedback = Vec::new();
        if let Some((shell, foreground)) = shell {
            // Occlusion follows the actual interleaved draw order, even
            // though the shell is never part of a retained workspace.
            self.collect_feedback(
                foreground..self.samples.len(),
                windows,
                &mut covered,
                &mut feedback,
            );
            shell.collect_feedback(
                shell.overlays..shell.samples.len(),
                &[],
                &mut covered,
                &mut feedback,
            );
            self.collect_feedback(0..foreground, windows, &mut covered, &mut feedback);
            if let Some(first) = shell_first.filter(|&i| i < shell.overlays) {
                // Card fills sit behind workspace samples but in front of
                // the lower shell band, even on an empty workspace.
                for rect in opaque_fills {
                    covered = union_rect(&covered, rect);
                }
                shell.collect_feedback(first..shell.overlays, &[], &mut covered, &mut feedback);
            }
        } else {
            self.collect_feedback(
                first.unwrap()..self.samples.len(),
                windows,
                &mut covered,
                &mut feedback,
            );
        }
        feedback
    }

    fn collect_feedback(
        &mut self,
        range: std::ops::Range<usize>,
        windows: &[yambaru_render::Window],
        covered: &mut Region32,
        feedback: &mut Vec<Feedback>,
    ) {
        for i in range.rev() {
            let sample = &mut self.samples[i];
            let destination = self.image.surfaces[i].1;
            let rect = destination.intersection(self.clip).unwrap();
            if occluded(covered, rect) {
                continue;
            }
            if let Some(ticket) = sample.feedback.take() {
                feedback.push(ticket);
            }
            let window = windows
                .iter()
                .rev()
                .find(|window| (window.first..window.first + window.count).contains(&i));
            if let Some(window) = window {
                *covered =
                    workspace::occlude(std::mem::take(covered), window, &sample.opaque, rect);
                continue;
            }
            match &sample.opaque {
                Opacity::Full => *covered = union_rect(covered, rect),
                Opacity::Region(region, size) => {
                    *covered = covered.union(&opaque_region(region, *size, destination));
                }
                Opacity::Unknown => (),
            }
        }
    }

    fn overlay(
        &mut self,
        root: &WlSurface,
        origin: Point<f64, Logical>,
        queued: &mut Queued,
        private: bool,
        locker: bool,
        mut sources: Option<&mut Vec<WlSurface>>,
    ) {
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
                if locker && surface == root {
                    // The configured root fills the mode even with fractional
                    // rounding. Only an actual sample earns a UI receipt.
                    if let Some(sample) = buffer::sample(data)
                        && self.push(surface, data, sample, self.clip, false)
                    {
                        queued.drawn = Some(surface.clone());
                        queued.pace(surface, data);
                    }
                } else if let Some(view) = buffer::view(data)
                    && subsurface::visible(data)
                    && self.sample(surface, data, *origin + view.offset.to_f64(), private)
                {
                    if self.members.is_some() {
                        queued.pace(surface, data);
                    }
                    if let Some(sources) = &mut sources {
                        sources.push(surface.clone());
                    }
                }
            },
            |_, _, _| true,
        );
        // Smithay walks front to back; composition runs in the other direction.
        self.samples[first..].reverse();
        self.image.surfaces[first..].reverse();
        if let Some(sources) = sources {
            let start = sources.len() - (self.samples.len() - first);
            sources[start..].reverse();
        }
    }

    fn sample(
        &mut self,
        surface: &WlSurface,
        data: &SurfaceData,
        location: Point<f64, Logical>,
        private: bool,
    ) -> bool {
        let Some(sample) = buffer::sample(data) else {
            return false;
        };
        let destination = destination(location, sample.view.dst, self.scale);
        if !destination.overlaps(self.clip) {
            return false;
        }
        self.push(surface, data, sample, destination, private)
    }

    fn push(
        &mut self,
        surface: &WlSurface,
        data: &SurfaceData,
        sample: buffer::Sample,
        destination: Pixels,
        private: bool,
    ) -> bool {
        let Some(texture) = sample.content.texture() else {
            if self.members.is_some() {
                buffer::discard(data, sample.commit);
            }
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
            format: sample.content.layout.format,
            patch: None,
            private,
            kind: SampleKind::Live,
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
        if let Some(members) = &mut self.members {
            members.insert(sample.commit.generation, surface.clone());
        }
        // Include metadata-only commits in the immutable image key.
        self.image.surfaces.push((sample.commit, destination));
        true
    }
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
