//! A visual is a proposal until the same scanout that carries its input
//! transform is confirmed. Retargeting and damage always start at that receipt.

mod slide;
mod strip;

use std::io;
use std::rc::Rc;
use std::time::{Duration, Instant};

use yambaru_color::style::{Role, Style};
use yambaru_core::OutputId;
use yambaru_core::control::{Grab, Lifetime, Target, View};
use yambaru_core::geometry::{PixelRect, Rect};
use yambaru_core::motion::{self, Event, Motion, Sample, Timing};
use yambaru_core::navigation::Preview;
use yambaru_core::presented::{Body, Commit, Fit, Sizing};
use yambaru_core::scene::Output;

use super::super::projected::{self, Snapshot};
use super::super::scene::Layer;
use super::{AppearanceRules, Session, State, Workspaces, invalid};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SceneProfile {
    pub timing: Timing,
    pub style: Style,
}

impl SceneProfile {
    /// A permanent zero gain would leave an invisible keyboard and grab owner.
    /// A zero-opacity *sample* instead has a scheduled, non-interactive phase.
    pub fn validate(&self) -> io::Result<()> {
        if self.style.opacity == 0 {
            return Err(invalid("window opacity must be in 1..=255"));
        }
        Ok(())
    }
}

impl Session {
    /// Install a global profile without per-app overrides. This never promotes
    /// an ordinary session to a workspace, or installs a window shader.
    pub fn set_workspace_scene(&mut self, profile: SceneProfile) -> io::Result<()> {
        if self.state.workspaces.is_none() {
            return Err(invalid("not a workspace session"));
        }
        profile.validate()?;
        self.state
            .install_workspace_scene(Some(profile), AppearanceRules::default());
        Ok(())
    }

    /// Choose a manual clock before enabling the scene, then only advance it.
    /// This does not confirm a pending frame, satisfy a configure or bypass
    /// KMS.
    #[cfg(feature = "test-input")]
    pub fn workspace_time(&mut self, at: Duration) -> io::Result<()> {
        if self.native.is_some() || self.state.virtual_display.is_some() {
            return Err(invalid("manual motion requires a fixture display"));
        }
        let lab = self
            .state
            .workspaces
            .as_mut()
            .ok_or_else(|| invalid("not a workspace session"))?;
        if lab.manual.is_none() && lab.profile.is_some() || lab.manual.is_some_and(|prev| at < prev)
        {
            return Err(invalid(
                "workspace clock must start before motion and never rewind",
            ));
        }
        if lab.manual.replace(at) != Some(at)
            && self.gpu.is_some()
            && lab
                .displayed
                .values()
                .any(|receipt| receipt.picture.active())
        {
            self.state.dirty = true;
        }
        Ok(())
    }

    /// Whether the last accepted image still needs another animation sample.
    #[cfg(feature = "test-input")]
    pub fn workspace_scene_active(&self, head: usize) -> Option<bool> {
        Some(self.state.picture(head)?.active())
    }

    /// Half-open, output-local physical damage from the last confirmed scene.
    #[cfg(feature = "test-input")]
    pub fn workspace_damage(&self, head: usize) -> Option<&[PixelRect]> {
        Some(&self.state.picture(head)?.damage)
    }
}

impl State {
    pub(in crate::session) fn install_workspace_scene(
        &mut self,
        profile: Option<SceneProfile>,
        appearance: AppearanceRules,
    ) -> bool {
        let lab = self.workspaces.as_mut().expect("workspace session");
        if lab.appearance != appearance {
            for client in lab.clients.values_mut() {
                client.style = appearance.matched(&client.window);
            }
            lab.appearance = appearance;
        } else if lab.profile == profile {
            return false;
        }
        lab.profile = profile;
        if profile.is_none() {
            lab.canvases.clear();
            for displayed in lab.displayed.values_mut() {
                displayed.picture.snapshots.clear();
            }
        }
        self.dirty = true;
        true
    }

    pub(in crate::session) fn scene_profile(&self) -> Option<SceneProfile> {
        self.workspaces.as_ref()?.profile
    }

