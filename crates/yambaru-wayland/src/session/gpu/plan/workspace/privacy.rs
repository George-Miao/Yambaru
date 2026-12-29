//! Export rerenders only confirmed, compositor-owned samples. Eligibility
//! must hold both when the pixels were displayed and at the new request.
//! A terminal copy has no live owner, even if its old app id was public.

use std::io;
use std::time::{Duration, Instant};

use smithay::input::pointer::CursorImageStatus;
use smithay::wayland::compositor::get_parent;
use wayland_server::Resource;
use wayland_server::protocol::wl_surface::WlSurface;
use yambaru_core::control::Lifetime;

use super::{
    Content, Destination, Error, Frame, Head, Pass, Receipt, State, Target, Texture, Workspace,
};
use crate::session::cast;
use crate::session::gpu::membership::Members;

// Only identities cross the asynchronous readback fence. A subsequent flip
// may advance an animation, but must not authorize a replacement window.
pub(in crate::session::gpu) struct Evidence {
    pub presented: Duration,
    owners: Vec<Owner>,
}

#[derive(PartialEq)]
struct Owner {
    generation: u64,
    window: Option<Lifetime>,
}

fn visible_cursor(state: &State, surface: &WlSurface) -> bool {
    let CursorImageStatus::Surface(root) = state.visible_cursor() else {
        return false;
    };
    if root == surface {
        return true;
    }
    let mut next = get_parent(surface);
    while let Some(parent) = next {
        if &parent == root {
            return true;
        }
        next = get_parent(&parent);
    }
    false
}

impl Owner {
    fn permitted(
        state: &State,
        members: &Members,
        id: usize,
        generation: u64,
        overlay: bool,
        portal: bool,
    ) -> Option<Self> {
        let surface = members.surface(generation).filter(|s| s.is_alive())?;
        let window = if overlay {
            if state.private_overlay(surface) || portal && !visible_cursor(state, surface) {
                return None;
            }
            None
        } else {
            let layer = state.layers.iter().find(|layer| {
                layer.output == Some(id) && layer.surface == *surface && layer.current(state)
            })?;
            if state.private_window(&layer.window)
                || portal
                    && (layer.projection.is_none_or(|p| p.popup)
                        || state.transient_window(&layer.window))
            {
                return None;
            }
            Some(layer.lifetime?)
        };
        Some(Self { generation, window })
    }
}

impl Evidence {
    pub fn current(&self, head: &Head, state: &State, ticket: &cast::Ticket) -> bool {
        head.cast_source(state, ticket).is_some()
            && self.owners.iter().all(|owner| {
                Owner::permitted(
                    state,
                    &head.members,
                    head.id,
                    owner.generation,
                    owner.window.is_none(),
                    true,
                )
                .as_ref()
                    == Some(owner)
            })
    }
}

impl Receipt {
    fn mask(
        &self,
        state: &State,
        head: &Head,
        mut capture: Option<(&mut Evidence, &cast::Ticket)>,
    ) -> Vec<bool> {
        let mut denied = Vec::with_capacity(self.scene.samples.len());
        for (index, (commit, _)) in self.scene.image.surfaces.iter().enumerate() {
            let sample = &self.scene.samples[index];
            let omit = capture.as_ref().is_some_and(|(_, ticket)| {
                sample.transient
                    || (index < self.cursor && (self.passive || index >= self.scene.overlays))
                    || (index >= self.cursor && !ticket.cursor())
            });
            let owner = if sample.private || omit {
                None
            } else {
                Owner::permitted(
                    state,
                    &head.members,
                    head.id,
                    commit.generation,
                    index >= self.foreground,
                    capture.is_some(),
                )
                .filter(|owner| {
                    capture.as_ref().is_none_or(|(_, ticket)| {
                        owner.window.is_none_or(|window| ticket.includes(window))
                    })
                })
            };
            denied.push(owner.is_none());
            if let Some((evidence, _)) = &mut capture
                && let Some(owner) = owner
            {
                evidence.owners.push(owner);
            }
        }
        for window in &self.windows {
            let group = &mut denied[window.first..window.first + window.count];
            if group.contains(&true) {
                group.fill(true);
            }
        }
        denied
    }
}

impl Head {
    pub(in super::super) fn capture_workspace(
        &self,
        state: &mut State,
        destination: Destination,
        target: Target,
        deadline: Instant,
        cursor: &Texture,
    ) -> Result<Frame, Error> {
        let pass = Pass {
            target,
            deadline,
            cursor,
            destination,
        };
        let shown = self
            .workspace
            .as_ref()
            .unwrap()
            .shown
            .as_ref()
            .filter(|receipt| receipt.current)
            .ok_or_else(|| Error::Io(io::ErrorKind::Interrupted.into()))?;
        let denied = shown.mask(state, self, None);
        // Never reuse display history or the display-only HUD. Denied roles
        // bind only an innocuous 1x1 texture, including for backdrop hooks.
        shown.render(
            state.buffers.renderer(),
            pass,
            None,
            Content::Capture(&denied),
        )
    }

    fn cast_source(&self, state: &State, ticket: &cast::Ticket) -> Option<(&Workspace, &Receipt)> {
        let workspace = self.workspace.as_ref()?;
        let shown = workspace.shown.as_ref().filter(|shown| shown.current)?;
        if ticket.local() {
            return (!shown.passive && shown.indicator.is_none()).then_some((workspace, shown));
        }
        let grant = state.cast_frame(self.id)?;
        (shown.indicator.as_ref()?.0 == grant).then_some((workspace, shown))
    }

    pub(in crate::session::gpu) fn capture_cast(
        &self,
        state: &mut State,
        target: Target,
        deadline: Instant,
        cursor: &Texture,
        ticket: &cast::Ticket,
    ) -> Result<(Frame, Evidence), Error> {
        let (workspace, shown) = self.cast_source(state, ticket).ok_or(Error::Busy)?;
        // Recompose the confirmed samples into an independent SDR target.
        // The display's XR30 buffer is never a source for an 8-bit readback.
        if target.generation != self.generation {
            return Err(Error::StaleCommit);
        }
        let mut evidence = Evidence {
            presented: workspace.presented,
            owners: Vec::new(),
        };
        let denied = shown.mask(state, self, Some((&mut evidence, ticket)));
        let pass = Pass {
            target,
            deadline,
            cursor,
            destination: Destination::capture(self.destination.white())
                .expect("validated output white"),
        };
        let frame = shown.render(
            state.buffers.renderer(),
            pass,
            None,
            Content::Cast(&denied, ticket.cursor()),
        )?;
        Ok((frame, evidence))
    }
}
