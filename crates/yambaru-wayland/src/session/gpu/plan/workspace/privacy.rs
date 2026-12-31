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

use super::super::coverage::Stack;
use super::{
    Content, Destination, Error, Frame, Head, Pass, Receipt, State, Target, Texture, Workspace,
};
use crate::session::gpu::membership::Members;
use crate::session::gpu::privacy::{Node, Sources};
use crate::session::{cast, shell};

enum Request<'a> {
    File(&'a mut Sources),
    Cast(&'a mut Evidence, &'a cast::Ticket),
}

// Only identities cross the asynchronous readback fence. A subsequent flip
// may advance an animation, but must not authorize a replacement window.
pub(in crate::session::gpu) struct Evidence {
    pub presented: Duration,
    owners: Vec<Owner>,
}

#[derive(PartialEq)]
struct Owner {
    generation: u64,
    window: Option<(Lifetime, u64)>,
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
    fn permitted<'a>(
        state: &State,
        members: &'a Members,
        id: usize,
        generation: u64,
        overlay: bool,
        portal: bool,
    ) -> Option<(Self, &'a [Node])> {
        let (window, path) = if overlay {
            let (path, surface) = members.overlay(generation)?;
            if state.private_overlay(&surface) || portal && !visible_cursor(state, &surface) {
                return None;
            }
            (None, path)
        } else {
            let surface = members.surface(generation).filter(|s| s.is_alive())?;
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
            (Some((layer.lifetime?, shell::key(&layer.window))), &[][..])
        };
        Some((Self { generation, window }, path))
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
                .is_some_and(|(current, _)| &current == owner)
            })
    }
}

impl Receipt {
    fn mask(&self, state: &State, head: &Head, mut request: Request<'_>) -> Vec<bool> {
        let mut denied = Vec::with_capacity(self.scene.samples.len());
        let mut public = Vec::with_capacity(self.scene.samples.len());
        let ticket = match &request {
            Request::File(_) => None,
            Request::Cast(_, ticket) => Some(*ticket),
        };
        for (index, (commit, _)) in self.scene.image.surfaces.iter().enumerate() {
            let sample = &self.scene.samples[index];
            let omit = ticket.is_some_and(|ticket| {
                sample.transient
                    || (index < self.cursor && index >= self.cast_limit())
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
                    ticket.is_some(),
                )
                .filter(|(owner, _)| {
                    ticket.is_none_or(|ticket| {
                        owner
                            .window
                            .is_none_or(|(window, _)| ticket.includes(window))
                    })
                })
            };
            denied.push(owner.is_none());
            public.push(owner);
        }
        for window in &self.windows {
            let group = &mut denied[window.first..window.first + window.count];
            if group.contains(&true) {
                group.fill(true);
            }
        }
        let stack = if let Some(ticket) = ticket {
            Stack::Shared {
                limit: self.cast_limit(),
                ticket,
            }
        } else {
            Stack::File {
                glass: self.clock.is_some(),
                hook: state.window_hook.as_ref(),
            }
        };
        self.scene.contributors(
            &self.windows,
            stack,
            |i| denied[i],
            |i| {
                let (owner, path) = public[i].take().expect("permitted sample");
                match &mut request {
                    Request::File(sources) => match owner.window {
                        Some((_, key)) => sources.window(key),
                        None => sources.overlay(path.iter().cloned()),
                    },
                    Request::Cast(evidence, _) => evidence.owners.push(owner),
                }
            },
        );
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
    ) -> Result<(Frame, Sources), Error> {
        let workspace = self.workspace.as_ref().unwrap();
        let pass = Pass {
            target,
            deadline,
            cursor,
            destination,
            calibration: None,
        };
        let shown = workspace
            .shown
            .as_ref()
            .filter(|receipt| receipt.current)
            .ok_or_else(|| Error::Io(io::ErrorKind::Interrupted.into()))?;
        let mut sources = Sources::default();
        let denied = shown.mask(state, self, Request::File(&mut sources));
        // Never reuse display history or the display-only HUD. Denied roles
        // bind only an innocuous 1x1 texture, including for backdrop hooks.
        let frame = shown.render(
            state.buffers.renderer(),
            pass,
            None,
            Content::Capture(&denied),
        )?;
        Ok((frame, sources))
    }

    fn cast_source(&self, state: &State, ticket: &cast::Ticket) -> Option<(&Workspace, &Receipt)> {
        let workspace = self.workspace.as_ref()?;
        if workspace.primary_in_use() {
            return None;
        }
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
        let denied = shown.mask(state, self, Request::Cast(&mut evidence, ticket));
        let pass = Pass {
            target,
            deadline,
            cursor,
            calibration: None,
            destination: Destination::capture(self.destination.white())
                .expect("validated output white"),
        };
        let frame = shown.render(
            state.buffers.renderer(),
            pass,
            None,
            Content::Cast(&denied, ticket.cursor()),
        )?;
        state.record_cast(
            evidence
                .owners
                .iter()
                .filter_map(|owner| owner.window.map(|(_, key)| key)),
            evidence.owners.iter().any(|owner| owner.window.is_none()),
        );
        Ok((frame, evidence))
    }
}
