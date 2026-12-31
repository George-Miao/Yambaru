use std::rc::Rc;
use std::time::Duration;

use super::Pan;
use crate::control::{Content, Lifetime, Role, Target, View};
use crate::geometry::{Point, Rect};
use crate::layout::{Layer, Layout, Mode, Slot, Tab};
use crate::presented::{Fit, Frame};
use crate::scene::{Output, Scene};
use crate::{Desktop, OutputId, WorkspaceId};

fn tag(desktop: &Desktop, workspace: WorkspaceId, indicated: Option<&str>) -> Option<Rc<str>> {
    let mut tags = desktop.subscription_keys(workspace).map(|(name, _)| name);
    let selected = match indicated {
        Some(name) => tags.find(|key| key.as_ref() == name)?,
        None => {
            let single = tags.next()?;
            tags.next().is_none().then_some(single)?
        }
    };
    Some(Rc::clone(selected))
}

/// A gap in a nonempty workspace, including a suppressed or wholly offscreen
/// membership, is not a drop on an empty workspace.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Space {
    pub id: WorkspaceId,
    pub mode: Mode,
    partition_revision: u64,
    pub empty: bool,
    joined: u64,
}

impl Space {
    fn new(scene: &Scene, output: OutputId, id: WorkspaceId) -> Option<Self> {
        let desktop = scene.desktop();
        if desktop.sleeping() || desktop.output(id) != Some(output) {
            return None;
        }
        let layout = scene.layout(id)?;
        Some(Self {
            id,
            mode: layout.mode(),
            partition_revision: layout.partition_revision(),
            empty: desktop.members(id).next().is_none(),
            joined: desktop.last_join(id),
        })
    }

    pub fn current(self, scene: &Scene, output: OutputId) -> bool {
        Self::new(scene, output, self.id) == Some(self)
    }
}

/// Capture once when painting an output. Keep this and the actual topmost
/// hits with its submission; publish them only on a successful flip.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Head {
    pub(super) output: OutputId,
    pub(super) active: Space,
    pub(super) head: Output,
    pub(super) work: Rect,
    pub(super) tag: Option<Rc<str>>,
}

impl Head {
    pub fn new(scene: &Scene, output: OutputId, head: Output) -> Option<Self> {
        let id = scene.desktop().active(output)?;
        let active = Space::new(scene, output, id)?;
        Some(Self {
            output,
            active,
            head,
            work: scene.layout(id)?.work(head.area)?,
            tag: tag(scene.desktop(), id, None),
        })
    }

    /// A provisional client can join without changing a single visible
    /// cell. Navigation needs the same divider, not an identical member list.
    pub fn same_partition(&self, layout: &Layout) -> bool {
        self.active.mode == layout.mode()
            && self.active.partition_revision == layout.partition_revision()
    }

    /// A live workspace may have a different partition even though
    /// its workspace ID, membership, output and layout name still match.
    pub fn current(&self, scene: &Scene) -> bool {
        self.active.current(scene, self.output)
            && scene.desktop().active(self.output) == Some(self.active.id)
            && scene
                .layout(self.active.id)
                .and_then(|l| l.work(self.head.area))
                == Some(self.work)
    }
}

/// A displayed workspace or explicit tag affordance, including inactive
/// destinations. An ambiguous workspace can accept moves but not shares.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Indicator {
    pub(super) output: OutputId,
    pub(super) space: Space,
    pub(super) bounds: Rect,
    pub(super) tag: Option<Rc<str>>,
    pub(super) explicit: bool,
}

impl Indicator {
    pub fn new(
        scene: &Scene,
        output: OutputId,
        workspace: WorkspaceId,
        bounds: Rect,
        indicated: Option<&str>,
    ) -> Option<Self> {
        let space = Space::new(scene, output, workspace)?;
        let tag = tag(scene.desktop(), workspace, indicated);
        let explicit = indicated.is_some();
        (!explicit || tag.is_some()).then_some(Self {
            output,
            space,
            bounds,
            tag,
            explicit,
        })
    }
}

pub(super) fn subscribed(scene: &Scene, space: Space, key: &Rc<str>, explicit: bool) -> bool {
    tag(scene.desktop(), space.id, explicit.then_some(key.as_ref()))
        .is_some_and(|live| Rc::ptr_eq(&live, key))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Source {
    Presented(Lifetime, Role),
    Passive(Pan, u64),
}

/// Evidence taken from the same rendered slot and fit, not a fresh solve at
/// pointer time. A passive projection may supply a guide but never a press.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tile {
    pub(super) target: Target,
    pub(super) slot: Slot,
    pub(super) pinned: bool,
    pub(super) scratchpad: bool,
    pub(super) fit: Fit,
    pub(super) canonical_clip: Option<Rect>,
    source: Source,
}

