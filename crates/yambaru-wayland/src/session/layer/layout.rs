use std::collections::BTreeMap;

use smithay::wayland::shell::wlr_layer::{Anchor, ExclusiveZone, KeyboardInteractivity, Layer};
use yambaru_core::layout::Insets;
use yambaru_core::scene::Scene;
use yambaru_core::{OutputId, WorkspaceId};

use super::{Bounds, Extent, Location};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Settings {
    pub layer: Layer,
    pub keyboard: KeyboardInteractivity,
    pub size: Extent,
    pub anchor: Anchor,
    pub zone: ExclusiveZone,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub left: i32,
}

// Do not subtract a signed margin from a signed coordinate until both have
// been widened. In particular i32::MIN is a valid negative margin.
struct Axis {
    start: i64,
    end: i64,
    leading: bool,
    trailing: bool,
}

impl Axis {
    fn new(origin: i32, length: i32, leading: Option<i32>, trailing: Option<i32>) -> Self {
        Self {
            start: i64::from(origin) + i64::from(leading.unwrap_or_default()),
            end: i64::from(origin) + i64::from(length) - i64::from(trailing.unwrap_or_default()),
            leading: leading.is_some(),
            trailing: trailing.is_some(),
        }
    }

    fn suggest(&self, requested: i32) -> i32 {
        let limit = if requested == 0 { i32::MAX } else { requested };
        (self.end - self.start).clamp(1, i64::from(limit)) as i32
    }

    // The configured size is only a hint. Place the applied viewport, even
    // when an older buffer is still in use while a resize is outstanding.
    fn place(&self, size: i32) -> i32 {
        let size = i64::from(size);
        let start = match (self.leading, self.trailing) {
            (true, false) => self.start,
            (false, true) => self.end - size,
            _ => self.start + (self.end - self.start - size).div_euclid(2),
        };
        start.clamp(i64::from(i32::MIN), i64::from(i32::MAX) - size) as i32
    }
}

impl Settings {
    pub fn valid(&self) -> bool {
        (self.size.w != 0 || self.anchor.anchored_horizontally())
            && (self.size.h != 0 || self.anchor.anchored_vertically())
    }

    pub fn geometry(&self, area: Bounds, applied: Option<Extent>) -> (Extent, Location) {
        let side = |edge, margin| self.anchor.contains(edge).then_some(margin);
        let x = Axis::new(
            area.loc.x,
            area.size.w,
            side(Anchor::LEFT, self.left),
            side(Anchor::RIGHT, self.right),
        );
        let y = Axis::new(
            area.loc.y,
            area.size.h,
            side(Anchor::TOP, self.top),
            side(Anchor::BOTTOM, self.bottom),
        );
        let suggested = (x.suggest(self.size.w), y.suggest(self.size.h)).into();
        let actual = applied.unwrap_or(suggested);
        (suggested, (x.place(actual.w), y.place(actual.h)).into())
    }

    // Only a single edge, optionally with both perpendicular edges, has
    // an unambiguous normal in protocol versions 1–4. Corners are neutral.
    pub fn exclusive(&self) -> Option<Anchor> {
        let ExclusiveZone::Exclusive(_) = self.zone else {
            return None;
        };
        let a = self.anchor;
        let vertical = a.contains(Anchor::TOP) != a.contains(Anchor::BOTTOM);
        let horizontal = a.contains(Anchor::LEFT) != a.contains(Anchor::RIGHT);
        match (vertical, horizontal) {
            (true, false) => Some(a & (Anchor::TOP | Anchor::BOTTOM)),
            (false, true) => Some(a & (Anchor::LEFT | Anchor::RIGHT)),
            _ => None,
        }
    }
}

pub(super) struct Work {
    full: Bounds,
    available: Bounds,
    pub reserved: Insets,
}

impl Work {
    pub fn new(full: Bounds) -> Self {
        Self {
            full,
            available: full,
            reserved: Insets::default(),
        }
    }

