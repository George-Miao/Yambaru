//! Keep the two sides of a switch on the same integer seam. A receipt owns
//! page-local geometry but never retains client buffers. A failed flip cannot
//! advance the seam, the source of a reversal or the start of a swipe.

use std::rc::Rc;
use std::time::Duration;

use yambaru_color::style::Role;
use yambaru_core::control::{Lifetime, Target, View};
use yambaru_core::geometry::{Point, Rect};
use yambaru_core::layout::{Expansion, Mode};
use yambaru_core::motion::{Event, Motion, Sample, Timing, WorkspaceTiming};
use yambaru_core::navigation::{Axis, Preview};
use yambaru_core::presented::{Body, Fit, Sizing};
use yambaru_core::{OutputId, WorkspaceId};

use super::super::{Displayed, State, Workspaces};
use super::{Picture, Pose, Stretch};
use crate::session::projected::{Departing, Projection, Visual};
use crate::session::scene::Layer;

/// A placement before translation. A lifetime guards against the client
/// leaving and rejoining a hidden page between two frames.
#[derive(Clone)]
pub(super) struct Pane {
    pub(super) member: Lifetime,
    pub(super) sample: Sample,
    clip: Rect,
    body: Body,
    role: Role,
}

#[derive(Clone)]
struct Page {
    id: WorkspaceId,
    from: i64,
    panes: Rc<[Pane]>,
}

#[derive(Clone)]
pub(super) struct Slide {
    area: Rect,
    axis: Axis,
    start: Duration,
    timing: WorkspaceTiming,
    gesture: bool,
    from: i64,
    offset: i64,
    // At most two departing pages if a third shortcut interrupts a switch.
    pages: Rc<[Page]>,
}

impl From<&super::Visual> for Pane {
    fn from(v: &super::Visual) -> Self {
        Self {
            member: v.lifetime,
            sample: v.sample,
            clip: v.clip,
            body: v.local_fit().body(),
            role: v.role,
        }
    }
}

fn extent(axis: Axis, area: Rect) -> i64 {
    match axis {
        Axis::Horizontal => area.size.width(),
        Axis::Vertical => area.size.height(),
    }
    .into()
}

fn displacement(axis: Axis, offset: i64) -> Option<Point> {
    let offset = offset.try_into().ok()?;
    Some(match axis {
        Axis::Horizontal => Point { x: offset, y: 0 },
        Axis::Vertical => Point { x: 0, y: offset },
    })
}

fn shift(mut rect: Rect, by: Point) -> Option<Rect> {
    rect.origin.x = rect.origin.x.checked_add(by.x)?;
    rect.origin.y = rect.origin.y.checked_add(by.y)?;
    Some(rect)
}

impl Slide {
    fn sample(&self, at: Duration, area: Rect, timing: Timing) -> Option<Self> {
        let elapsed = at.saturating_sub(self.start);
        if self.area != area || timing.workspace(self.gesture).disabled() {
            return None;
        }
        let phase = self.timing.phase(elapsed);
        let offset = (self.from as f64 * (1. - phase)).round() as i64;
        (offset != 0).then(|| Self {
            offset,
            ..self.clone()
        })
    }

    fn position(&self, page: &Page) -> i64 {
        page.from + self.offset - self.from
    }

    fn next(
        lab: &Workspaces,
        output: OutputId,
        area: Rect,
        target: WorkspaceId,
        at: Duration,
        timing: Timing,
    ) -> Option<Self> {
        let shown = lab.displayed.get(&output)?;
        if shown.workspace == target && shown.preview.is_none() {
            return shown.picture.slide.as_ref()?.sample(at, area, timing);
        }
        let gesture = shown.preview.is_some();
        let timing = timing.workspace(gesture);
        if timing.disabled() || shown.targets.is_passive() {
            return None;
        }
        let (axis, from, pages) =
            Self::stack(shown, area, target, lab.scene.desktop().list(output)?)?;
        (from != 0).then_some(Self {
            area,
            axis,
            start: at,
            timing,
            gesture,
            from,
            offset: from,
            pages,
        })
    }

