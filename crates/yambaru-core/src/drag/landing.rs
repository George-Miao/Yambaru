use std::rc::Rc;

use super::evidence::{Space, subscribed};
use super::{Action, Hit, Kind, Sample, Tile};
use crate::geometry::{Point, Rect};
use crate::layout::{Layer, Target};
use crate::scene::Scene;
use crate::{OutputId, Placement};

#[derive(Debug, PartialEq)]
enum Change {
    Insert(Target, i32),
    Float(Rect),
    Home,
    Share { key: Rc<str>, explicit: bool },
}

/// Retain the entire selected reference across release, including the
/// original join (or absence) of the dragged window at the destination.
#[derive(Debug, PartialEq)]
pub(super) struct Landing {
    output: OutputId,
    space: Space,
    placement: Placement,
    joined: Option<u64>,
    anchor: Option<Tile>,
    change: Change,
    pub guide: Option<Rect>,
}

impl Landing {
    pub fn select(
        scene: &Scene,
        source: Tile,
        kind: Kind,
        sample: Sample<'_>,
        point: Point,
        ghost: Rect,
    ) -> Option<Self> {
        let head = sample.head;
        let origin = source.target.placement;
        let mut space = head.active;
        let mut key = &head.tag;
        let mut explicit = false;
        let mut guide = None;
        let anchor = match sample.hit {
            Hit::Indicator(item) if item.bounds.contains(point) => {
                space = item.space;
                key = &item.tag;
                explicit = item.explicit;
                guide = item.bounds.intersection(head.head.area);
                None
            }
            // An expansion is never a drop target for another tile.
            // Its displayed pixels can back a local overlay move.
            Hit::Window(tile)
                if tile.covers(sample, point)
                    && (matches!(tile.slot.layer, Layer::Float | Layer::Tile)
                        || ((source.pinned || source.scratchpad)
                            && kind == Kind::Move
                            && origin.workspace == space.id)) =>
            {
                Some(*tile)
            }
            Hit::Background
                if head.work.contains(point)
                    && (space.empty
                        || (source.slot.layer == Layer::Float && origin.workspace == space.id)) =>
            {
                None
            }
            _ => return None,
        };
        let window = origin.window;
        let placement = Placement {
            window,
            workspace: space.id,
        };
        let joined = scene.desktop().joined(placement);
        if !scene.desktop().allows(placement) || (kind == Kind::Move && scene.covered(placement)) {
            return None;
        }
        let local = space.id == origin.workspace;
        if source.scratchpad && !local {
            return None;
        }
        let change = if kind == Kind::Share {
            let key = key.as_ref()?;
            if !subscribed(scene, space, key, explicit) {
                return None;
            }
            if let Some(tile) = anchor {
                guide = tile.slot.clip;
            }
            Change::Share {
                key: Rc::clone(key),
                explicit,
            }
        } else if matches!(sample.hit, Hit::Indicator(_)) {
            if local || explicit {
                return None;
            }
            Change::Home
        } else {
            let floating = if source.scratchpad {
                true
            } else if joined.is_some() {
                scene
                    .layout(space.id)?
                    .placement(window)?
                    .float_bounds()
                    .is_some()
            } else {
                source.slot.layer == Layer::Float
            };
            if floating {
                let origin = Point {
                    x: ghost.origin.x.checked_sub(head.work.origin.x)?,
                    y: ghost.origin.y.checked_sub(head.work.origin.y)?,
                };
                Change::Float(Rect {
                    origin,
                    size: ghost.size,
                })
            } else if let Some(tile) = anchor.filter(|tile| tile.slot.window != window) {
                let target = tile.slot.target_at(space.mode, point)?;
                guide = Some(tile.slot.guide(target.direction)?);
                Change::Insert(target, tile.displacement())
            } else if !local {
                Change::Home
            } else {
                return None;
            }
        };
        Some(Self {
            output: head.output,
            space,
            placement,
            joined,
            anchor,
            change,
            guide,
        })
    }

    pub fn current(&self, scene: &Scene) -> bool {
        let desktop = scene.desktop();
        self.space.current(scene, self.output)
            && desktop.joined(self.placement) == self.joined
            && desktop.allows(self.placement)
            && self.anchor.is_none_or(|tile| tile.current(scene))
            && match &self.change {
                Change::Share { key, explicit } => subscribed(scene, self.space, key, *explicit),
                _ => !scene.covered(self.placement),
            }
    }

    /// All identities, eligibility and insertion preconditions have been
    /// validated under this same scene borrow. The only fallible mutation is
    /// the desktop operation, which itself is atomic (including tail growth).
    pub fn apply(self, scene: &mut Scene, origin: Placement) -> Option<Action> {
        let Placement { window, workspace } = self.placement;
        if let Change::Share { key, .. } = self.change {
            scene.desktop_mut().share(window, &key).ok()?;
            return Some(Action::Shared(self.placement));
        }
        if let Change::Float(rect) = self.change
            && scene.desktop().summoned() == Some(self.placement)
        {
            scene.desktop_mut().resize_scratchpad(self.placement, rect);
            return Some(Action::Moved(self.placement));
        }
        if workspace != origin.workspace {
            scene.desktop_mut().move_home(window, workspace).ok()?;
        }
        let layout = scene
            .layout_mut(workspace)
            .expect("validated destination now contains the window");
        match self.change {
            Change::Insert(target, delta) => {
                assert!(layout.place(window, target), "distinct live members");
                layout.reveal(window, delta);
            }
            Change::Float(rect) => {
                assert!(
                    layout.set_float_bounds(window, Some(rect)),
                    "materialized placement"
                );
            }
            Change::Home => layout.reveal(window, 0),
            Change::Share { .. } => unreachable!(),
        }
        Some(Action::Moved(self.placement))
    }
}