    pub fn place(&mut self, settings: &Settings, size: Option<Extent>) -> (Extent, Location) {
        let area = if settings.zone == ExclusiveZone::DontCare {
            self.full
        } else {
            self.available
        };
        let placement = settings.geometry(area, size);
        if size.is_some()
            && let ExclusiveZone::Exclusive(zone) = settings.zone
            && let Some(edge) = settings.exclusive()
        {
            // Apply each panel to the remaining area. A negative effective
            // zone cannot undo an earlier panel, nor can a panel consume the
            // last logical pixel needed for an ordinary workspace.
            let take = |margin: i32, room: i32| {
                (i64::from(zone) + i64::from(margin)).clamp(0, i64::from(room - 1)) as i32
            };
            let work = &mut self.available;
            if edge == Anchor::TOP {
                let n = take(settings.top, work.size.h);
                work.loc.y = work.loc.y.saturating_add(n);
                work.size.h -= n;
                self.reserved.top += n as u32;
            } else if edge == Anchor::BOTTOM {
                let n = take(settings.bottom, work.size.h);
                work.size.h -= n;
                self.reserved.bottom += n as u32;
            } else if edge == Anchor::LEFT {
                let n = take(settings.left, work.size.w);
                work.loc.x = work.loc.x.saturating_add(n);
                work.size.w -= n;
                self.reserved.left += n as u32;
            } else {
                let n = take(settings.right, work.size.w);
                work.size.w -= n;
                self.reserved.right += n as u32;
            }
        }
        placement
    }
}

struct Zone {
    insets: Insets,
    size: Extent,
}

impl Zone {
    // Existing insets may reserve the opposite edge. Keep them ahead of
    // layer requests, and never count the same pixels twice.
    fn combine(&self, base: Insets) -> Insets {
        let axis = |length: i32, start: u32, end: u32, first: u32, last: u32| {
            let limit = (length - 1) as u32;
            let leading = start.max(first).min(limit.saturating_sub(end));
            let trailing = end.max(last).min(limit - leading);
            (leading, trailing)
        };
        let (left, right) = axis(
            self.size.w,
            base.left,
            base.right,
            self.insets.left,
            self.insets.right,
        );
        let (top, bottom) = axis(
            self.size.h,
            base.top,
            base.bottom,
            self.insets.top,
            self.insets.bottom,
        );
        Insets {
            left,
            right,
            top,
            bottom,
        }
    }
}

#[derive(Default)]
pub(super) struct Reservations {
    heads: BTreeMap<usize, Zone>,
    saved: BTreeMap<WorkspaceId, Insets>,
}

impl Reservations {
    pub fn set(&mut self, head: usize, insets: Insets, size: Extent) {
        if insets == Insets::default() {
            self.heads.remove(&head);
        } else {
            self.heads.insert(head, Zone { insets, size });
        }
    }

    pub fn clear_heads(&mut self) {
        self.heads.clear();
    }

    // Run after membership, before solving. A newly materialized tail or a
    // migrated preview needs the same work area even if no role committed.
    pub fn apply(&mut self, scene: &mut Scene, heads: impl Iterator<Item = (usize, OutputId)>) {
        if self.heads.is_empty() && self.saved.is_empty() {
            return;
        }
        self.saved.retain(|&workspace, original| {
            if scene.desktop().output(workspace).is_some() {
                return true;
            }
            if let Some(layout) = scene.layout_mut(workspace) {
                layout.reserved = *original;
            }
            false
        });
        for (head, output) in heads {
            let zone = self.heads.get(&head);
            // Borrow only long enough to copy the ID. layout_mut also syncs
            // membership, so avoid it altogether for unchanged reservations.
            for index in 0..scene.desktop().list(output).unwrap().len() {
                let workspace = scene.desktop().list(output).unwrap()[index];
                let old = scene
                    .layout(workspace)
                    .map_or(Insets::default(), |layout| layout.reserved);
                let next = if let Some(zone) = zone {
                    zone.combine(*self.saved.entry(workspace).or_insert(old))
                } else if let Some(base) = self.saved.remove(&workspace) {
                    base
                } else {
                    continue;
                };
                if old != next {
                    scene.layout_mut(workspace).unwrap().reserved = next;
                }
            }
        }
    }
}