    fn stack(
        shown: &Displayed,
        area: Rect,
        target: WorkspaceId,
        order: &[WorkspaceId],
    ) -> Option<(Axis, i64, Rc<[Page]>)> {
        let mut pages = Vec::with_capacity(2);
        let mut returning = None;
        let axis = match shown.preview {
            Some(Preview::Switch {
                origin,
                destination,
                delta,
                axis,
                ..
            }) => {
                // The final gesture update may arrive and release before it
                // flips. Even if it selects a third workspace, the two pages
                // actually on screen are the starting stack for that move.
                let distance = extent(axis, area);
                let delta = i64::from(delta).clamp(-distance, distance);
                let next = delta - delta.signum() * distance;
                for (id, from) in [(origin, delta), (destination, next)] {
                    if delta == 0 && id == destination {
                        continue;
                    }
                    if id == target {
                        returning = Some(from);
                    } else if from.abs() < distance {
                        let panes = shown
                            .picture
                            .swipe
                            .iter()
                            .filter(|p| p.member.target().placement.workspace == id)
                            .cloned()
                            .collect();
                        pages.push(Page { id, from, panes });
                    }
                }
                axis
            }
            Some(_) => return None,
            None => {
                let prior = shown.picture.slide.as_ref().filter(|s| s.area == area);
                let axis = prior.map_or_else(
                    || {
                        if shown.targets.layout == Some(Mode::Vertical) {
                            Axis::Horizontal
                        } else {
                            Axis::Vertical
                        }
                    },
                    |s| s.axis,
                );
                let distance = extent(axis, area);
                let offset = prior.map_or(0, |s| s.offset);
                if offset.abs() < distance {
                    pages.push(Page {
                        id: shown.workspace,
                        from: offset,
                        panes: shown.picture.visible_panes().collect(),
                    });
                }
                if let Some(slide) = prior {
                    for page in slide.pages.iter() {
                        let from = slide.position(page);
                        if from.abs() >= distance {
                            continue;
                        }
                        if page.id == target {
                            returning = Some(from);
                        } else {
                            pages.push(Page {
                                from,
                                ..page.clone()
                            });
                        }
                    }
                }
                axis
            }
        };
        let index = |id| order.iter().position(|&p| p == id);
        let forward = index(target)? > index(shown.workspace)?;
        let distance = extent(axis, area);
        // A reversal uses the displayed position. A third page joins beyond
        // the furthest visible edge in the direction of travel.
        let from = returning.unwrap_or_else(|| {
            let sign = if forward { 1 } else { -1 };
            sign * (pages.iter().map(|p| sign * p.from).max().unwrap_or(0) + distance)
        });
        Some((axis, from, pages.into()))
    }
}

impl Picture {
    /// Displacement is relative to the latest confirmed page, not a queued
    /// sample. The gesture owner fixes this origin for the entire sequence.
    pub(in crate::session::workspaces) fn interrupted_slide(
        &self,
    ) -> Option<(Axis, WorkspaceId, i32)> {
        let slide = self.slide.as_ref()?;
        let distance = extent(slide.axis, slide.area);
        if slide.offset.abs() >= distance {
            return None;
        }
        let other = slide
            .pages
            .iter()
            .find(|p| slide.position(p).abs() < distance)?;
        Some((slide.axis, other.id, slide.offset as i32))
    }