    pub(in crate::session) fn scene_time(&self) -> Duration {
        #[cfg(feature = "test-input")]
        if let Some(time) = self.workspaces.as_ref().and_then(|lab| lab.manual) {
            return time;
        }
        self.started.elapsed()
    }

    pub(in crate::session) fn scene_manual(&self) -> bool {
        #[cfg(feature = "test-input")]
        return self
            .workspaces
            .as_ref()
            .is_some_and(|lab| lab.manual.is_some());
        #[cfg(not(feature = "test-input"))]
        false
    }

    fn picture(&self, id: usize) -> Option<&Picture> {
        let lab = self.workspaces.as_ref()?;
        Some(&lab.displayed.get(&lab.heads.get(&id)?.0)?.picture)
    }

    #[cfg(all(test, feature = "test-input"))]
    pub(in crate::session) fn shown_visuals(&self, id: usize) -> &[Visual] {
        self.picture(id).map_or(&[], |picture| &picture.visuals)
    }

    pub(in crate::session) fn shown_motion(&self, id: usize) -> bool {
        self.picture(id).is_some_and(Picture::active)
    }

    pub(in crate::session) fn scene_active(&self, id: usize) -> bool {
        self.scene_profile().is_some() && self.shown_motion(id)
    }

    pub(in crate::session) fn scene_deadline(&self, id: usize) -> Option<Instant> {
        if self.scene_manual() || !self.scene_active(id) {
            return None;
        }
        // KMS already gates Pixman on an idle screen and arms the GPU
        // tick on a confirmed flip. Waiting a full interval from the last
        // sample here spends the next frame's preparation time twice.
        if self.native {
            return Some(self.workspace_barrier_for(id).unwrap_or(self.started));
        }
        let refresh = self
            .heads
            .iter()
            .find(|h| h.id == id)?
            .output
            .current_mode()?
            .refresh;
        let interval = Duration::from_nanos(1_000_000_000_000 / refresh.max(1) as u64);
        let due = self.started + self.picture(id)?.at + interval;
        Some(
            self.workspace_barrier_for(id)
                .map_or(due, |cap| due.max(cap)),
        )
    }

    pub(in crate::session) fn scene_due(&self, id: usize, now: Instant) -> bool {
        self.scene_deadline(id).is_some_and(|due| due <= now)
    }

    pub(in crate::session) fn virtual_deadline(&self, id: usize) -> Option<Instant> {
        if self.scene_manual() {
            return (self.scene_active(id) && self.picture(id)?.at < self.scene_time())
                .then(|| self.workspace_barrier_for(id).unwrap_or(self.started));
        }
        self.scene_deadline(id)
    }
}

#[derive(Clone, Copy)]
pub(in crate::session) struct Visual {
    pub target: Target,
    pub lifetime: Lifetime,
    pub fit: Fit,
    // Clip before any translation of the whole workspace.
    clip: Rect,
    pub role: Role,
    pub style: Style,
    pub sample: Sample,
    // Frozen pixels have neither client feedback nor input authority.
    pub frozen: bool,
    stretch: Option<Stretch>,
    motion: Motion,
    commit: Commit,
    direct: bool,
}

impl Visual {
    fn local_fit(&self) -> Fit {
        if self.fit.slot() == self.sample.slot && self.fit.viewport() == self.clip {
            return self.fit;
        }
        let sizing = self.stretch.map_or(Sizing::Contain, |s| {
            Sizing::Stretch(s.from.blend(s.to, s.progress(self.sample.phase)))
        });
        Fit::posed(
            self.commit.geometry,
            self.sample.slot,
            self.clip,
            self.style.radius.into(),
            sizing,
        )
    }

