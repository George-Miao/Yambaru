//! One move-only transaction inside the seat's existing control grab. The
//! adapter admits the chord, pairs its button and holds the grab through
//! `finish`. On Escape or capture loss simply drop the drag. Never apply a
//! preview to canonical layout or grant input from its passive views.

mod edge;
mod evidence;
mod landing;
mod scroll;

use std::time::Duration;

pub use edge::ResizeEdge;
pub use evidence::{Head, Hit, Indicator, Sample, Tile};
use landing::Landing;
use scroll::Scroll;

use crate::control::{Grab, GrabId};
use crate::geometry::{Point, Rect};
use crate::layout::{Layer, Mode, ResizePress};
use crate::scene::Scene;
use crate::{OutputId, Placement, WorkspaceId};

/// Chosen on the initiating press. Modifier changes never change an operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Move,
    Share,
    Resize,
    Pan,
}

/// Apply `delta` to the ordinary `Scene::preview` only on this output. Retain
/// the token with each passive `Tile` through the matching presentation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Pan {
    grab: GrabId,
    output: OutputId,
    workspace: WorkspaceId,
    delta: i32,
}

impl Pan {
    pub fn output(self) -> OutputId {
        self.output
    }

    pub fn workspace(self) -> WorkspaceId {
        self.workspace
    }

    pub fn delta(self) -> i32 {
        self.delta
    }
}

/// Global logical feedback. `valid == false` is a temporary absence of a
/// drop target, not cancellation. Only edge dwell requests another tick.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Preview {
    pub ghost: Option<Rect>,
    pub guides: [Option<Rect>; 2],
    /// Split drops mark an entire destination half instead of its outline.
    pub fill_guides: bool,
    pub pan: Option<Pan>,
    pub valid: bool,
    pub deadline: Option<Duration>,
}

/// Receipt for one already committed policy action. The adapter still owns
/// grab release, any explicit workspace activation, re-solving and redraw.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Moved(Placement),
    Shared(Placement),
    Resized(Placement),
    Panned(Pan),
}

#[derive(Debug)]
pub struct Drag {
    grab: GrabId,
    kind: Kind,
    origin: Head,
    source: Option<Tile>,
    home: Option<WorkspaceId>,
    press: (f64, f64),
    resize: Option<ResizePress>,
    scroll: Scroll,
    hover: Option<Head>,
    landing: Option<Landing>,
    previous: Option<(f64, f64)>,
    last: Duration,
    cancelled: bool,
}

impl Drag {
    pub fn begin(scene: &Scene, grab: GrabId, kind: Kind, sample: Sample<'_>) -> Option<Self> {
        let origin = sample.head;
        let point = sample.point(scene)?;
        if scene.control().grab() != Some(grab)
            || grab.output() != origin.output
            || grab.workspace() != origin.active.id
            || !origin.work.contains(point)
        {
            return None;
        }
        let source = match sample.hit {
            Hit::Window(tile)
                if matches!(tile.slot.layer, Layer::Tile | Layer::Float)
                    && tile.owner()
                    && tile.covers(sample, point) =>
            {
                Some(*tile)
            }
            Hit::Background if kind == Kind::Pan => None,
            _ => return None,
        };
        if source.is_some_and(|tile| tile.scratchpad) && !matches!(kind, Kind::Move | Kind::Resize)
        {
            return None;
        }
        let layout = scene.layout(origin.active.id)?;
        if kind == Kind::Pan {
            if grab.kind() != Grab::Pan || !layout.mode().is_strip() {
                return None;
            }
        } else if grab.kind() != Grab::Drag || grab.target()? != source?.target {
            return None;
        }
        let resize = if kind == Kind::Resize {
            let tile = source?;
            let press = layout.resize_press(origin.head.area, tile.slot, point)?;
            if matches!(press, ResizePress::Fixed { .. })
                && (tile.canonical_clip != Some(press.clip())
                    || tile.nearest(sample.x, sample.y).is_none())
            {
                return None;
            }
            Some(press)
        } else {
            None
        };
        Some(Self {
            grab,
            kind,
            origin: origin.clone(),
            source,
            home: source.and_then(|tile| scene.desktop().home(tile.slot.window)),
            press: (sample.x, sample.y),
            resize,
            scroll: Scroll::default(),
            hover: None,
            landing: None,
            previous: None,
            last: sample.at,
            cancelled: false,
        })
    }

    /// Revalidate on scene reconciliation even if the pointer is stationary.
    pub fn current(&self, scene: &Scene) -> bool {
        self.live(scene)
            && self.resize.is_none_or(|press| {
                (self.origin.active.mode != Mode::Split
                    && matches!(press, ResizePress::Adjustable(_)))
                    || self.press_current(scene, press)
            })
    }

    fn press_current(&self, scene: &Scene, press: ResizePress) -> bool {
        let point = Point {
            x: self.press.0.floor() as i32,
            y: self.press.1.floor() as i32,
        };
        scene
            .layout(self.origin.active.id)
            .and_then(|layout| layout.resize_press(self.origin.head.area, self.source?.slot, point))
            == Some(press)
    }