    fn visible_panes(&self) -> impl Iterator<Item = Pane> + '_ {
        self.visuals
            .iter()
            .filter(|v| v.sample.event != Event::Close && v.sample.opacity > 0.)
            .map(Pane::from)
            .chain(self.strip.panes().cloned())
            .chain(self.backdrop().iter().cloned())
    }

    pub(super) fn saved_panes(&self, workspace: WorkspaceId) -> &[Pane] {
        self.slide
            .as_ref()
            .and_then(|s| s.pages.iter().find(|page| page.id == workspace))
            .map_or(&self.swipe, |page| &page.panes)
    }

    // A reversal or a swipe release is also the first active frame of a
    // page. Its layout and client geometry may have changed off screen.
    pub(super) fn resume(
        &self,
        lab: &Workspaces,
        view: View,
        lifetime: Lifetime,
        at: Duration,
        timing: Timing,
    ) -> Option<Pose> {
        let saved = self
            .saved_panes(view.target.placement.workspace)
            .iter()
            .find(|p| p.member == lifetime)?;
        // A partially scrolled page can return while its trailing tile is
        // still exposed. Keep both sides on the move clock, not resize_ms.
        if saved.sample.slot != view.slot
            && saved.sample.slot.size == view.slot.size
            && lab.scene.strip_viewport(view.target).is_some()
        {
            let mut motion = Motion::track(saved.sample.slot);
            motion.retarget(saved.sample, view.slot, at, timing);
            return Some(Pose {
                motion,
                lifetime,
                direct: false,
                sample: motion.sample(at),
                stretch: None,
            });
        }
        let (to, _) = Pose::goal(lab, view, timing.resize_ms() > 0);
        if timing.resize_ms() == 0
            || (saved.sample.slot == view.slot && saved.body == to && saved.sample.opacity == 1.)
        {
            return None;
        }
        let motion = Motion::expand(saved.sample, view.slot, at, timing);
        Some(Pose {
            motion,
            lifetime,
            direct: false,
            sample: motion.sample(at),
            stretch: Some(Stretch {
                from: saved.body,
                to,
                crop: saved.clip,
                expansion: true,
                start: 0.,
            }),
        })
    }

    pub(super) fn hidden(
        &self,
        lab: &Workspaces,
        target: Target,
        same_page: bool,
    ) -> Option<Rc<[Pane]>> {
        let covered = |p: &Pane| {
            let other = p.member.target();
            other != target
                && other.placement.workspace == target.placement.workspace
                && lab.scene.control().view(other).is_none()
        };
        let panes: Vec<_> = if same_page {
            self.visible_panes().filter(covered).collect()
        } else {
            self.saved_panes(target.placement.workspace)
                .iter()
                .filter(|p| covered(p))
                .cloned()
                .collect()
        };
        (!panes.is_empty()).then(|| panes.into())
    }

    fn backdrop(&self) -> &[Pane] {
        if self.moving_cover {
            self.covered.as_deref().unwrap_or_default()
        } else {
            &[]
        }
    }

    pub(super) fn page_offset(&self) -> Point {
        self.slide.as_ref().map_or(Point { x: 0, y: 0 }, |s| {
            displacement(s.axis, s.offset).unwrap()
        })
    }

    // Frozen copies only contain the previously exposed crop. While a
    // workspace is moving, reveal the rest of each eligible neighbor from
    // its live tree, without adding layers to input, capture or feedback.
    pub(super) fn paint_cover(&self, lab: &Workspaces, area: Rect, departing: &mut Departing) {
        let by = self.page_offset();
        for pane in self.backdrop() {
            pane.collect(lab, area, by, departing);
        }
    }

    pub(in crate::session::workspaces) fn remember_swipe(
        &mut self,
        lab: &Workspaces,
        layers: &[Layer],
    ) {
        for group in
            layers.chunk_by(|a, b| a.projection.map(|p| p.target) == b.projection.map(|p| p.target))
        {
            let p = group[0].projection.expect("passive workspace layer");
            if let Some(member) = Lifetime::eligible(lab.scene.desktop(), p.target) {
                self.swipe.push(Pane {
                    member,
                    sample: Motion::track(p.fit.slot()).sample(Duration::ZERO),
                    clip: p.fit.viewport(),
                    body: p.fit.body(),
                    role: Role::Preview,
                });
            }
        }
    }

    pub(in crate::session::workspaces) fn switch(
        &mut self,
        lab: &Workspaces,
        output: OutputId,
        area: Rect,
        target: WorkspaceId,
        timing: Timing,
        departing: &mut Departing,
    ) {
        let Some(slide) = Slide::next(lab, output, area, target, self.at, timing) else {
            return;
        };
        for page in slide.pages.iter() {
            let offset = slide.position(page);
            if offset.abs() >= extent(slide.axis, area) {
                continue;
            }
            let by = displacement(slide.axis, offset).unwrap();
            for pane in page.panes.iter() {
                pane.collect(lab, area, by, departing);
            }
        }
        self.slide = Some(slide);
    }

    // The installed fit has already lost the off-screen portion of its
    // viewport. A reusable page needs the stationary area, displacement
    // and original pane clip, not the visible sliver of this frame.
    pub(in crate::session::workspaces) fn page_layout(
        &self,
        target: Target,
    ) -> Option<(Rect, Point, Rect)> {
        let slide = self.slide.as_ref()?;
        if let Some(v) = self.visuals.iter().find(|v| v.target == target) {
            return (!v.frozen && !v.sample.active)
                .then(|| (slide.area, self.page_offset(), v.clip));
        }
        let page = slide
            .pages
            .iter()
            .find(|page| page.id == target.placement.workspace)?;
        let pane = page.panes.iter().find(|p| p.member.target() == target)?;
        let by = displacement(slide.axis, slide.position(page))?;
        Some((slide.area, by, pane.clip))
    }

    pub(in crate::session::workspaces) fn page(&self) -> Option<Rect> {
        let slide = self.slide.as_ref()?;
        let by = displacement(slide.axis, slide.offset)?;
        shift(slide.area, by)?.intersection(slide.area)
    }

    pub(in crate::session::workspaces) fn place(
        &self,
        slot: Rect,
        clip: Rect,
        sizing: Sizing,
    ) -> Option<(Rect, Rect, Sizing)> {
        let Some(slide) = &self.slide else {
            return Some((slot, clip, sizing));
        };
        let by = displacement(slide.axis, slide.offset)?;
        let sizing = match sizing {
            Sizing::Contain => Sizing::Contain,
            Sizing::Stretch(body) => Sizing::Stretch(body.translated(by)),
        };
        Some((
            shift(slot, by)?,
            shift(clip, by)?.intersection(slide.area)?,
            sizing,
        ))
    }

    pub(in crate::session::workspaces) fn departing_sample(
        &self,
        target: Target,
    ) -> Option<Sample> {
        if let Some(pane) = self
            .strip
            .panes()
            .chain(self.backdrop())
            .find(|p| p.member.target() == target)
        {
            return Some(pane.sample);
        }
        let slide = self.slide.as_ref()?;
        if slide.gesture {
            return None;
        }
        let page = slide
            .pages
            .iter()
            .find(|p| p.id == target.placement.workspace)?;
        page.panes
            .iter()
            .find(|p| p.member.target() == target)
            .map(|p| p.sample)
    }
}