    fn freeze(&self) -> Self {
        let mut still = *self;
        still.frozen = true;
        still.sample.active = false;
        still
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Stretch {
    from: Body,
    to: Body,
    crop: Rect,
    expansion: bool,
    start: f64,
}

impl Stretch {
    // A revised landing fit consumes only the part of the original curve
    // after the last shown sample. Do not restart the layout clock.
    fn progress(&self, phase: f64) -> f64 {
        if self.start == 0. {
            phase
        } else if phase <= self.start {
            0.
        } else {
            (phase - self.start) / (1. - self.start)
        }
    }
}

// The GPU compares actual sampled surfaces against the confirmed receipt.
// Software has only the window's commit as content evidence.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Invalidation {
    Window,
    Surface,
}

#[derive(Default)]
pub(super) struct Picture {
    pub(super) at: Duration,
    pub(super) visuals: Vec<Visual>,
    pub(super) damage: Vec<PixelRect>,
    pub(super) snapshots: Vec<(Target, Snapshot)>,
    styled: bool,
    slide: Option<slide::Slide>,
    strip: strip::Strip,
    swipe: Vec<slide::Pane>,
    // Only lifetimes actually hidden by fullscreen are restored without an
    // opening animation. Do not hold their textures after coverage completes.
    covered: Option<Rc<[slide::Pane]>>,
    moving_cover: bool,
    // Once the return lands, a late buffer may adjust its aspect ratio
    // but must not lift the tile over floating windows a second time.
    pub(super) returning: Option<Target>,
    transient: Vec<PixelRect>,
    // Passive poses never confer input authority. They supply only the
    // starting position when a direct manipulation settles or rolls back.
    tracked: Vec<(Target, Rect)>,
}

impl Picture {
    pub(super) fn new(at: Duration, styled: bool) -> Self {
        Self {
            at,
            styled,
            ..Self::default()
        }
    }

    pub(super) fn active(&self) -> bool {
        self.has_departures() || self.visuals.iter().any(|v| v.sample.active)
    }

    pub(super) fn same_resizes(&self, shown: &Self) -> bool {
        fn paths(picture: &Picture) -> impl Iterator<Item = (&Lifetime, &Motion, &Stretch)> {
            picture
                .visuals
                .iter()
                .filter_map(|v| Some((&v.lifetime, &v.motion, v.stretch.as_ref()?)))
        }
        paths(self).eq(paths(shown))
    }

    pub(super) fn has_departures(&self) -> bool {
        self.sliding() || self.strip.active()
    }

    pub(super) fn sliding(&self) -> bool {
        self.slide.is_some()
    }

    pub(super) fn track(&mut self, target: Target, slot: Rect) {
        if self.styled {
            self.tracked.push((target, slot));
        }
    }

