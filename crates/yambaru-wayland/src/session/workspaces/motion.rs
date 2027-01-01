//! A visual is a proposal until the same scanout that carries its input
//! transform is confirmed. Retargeting and damage always start at that receipt.

use std::io;
use std::time::{Duration, Instant};

use yambaru_color::style::{Role, Style};
use yambaru_core::OutputId;
use yambaru_core::control::{Grab, Lifetime, Target, View};
use yambaru_core::geometry::{PixelRect, Rect};
use yambaru_core::motion::{Motion, Sample, Timing};
use yambaru_core::presented::{Commit, Fit};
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

    pub(in crate::session) fn scene_active(&self, id: usize) -> bool {
        self.scene_profile().is_some() && self.picture(id).is_some_and(Picture::active)
    }

    pub(in crate::session) fn scene_deadline(&self, id: usize) -> Option<Instant> {
        if self.scene_manual() || !self.scene_active(id) {
            return None;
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
    pub role: Role,
    pub style: Style,
    pub sample: Sample,
    pub closing: bool,
    motion: Motion,
    commit: Commit,
    direct: bool,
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

    fn active(&self) -> bool {
        self.visuals.iter().any(|v| v.sample.active)
    }

    pub(super) fn track(&mut self, target: Target, slot: Rect) {
        if self.styled {
            self.tracked.push((target, slot));
        }
    }

    pub(super) fn pose(&self, lab: &Workspaces, view: View, profile: SceneProfile) -> Pose {
        let target = view.target;
        let lifetime = lab.scene.control().lifetime(target).expect("mapped view");
        let prior = lab.displayed.get(&target.output).map(|d| &d.picture);
        let direct = lab
            .scene
            .control()
            .grab()
            .is_some_and(|grab| grab.kind() == Grab::Drag && grab.target() == Some(target));
        let timing = profile.timing;
        let motion = if direct || timing == Timing::REDUCED {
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
                .find(|v| v.lifetime == lifetime && !v.closing)
        }) {
            let mut motion = prev.motion;
            if prev.direct {
                motion.settle(prev.sample, view.slot, self.at, timing);
            } else {
                motion.retarget(prev.sample, view.slot, self.at, timing);
            }
            motion
        } else {
            Motion::open(view.slot, self.at, timing)
        };
        Pose {
            motion,
            lifetime,
            direct,
            sample: motion.sample(self.at),
        }
    }

    /// Only a vanished window can leave a picture. Hiding, switching,
    /// scrolling out or transferring an existing placement is not a close.
    pub(super) fn exits(&mut self, lab: &Workspaces, output: OutputId, head: Output) {
        let Some(profile) = lab.profile else {
            return;
        };
        let Some(prior) = lab.displayed.get(&output) else {
            return;
        };
        if profile.timing == Timing::REDUCED {
            return;
        }
        for (index, old) in prior.picture.visuals.iter().enumerate() {
            if lab.members.contains_key(&old.target.placement.window) || old.sample.opacity == 0. {
                continue;
            }
            let mut exit = *old;
            exit.motion.close(old.sample, self.at, profile.timing);
            exit.sample = exit.motion.sample(self.at);
            if !exit.sample.active || exit.sample.opacity == 0. {
                continue;
            }
            let Some(fit) = Fit::rounded(
                exit.commit.geometry,
                exit.sample.slot,
                head.area,
                exit.style.radius.into(),
            ) else {
                continue;
            };
            exit.fit = fit;
            exit.closing = true;
            self.visuals.insert(index.min(self.visuals.len()), exit);
        }
    }

    pub(super) fn software(&mut self, previous: Option<&Self>) -> Vec<projected::Visual> {
        // Newly captured live copies have a separate canvas budget. Bound
        // copies outliving their client even during repeated map/destroy.
        let mut remaining = 32 * 1024 * 1024;
        let mut draws = Vec::with_capacity(self.visuals.len());
        self.visuals.retain(|v| {
            let snapshot = if v.closing {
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
            let a = layer.global(Default::default());
            let b = layer.global(layer.bounds.size.to_f64().to_point());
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
                        && v.closing == w.closing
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
    motion: Motion,
    lifetime: Lifetime,
    direct: bool,
}

impl Pose {
    pub(super) fn visual(self, fit: Fit, commit: Commit, role: Role, style: Style) -> Visual {
        Visual {
            target: self.lifetime.target(),
            lifetime: self.lifetime,
            fit,
            role,
            style,
            sample: self.sample,
            closing: false,
            motion: self.motion,
            commit,
            direct: self.direct,
        }
    }
}