impl Pane {
    pub(super) fn scroll(
        lab: &Workspaces,
        member: Lifetime,
        sample: Sample,
        area: Rect,
        role: Role,
    ) -> Option<Self> {
        let window = member.target().placement.window;
        let client = lab.clients.get(lab.members.get(&window)?)?;
        let geometry = client.surface()?.committed()?.geometry;
        let body = Fit::new(geometry, sample.slot, sample.slot)?.body();
        Some(Self {
            member,
            sample,
            clip: area,
            body,
            role,
        })
    }

    pub(super) fn collect(
        &self,
        lab: &Workspaces,
        area: Rect,
        by: Point,
        departing: &mut Departing,
    ) -> Option<()> {
        let target = self.member.target();
        if Lifetime::eligible(lab.scene.desktop(), target)? != self.member {
            return None;
        }
        let client = lab
            .clients
            .get(lab.members.get(&target.placement.window)?)?;
        let geometry = client.surface()?.committed()?.geometry;
        // A departing page samples live client trees. A reply that arrived
        // after departure must have the same fit as a newly active page,
        // translated and cropped by the slide, without acquiring input.
        let fullscreen = lab
            .scene
            .layout(target.placement.workspace)?
            .active_expansion()
            == Some((target.placement.window, Expansion::Fullscreen))
            && client.fullscreen == Some(area.size);
        let (slot, clip, sizing) = if fullscreen {
            (area, area, Sizing::Contain)
        } else {
            (
                self.sample.slot,
                self.clip,
                Sizing::Stretch(self.body.translated(by)),
            )
        };
        let slot = shift(slot, by)?;
        let clip = shift(clip, by)?.intersection(area)?;
        let style = client.style.or(lab.profile.map(|p| p.style))?;
        let fit = Fit::posed(geometry, slot, clip, style.radius.into(), sizing);
        let [l, t, r, b] = fit.clip();
        if l >= r || t >= b {
            return None;
        }
        let origin = geometry.origin;
        State::collect_window(
            &mut departing.layers,
            &client.window,
            (origin.x, origin.y).into(),
            Some(Projection {
                target,
                fit,
                style: Some(style),
                page: None,
                popup: false,
            }),
            false,
        );
        departing.visuals.push(Visual {
            target,
            fit,
            role: self.role,
            style,
            opacity: self.sample.opacity,
            snapshot: None,
        });
        Some(())
    }
}
