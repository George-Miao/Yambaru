//! Check the same sampled stack used by the renderer. Eligibility is not
//! implied by a window's requested fullscreen state or buffer dimensions.

use std::time::{Duration, Instant};

use wayland_server::Resource;
use yambaru_color::Color as SourceColor;
use yambaru_render::lease::Commit;
use yambaru_render::{Draw, Error, Format, Plan, Target, Transform, WindowScene};

use super::super::SampleKind;
use super::{Head, Receipt, Resolve, State, Workspace};
use crate::DirectReason;
use crate::session::scene::Queued;

#[derive(Default)]
pub(super) enum Handoff {
    #[default]
    Idle,
    Requested,
    Submitted(Resolve),
}

impl Workspace {
    pub(in crate::session::gpu) fn request_copy(&mut self, still: bool) {
        if !self.copy_submitted() {
            self.handoff = if still
                && self.pending.is_none()
                && self.shown.as_ref().is_some_and(|s| s.current && s.direct)
            {
                Handoff::Requested
            } else {
                Handoff::Idle
            };
        }
    }

    pub(in crate::session::gpu) fn copy_requested(&self) -> bool {
        matches!(self.handoff, Handoff::Requested)
    }

    fn copy_submitted(&self) -> bool {
        matches!(self.handoff, Handoff::Submitted(_))
    }

    pub(in crate::session::gpu) fn confirm_copy(&mut self, at: Duration) -> bool {
        let Handoff::Submitted(resolve) = std::mem::take(&mut self.handoff) else {
            return false;
        };
        let shown = self.shown.as_mut().unwrap();
        shown.direct = false;
        shown.resolve = resolve;
        self.presented = at;
        true
    }

    // A queued composition already supplies the required replacement, but
    // a read must wait for it to be shown before trusting its receipt.
    pub(in crate::session::gpu) fn needs_composition(&self) -> bool {
        !self.copy_submitted()
            && self
                .pending
                .as_ref()
                .or(self.shown.as_ref())
                .is_some_and(|item| item.direct)
    }

    pub(in crate::session::gpu) fn primary_in_use(&self) -> bool {
        self.shown
            .iter()
            .chain(&self.pending)
            .any(|item| item.direct)
    }
}

impl Head {
    // A new commit or pending resize does not revoke the confirmed pixels.
    // Withdrawal of the surface that supplied those pixels does.
    pub(in crate::session::gpu) fn source_mapped(&self, state: &State) -> bool {
        let Some(shown) = self
            .workspace
            .as_ref()
            .and_then(|scene| scene.shown.as_ref())
            .filter(|s| s.current && s.direct)
        else {
            return false;
        };
        let source = shown.scene.image.surfaces[0].0;
        self.members
            .surface(source.generation)
            .is_some_and(|surface| {
                surface.is_alive()
                    && crate::session::buffer::mapped(surface)
                    && state.layers.iter().any(|layer| {
                        layer.output == Some(self.id)
                            && layer.surface == *surface
                            && layer.current(state)
                            && !state.private_window(&layer.window)
                    })
            })
    }

    pub(in crate::session::gpu) fn stale_copy(&self, state: &State) -> bool {
        self.workspace
            .as_ref()
            .is_some_and(|scene| scene.copy_submitted())
            && !self.source_mapped(state)
    }

    // Return to a rendered buffer without sampling a new app commit,
    // consuming callbacks or admitting a layout still awaiting configure.
    pub(in crate::session::gpu) fn copy_shown(
        &mut self,
        state: &mut State,
        target: Target,
        deadline: Instant,
    ) -> Result<(), Error> {
        let workspace = self.workspace.as_mut().unwrap();
        let shown = workspace.shown.as_ref().unwrap();
        let start = Instant::now();
        // The primary proved a single native-size sRGB image at the identity
        // view. Freeze that image, but resolve it for the current SDR display.
        let texture = &shown.scene.samples[0].texture;
        let calibration = self.calibration.as_ref();
        let resolve = Resolve::new(self.destination, calibration);
        let renderer = state.buffers.renderer();
        let frame = if resolve.unadjusted() {
            renderer.copy_xrgb(target, deadline, texture, Default::default())?
        } else {
            let plan = Plan {
                target,
                deadline,
                size: texture.size(),
                draws: &[Draw::new(texture, [0; 2])],
                cursor: None,
                readback: false,
            };
            let scene = WindowScene {
                calibration,
                ..Default::default()
            };
            renderer.windows(plan, self.destination, 0, scene)?
        };
        #[cfg(feature = "test-input")]
        self.trace.started(start);
        self.queue.submit(frame, Vec::new())?;
        self.next = start + self.refresh;
        workspace.handoff = Handoff::Submitted(resolve);
        let lock = state.lock_frame(self.id);
        let queued = &mut state.head(self.id).queued;
        queued.lock = Some(lock);
        queued.rendering = Some(target);
        Ok(())
    }
}

impl Receipt {
    pub(super) fn xrgb_source(&self, queued: &Queued) -> Result<Commit, DirectReason> {
        use DirectReason::*;
        let plan = queued.workspace.as_ref().unwrap();
        if self.passive || !plan.fullscreen() || queued.withdrawn {
            return Err(NotFullscreen);
        }
        if self.indicator.is_some() || self.picker.is_some() {
            return Err(Capture);
        }
        if self.scene.image.cross.is_some() || self.cursor != self.scene.samples.len() {
            return Err(Cursor);
        }
        if !queued.shell.is_empty()
            || self.scene.samples.len() != 1
            || queued.layers.len() != 1
            || self.foreground != 1
            || self.dialog
            || self.hud.is_some()
            || !self.fills.is_empty()
        {
            return Err(Layers);
        }
        let sample = &self.scene.samples[0];
        if sample.kind != SampleKind::Live {
            return Err(Layers);
        }
        if !self.resolve.unadjusted() || sample.color != SourceColor::SRGB {
            return Err(Color);
        }
        if sample.format != Format::Xrgb8888 {
            return Err(Layout);
        }
        let (commit, rect) = self.scene.image.surfaces[0];
        let size = [rect.size.w as u32, rect.size.h as u32];
        let bounds = [0., 0., rect.size.w as f32, rect.size.h as f32];
        if rect != self.scene.clip
            || self.scene.scale != 1.
            || sample.source != bounds
            || sample.transform != Transform::Normal
            || sample.texture.size() != size
        {
            return Err(Geometry);
        }
        if self.clock.is_some()
            || self
                .windows
                .iter()
                .any(|window| !window.direct() || window.bounds != bounds)
        {
            return Err(Effects);
        }
        Ok(commit)
    }
}