impl Tile {
    pub fn new(scene: &Scene, view: View, frame: &Frame) -> Option<Self> {
        let control = scene.control();
        let lifetime = control.lifetime(view.target)?;
        if control.view(view.target)? != view || !frame.matches(view, lifetime) {
            return None;
        }
        let source = Source::Presented(lifetime, control.role(view.target)?);
        Self::capture(scene, view, frame.fit(), source)
    }

    /// Keep the actual cumulative displacement used by `Scene::preview`
    /// through submission. Only the same grab may use this layer on drop.
    pub fn preview(scene: &Scene, view: View, fit: Fit, pan: Pan) -> Option<Self> {
        let p = view.target.placement;
        if pan.workspace != p.workspace
            || pan.output != view.target.output
            || fit.slot() != view.slot
        {
            return None;
        }
        let source = Source::Passive(pan, scene.desktop().joined(p)?);
        Self::capture(scene, view, fit, source)
    }

    fn capture(scene: &Scene, view: View, fit: Fit, source: Source) -> Option<Self> {
        let p = view.target.placement;
        let layout = scene.layout(p.workspace)?;
        let [left, top, right, bottom] = fit.clip();
        if left >= right || top >= bottom {
            return None;
        }
        let slot = fit.slot();
        let clip = slot.intersection(fit.viewport())?;
        let clip = match source {
            Source::Presented(..) => clip,
            Source::Passive(..) => clip.intersection(view.clip)?,
        };
        let tile = Self {
            target: view.target,
            pinned: layout.always_on_top(p.window),
            scratchpad: scene.desktop().summoned() == Some(p),
            slot: Slot {
                window: p.window,
                layer: layout.layer(p.window)?,
                tab: view
                    .tab
                    .map(|(position, count)| Tab::Active { position, count }),
                rect: slot,
                clip: Some(clip),
            },
            fit,
            canonical_clip: (slot == view.slot).then_some(view.clip),
            source,
        };
        (view.content == Content::Mapped && tile.current(scene)).then_some(tile)
    }

    /// Evidence about the source as painted. A historical role cannot
    /// authorize a new client input event or substitute for a live grab.
    pub fn presented(&self) -> Option<(Lifetime, Role, Layer)> {
        match self.source {
            Source::Presented(owner, role) => Some((owner, role, self.slot.layer)),
            Source::Passive(..) => None,
        }
    }

    pub(super) fn owner(self) -> bool {
        matches!(self.source, Source::Presented(_, Role::Owner))
    }

    pub(super) fn displacement(self) -> i32 {
        match self.source {
            Source::Presented(..) => 0,
            Source::Passive(pan, _) => pan.delta,
        }
    }

    pub(super) fn current(self, scene: &Scene) -> bool {
        let p = self.target.placement;
        let Some(layout) = scene.layout(p.workspace) else {
            return false;
        };
        layout.layer(p.window) == Some(self.slot.layer)
            && layout.always_on_top(p.window) == self.pinned
            && (scene.desktop().summoned() == Some(p)) == self.scratchpad
            && match self.source {
                Source::Presented(life, role) => {
                    life.current(scene.desktop())
                        && scene.control().lifetime(self.target) == Some(life)
                        && scene.control().role(self.target) == Some(role)
                }
                Source::Passive(pan, joined) => {
                    scene.control().grab() == Some(pan.grab)
                        && scene.desktop().joined(p) == Some(joined)
                        && scene.desktop().is_visible(p)
                        && scene.desktop().output(p.workspace) == Some(self.target.output)
                }
            }
    }

    pub(super) fn covers(self, sample: Sample<'_>, point: Point) -> bool {
        self.slot.clip.is_some_and(|clip| clip.contains(point))
            && self.fit.contains(sample.x, sample.y)
    }
}

/// The adapter resolves front-to-back occlusion and input regions. Use
/// `Blocked` for a popup, clipped/stale layer or unsupported shell target,
/// never `Background` as a fallback for a failed hit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hit<'a> {
    Window(&'a Tile),
    Indicator(&'a Indicator),
    Background,
    Blocked,
}

/// Absolute, global logical coordinates, including across mixed-scale heads.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample<'a> {
    pub at: Duration,
    pub x: f64,
    pub y: f64,
    pub head: &'a Head,
    pub hit: Hit<'a>,
}

impl Sample<'_> {
    pub(super) fn point(self, scene: &Scene) -> Option<Point> {
        let coordinate = |v: f64| {
            let n = v.floor() as i32;
            (f64::from(n) == v.floor()).then_some(n)
        };
        let point = Point {
            x: coordinate(self.x)?,
            y: coordinate(self.y)?,
        };
        if !self.head.current(scene) || !self.head.head.area.contains(point) {
            return None;
        }
        match self.hit {
            Hit::Window(tile) if tile.target.output != self.head.output || !tile.current(scene) => {
                None
            }
            Hit::Indicator(item)
                if item.output != self.head.output || !item.space.current(scene, item.output) =>
            {
                None
            }
            _ => Some(point),
        }
    }
}