    // Resize motion and release validate the press while computing their
    // own projection. Only a stationary grab needs the extra check above.
    fn live(&self, scene: &Scene) -> bool {
        !self.cancelled
            && scene.control().grab() == Some(self.grab)
            && self.origin.current(scene)
            && self.source.is_none_or(|tile| {
                tile.current(scene) && scene.desktop().home(tile.slot.window) == self.home
            })
            && self.hover.as_ref().is_none_or(|head| head.current(scene))
            && self
                .landing
                .as_ref()
                .is_none_or(|landing| landing.current(scene))
    }

    fn validate(&self, scene: &Scene, sample: Sample<'_>) -> Option<Point> {
        if sample.at < self.last || !self.live(scene) {
            return None;
        }
        for old in self.hover.iter().chain([&self.origin]) {
            if old.output == sample.head.output && old.head != sample.head.head {
                return None;
            }
        }
        sample.point(scene)
    }

    fn pan(&self, head: &Head, delta: i32) -> Pan {
        Pan {
            grab: self.grab,
            output: head.output,
            workspace: head.active.id,
            delta,
        }
    }

    fn displacement(&self, scene: &Scene, sample: Sample<'_>) -> Option<Pan> {
        let layout = scene.layout(self.origin.active.id)?;
        // A pan stays on the pressed strip even across an output boundary.
        let distance = if self.origin.active.mode == Mode::Vertical {
            self.press.1 - sample.y
        } else {
            self.press.0 - sample.x
        };
        let delta = layout.clamp_pan(self.origin.head.area, distance.round() as i32)?;
        (delta != 0).then(|| self.pan(&self.origin, delta))
    }

    fn ghost(&self, sample: Sample<'_>) -> Option<Rect> {
        let rect = self.source?.slot.rect;
        let offset =
            |origin: i32, delta: f64| (i64::from(origin) + delta.round() as i64).try_into().ok();
        let x = offset(rect.origin.x, sample.x - self.press.0)?;
        let y = offset(rect.origin.y, sample.y - self.press.1)?;
        Some(Rect {
            origin: Point { x, y },
            ..rect
        })
    }

    /// Advance from pointer motion or a monotonic frame deadline. `None`
    /// permanently invalidates the transaction; an invalid preview does not.
    pub fn update(&mut self, scene: &Scene, sample: Sample<'_>) -> Option<Preview> {
        let next = self.advance(scene, sample);
        self.cancelled = next.is_none();
        next
    }

    fn advance(&mut self, scene: &Scene, sample: Sample<'_>) -> Option<Preview> {
        let point = self.validate(scene, sample)?;
        let elapsed = sample.at - self.last;
        self.last = sample.at;
        self.previous = Some((sample.x, sample.y));
        let mut preview = Preview::default();
        match self.kind {
            Kind::Pan => {
                preview.pan = self.displacement(scene, sample);
                preview.valid = preview.pan.is_some();
            }
            Kind::Resize => {
                let Some(resize) = self.resize?.grip() else {
                    return Some(preview);
                };
                let layout = scene.layout(self.origin.active.id)?;
                let (ghost, guides) = layout.resize_feedback(resize, point)?;
                preview.guides = guides;
                preview.ghost = Some(ghost);
                preview.valid = true;
            }
            Kind::Move | Kind::Share => {
                let source = self.source?;
                let head = sample.head;
                self.hover = Some(head.clone());
                let ghost = self.ghost(sample)?;
                preview.ghost = Some(ghost);
                if self.kind == Kind::Move && source.slot.layer == Layer::Tile {
                    let layout = scene.layout(head.active.id)?;
                    preview.deadline = self.scroll.edge(layout, sample, point, elapsed);
                    if self.scroll.delta != 0 {
                        preview.pan = Some(self.pan(head, self.scroll.delta));
                    }
                }
                self.landing = Landing::select(scene, source, self.kind, sample, point, ghost);
                if let Some(landing) = &self.landing {
                    preview.guides[0] = landing.guide;
                    preview.fill_guides = self.kind == Kind::Move
                        && head.active.mode == Mode::Split
                        && matches!(sample.hit, Hit::Window(_));
                    preview.valid = true;
                }
            }
        }
        Some(preview)
    }

    /// Consume the grab's transaction, not the control grab itself. Resolve a
    /// final motion even without an intermediate update, but never silently
    /// substitute a different guide beneath a stationary pointer.
    pub fn finish(self, scene: &mut Scene, sample: Sample<'_>) -> Option<Action> {
        let point = self.validate(scene, sample)?;
        match self.kind {
            Kind::Pan => {
                let pan = self.displacement(scene, sample)?;
                scene.layout_mut(pan.workspace)?.pan(pan.delta);
                Some(Action::Panned(pan))
            }
            Kind::Resize => {
                let source = self.source?;
                let placement = source.target.placement;
                let resize = self.resize?.grip()?;
                let layout = scene.layout_mut(placement.workspace)?;
                if !layout.resize(resize, point) {
                    return None;
                }
                if source.scratchpad {
                    let (_, request) = layout.scratchpad.expect("validated scratchpad resize");
                    scene.desktop_mut().resize_scratchpad(placement, request);
                }
                Some(Action::Resized(placement))
            }
            Kind::Move | Kind::Share => {
                let source = self.source?;
                let landing =
                    Landing::select(scene, source, self.kind, sample, point, self.ghost(sample)?)?;
                if self.previous == Some((sample.x, sample.y))
                    && self.landing.as_ref() != Some(&landing)
                {
                    return None;
                }
                landing.apply(scene, source.target.placement)
            }
        }
    }
}