    pub(super) fn pose(
        &self,
        lab: &Workspaces,
        view: View,
        profile: SceneProfile,
        fullscreen: bool,
    ) -> Pose {
        let target = view.target;
        let lifetime = lab.scene.control().lifetime(target).expect("mapped view");
        let shown = lab.displayed.get(&target.output);
        let prior = shown.map(|d| &d.picture);
        let direct = lab
            .scene
            .control()
            .grab()
            .is_some_and(|grab| grab.kind() == Grab::Drag && grab.target() == Some(target));
        let timing = profile.timing;
        // The first sample of a newly active page is not a window open.
        // Continue sampling changes on that page in its own coordinates.
        let arriving = shown.is_some_and(|d| {
            (d.workspace != target.placement.workspace && d.preview.is_none())
                || matches!(d.preview, Some(Preview::Switch { .. }))
        });
        // Only the old image can grow into fullscreen. Projecting the new
        // layout into the previous tile compresses its contents for a frame
        // or more. This also applies when the reply races a page reversal.
        let ready = fullscreen
            && lab.clients[&lab.members[&target.placement.window]].fullscreen
                == Some(view.slot.size);
        let motion = if direct || ready || timing == Timing::REDUCED {
            Motion::track(view.slot)
        } else if arriving {
            if let Some(saved) = prior.and_then(|p| p.resume(lab, view, lifetime, self.at, timing))
            {
                return saved;
            }
            Motion::track(view.slot)
        } else if let Some(&(_, slot)) =
            prior.and_then(|p| p.tracked.iter().find(|(t, _)| *t == target))
        {
            let mut motion = Motion::track(slot);
            motion.settle(motion.sample(self.at), view.slot, self.at, timing);
            motion
        } else if let Some(prev) = prior.and_then(|p| {
            p.visuals
                .iter()
                .find(|v| v.lifetime == lifetime && !v.frozen)
        }) {
            let mut motion = prev.motion;
            let was_fullscreen = shown.is_some_and(|d| d.targets.fullscreen == Some(target));
            let expansion = fullscreen != was_fullscreen
                || prev
                    .stretch
                    .is_some_and(|s| s.expansion && motion.destination() == view.slot);
            let resizing = !prev.direct && motion.destination().size != view.slot.size;
            if expansion || resizing || prev.stretch.is_some() {
                return Pose::resize(lab, view, prev, self.at, timing, expansion);
            } else if prev.direct {
                motion.settle(prev.sample, view.slot, self.at, timing);
            } else {
                motion.retarget(prev.sample, view.slot, self.at, timing);
            }
            motion
        } else if let Some((mut motion, sample)) = shown.and_then(|d| {
            let (motion, sample) = d.picture.strip.motion(lifetime, d.picture.at)?;
            lab.scene.strip_viewport(target)?;
            let layout = lab.scene.layout(target.placement.workspace)?;
            (d.targets.layout == Some(layout.mode())).then_some((motion, sample))
        }) {
            motion.retarget(sample, view.slot, self.at, timing);
            motion
        } else if prior
            .and_then(|p| p.covered.as_deref())
            .is_some_and(|covered| covered.iter().any(|p| p.member == lifetime))
        {
            Motion::track(view.slot)
        } else {
            Motion::open(view.slot, self.at, timing)
        };
        Pose {
            motion,
            lifetime,
            stretch: None,
            direct,
            sample: motion.sample(self.at),
        }
    }

    /// Keep the previous stack behind an expanding window. Only an actual
    /// unmap starts a close, never leaving a layout or changing pages.
    pub(super) fn retain(
        &mut self,
        lab: &Workspaces,
        output: OutputId,
        fullscreen: Option<Target>,
        area: Rect,
        departing: &mut projected::Departing,
    ) {
        let Some(profile) = lab.profile else {
            return;
        };
        let Some(prior) = lab.displayed.get(&output) else {
            return;
        };
        if profile.timing == Timing::REDUCED {
            return;
        }
        let same =
            prior.preview.is_none() && lab.scene.desktop().active(output) == Some(prior.workspace);
        let covering = fullscreen.is_some_and(|target| {
            self.visuals
                .iter()
                .any(|v| v.target == target && v.sample.event == Event::Expand)
        });
        if let Some(target) = fullscreen {
            self.covered = if same && prior.targets.fullscreen == Some(target) {
                prior.picture.covered.clone()
            } else {
                prior.picture.hidden(lab, target, same)
            };
            self.moving_cover = covering && (self.sliding() || !same || prior.picture.moving_cover);
            if self.moving_cover {
                self.paint_cover(lab, area, departing);
            }
        }
        // Closing the final client can retire its workspace as well. Keep
        // the close when no page motion replaced those displayed pixels.
        if self.sliding() || prior.picture.sliding() {
            return;
        }
        for (index, old) in prior.picture.visuals.iter().enumerate() {
            if old.sample.opacity == 0. {
                continue;
            }
            if lab.members.contains_key(&old.target.placement.window) {
                if same
                    && covering
                    && !self.moving_cover
                    && old.target.placement.workspace == prior.workspace
                    && old.lifetime.still_joined(lab.scene.desktop())
                    && lab.scene.desktop().is_visible(old.target.placement)
                    && !self.visuals.iter().any(|v| v.target == old.target)
                {
                    self.visuals.push(old.freeze());
                }
                continue;
            }
            let mut exit = *old;
            exit.motion.close(old.sample, self.at, profile.timing);
            exit.sample = exit.motion.sample(self.at);
            if !exit.sample.active || exit.sample.opacity == 0. {
                continue;
            }
            exit.frozen = true;
            self.visuals.insert(index.min(self.visuals.len()), exit);
        }
    }

    pub(super) fn software(&mut self, previous: Option<&Self>) -> Vec<projected::Visual> {
        // Newly captured live copies have a separate canvas budget. Bound
        // copies outliving their client even during repeated map/destroy.
        let mut remaining = 32 * 1024 * 1024;
        let mut draws = Vec::with_capacity(self.visuals.len());
        self.visuals.retain(|v| {
            let snapshot = if v.frozen {
                let Some((_, image)) = previous
                    .and_then(|p| p.snapshots.iter().find(|(target, _)| *target == v.target))
                else {
                    return false;
                };
                if image.bytes() > remaining {
                    return false;
                }
                remaining -= image.bytes();
                self.snapshots.push((v.target, image.clone()));
                Some(image.clone())
            } else {
                None
            };
            draws.push(projected::Visual {
                target: v.target,
                fit: v.fit,
                role: v.role,
                style: v.style,
                opacity: v.sample.opacity,
                snapshot,
            });
            true
        });
        draws
    }

    pub(super) fn measure(
        &mut self,
        prior: Option<&Self>,
        head: Output,
        layers: &[Layer],
        invalidation: Invalidation,
    ) {
        if !self.styled {
            return;
        }
        let area = head.area;
        let full = PixelRect {
            left: 0,
            top: 0,
            right: head.scale.edge(area.size.width().into()),
            bottom: head.scale.edge(area.size.height().into()),
        };
        let scale = f64::from(head.scale.units()) / 120.;
        for layer in layers
            .iter()
            .filter(|l| l.projection.is_some_and(|p| p.popup))
        {
            let (a, b) = layer.projection.unwrap().visible_bounds(layer.bounds);
            let x = |point: f64| {
                ((point - f64::from(area.origin.x)) * scale).clamp(0., full.right as f64)
            };
            let y = |point: f64| {
                ((point - f64::from(area.origin.y)) * scale).clamp(0., full.bottom as f64)
            };
            let rect = PixelRect {
                left: x(a.x).floor() as i64,
                top: y(a.y).floor() as i64,
                right: x(b.x).ceil() as i64,
                bottom: y(b.y).ceil() as i64,
            };
            if rect.left < rect.right && rect.top < rect.bottom {
                self.transient.push(rect);
            }
        }
        // Software has only the root commit. A child can change or detach
        // independently, so invalidate both extents there. The GPU compares
        // each sampled child with the one on the confirmed frame instead.
        if invalidation == Invalidation::Window {
            for visual in &self.visuals {
                if layers
                    .iter()
                    .filter(|l| {
                        l.projection
                            .is_some_and(|p| p.target == visual.target && !p.popup)
                    })
                    .nth(1)
                    .is_some()
                    && let Some(bounds) =
                        visual
                            .fit
                            .damage(area, head.scale, Some(visual.style.shadow.into()))
                {
                    self.transient.push(bounds);
                }
            }
        }
        // Even a full repaint must record the landed popups and children:
        // the next partial frame may need to erase them after dismissal.
        if invalidation == Invalidation::Window
            && (self.has_departures() || prior.is_some_and(Self::has_departures))
        {
            self.damage.push(full);
            return;
        }
        let Some(prev) = prior.filter(|p| p.styled) else {
            self.damage.push(full);
            return;
        };
        self.damage.extend_from_slice(&prev.transient);
        self.damage.extend_from_slice(&self.transient);
        for (p, other) in [
            (&prev.visuals, &self.visuals),
            (&self.visuals, &prev.visuals),
        ] {
            for (index, v) in p.iter().enumerate() {
                let changed = !other.get(index).is_some_and(|w| {
                    v.lifetime == w.lifetime
                        && v.style == w.style
                        && (invalidation == Invalidation::Surface || v.commit == w.commit)
                        && v.fit == w.fit
                        && v.role == w.role
                        && v.sample.opacity == w.sample.opacity
                        && v.frozen == w.frozen
                        && !v.sample.active
                        && !w.sample.active
                });
                if changed
                    && let Some(rect) = v.fit.damage(area, head.scale, Some(v.style.shadow.into()))
                    && !self.damage.contains(&rect)
                {
                    self.damage.push(rect);
                }
            }
        }
    }
}

pub(super) struct Pose {
    pub(super) sample: Sample,
    stretch: Option<Stretch>,
    motion: Motion,
    lifetime: Lifetime,
    direct: bool,
}

impl Pose {
    fn goal(lab: &Workspaces, view: View, await_resize: bool) -> (Body, bool) {
        let surface = lab.clients[&lab.members[&view.target.placement.window]]
            .surface()
            .expect("mapped window");
        let geometry = surface.committed().expect("visible commit").geometry;
        let delayed = await_resize && surface.awaiting_size(view.target);
        let to = if delayed || geometry.size == view.slot.size {
            view.slot.into()
        } else {
            // An application can choose a different aspect even after the
            // configure. Animate that new fit instead of snapping on commit.
            Fit::new(geometry, view.slot, view.slot)
                .map_or_else(|| view.slot.into(), |fit| fit.body())
        };
        (to, delayed)
    }

    // Fit and maximize can deliver a wide buffer before the first frame.
    // Move its edges from the last painted body, not a new aspect fit in
    // the old slot, which would also shrink the unchanged axis.
    fn resize(
        lab: &Workspaces,
        view: View,
        prev: &Visual,
        at: Duration,
        timing: Timing,
        expansion: bool,
    ) -> Self {
        let mut motion = prev.motion;
        if !expansion {
            motion.retarget(prev.sample, view.slot, at, timing);
        }
        let mut sample = motion.sample(at);
        // A move can interrupt a resize while the original configure is
        // unanswered. Its destination still has the client's real insets.
        let resizing = expansion || sample.event == Event::Resize;
        let (to, delayed) = Self::goal(lab, view, resizing && timing.resize_ms() > 0);
        let mut stretch = prev.stretch.filter(|s| {
            prev.motion.destination() == view.slot && s.expansion == expansion && s.to == to
        });
        if expansion && stretch.is_none() {
            motion = Motion::expand(prev.sample, view.slot, at, timing);
            sample = motion.sample(at);
        }
        if timing.resize_ms() == 0 || !(sample.active || expansion && delayed) {
            motion = Motion::track(view.slot);
            sample = motion.sample(at);
            stretch = None;
        } else if stretch.is_none() {
            let local = prev.local_fit();
            stretch = Some(Stretch {
                from: local.body(),
                to,
                crop: local.viewport(),
                expansion,
                start: if motion == prev.motion {
                    prev.sample.phase
                } else {
                    0.
                },
            });
        }
        Self {
            motion,
            sample,
            stretch,
            lifetime: prev.lifetime,
            direct: false,
        }
    }

    pub(super) fn projection(&self, view: View, area: Rect) -> (Rect, Sizing) {
        let clip = if view.slot.intersection(area) == Some(view.clip) {
            area
        } else {
            view.clip
        };
        if let Some(stretch) = self.stretch {
            let phase = stretch.progress(self.sample.phase);
            (
                motion::blend(stretch.crop, clip, phase),
                Sizing::Stretch(stretch.from.blend(stretch.to, phase)),
            )
        } else {
            (
                if self.sample.active { area } else { clip },
                Sizing::Contain,
            )
        }
    }

    pub(super) fn visual(
        self,
        fit: Fit,
        clip: Rect,
        commit: Commit,
        role: Role,
        style: Style,
    ) -> Visual {
        Visual {
            target: self.lifetime.target(),
            lifetime: self.lifetime,
            fit,
            clip,
            role,
            style,
            sample: self.sample,
            frozen: false,
            stretch: self.stretch,
            motion: self.motion,
            commit,
            direct: self.direct,
        }
    }
}
