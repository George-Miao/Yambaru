//! Export rerenders only confirmed, compositor-owned samples. Eligibility
//! must hold both when the pixels were displayed and at the new request.
//! A terminal copy has no live owner, even if its old app id was public.

use std::borrow::Cow;
use std::io;
use std::time::{Duration, Instant};

use smithay::input::pointer::CursorImageStatus;
use smithay::wayland::compositor::get_parent;
use wayland_server::Resource;
use wayland_server::protocol::wl_surface::WlSurface;
use yambaru_core::control::Lifetime;

use super::super::SampleKind;
use super::super::coverage::Stack;
use super::{
    Content, Destination, Error, Frame, Head, Pass, Receipt, Share, State, Target, Texture, Window,
    Workspace,
};
use crate::session::gpu::membership::Members;
use crate::session::gpu::privacy::{Node, Sources};
use crate::session::mirror::{self, Proof};
use crate::session::scene::mapped_under;
use crate::session::{cast, shell};

enum Request<'a> {
    File(&'a mut Sources),
    Shared(&'a mut Evidence, Share<'a>, &'a [Window]),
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
        share: Option<Share<'_>>,
    ) -> Option<(Self, &'a [Node])> {
        let (window, path) = if overlay {
            let (path, surface) = members.overlay(generation)?;
            if state.private_overlay(&surface)
                || share.is_some() && !visible_cursor(state, &surface)
            {
                return None;
            }
            (None, path)
        } else {
            let surface = members.surface(generation).filter(|s| s.is_alive())?;
            let layer = state.layers.iter().find(|layer| {
                layer.output == Some(id) && layer.surface == *surface && layer.current(state)
            })?;
            let lifetime = layer.lifetime?;
            if state.private_window(&layer.window)
                || share.is_some()
                    && (layer.projection.is_none_or(|p| p.popup)
                        || state.transient_window(&layer.window))
            {
                return None;
            }
            match share {
                Some(Share::Cast(ticket)) if !ticket.includes(lifetime) => return None,
                Some(Share::Mirror(sink))
                    if layer.preview
                        || !state.mirror_owner(lifetime)
                        || state.mirror_hidden(sink, &layer.window)
                        || !mapped_under(
                            surface,
                            layer.window.toplevel().unwrap().wl_surface(),
                        ) =>
                {
                    return None;
                }
                _ => {}
            }
            (Some((lifetime, shell::key(&layer.window))), &[][..])
        };
        Some((Self { generation, window }, path))
    }
}

impl Evidence {
    pub fn current(&self, head: &Head, state: &State, ticket: &cast::Ticket) -> bool {
        head.cast_source(state, ticket).is_some()
            && self.permitted(head, state, Share::Cast(ticket))
    }

    pub fn mirror_current(&self, head: &Head, state: &State, sink: usize) -> bool {
        self.permitted(head, state, Share::Mirror(sink))
    }

    // Record only after the whole job passes. A generation names the same
    // wl_surface across flips; a replacement cannot inherit this proof.
    pub fn record_mirror(&self, head: &Head, proof: &mut Proof) {
        for owner in &self.owners {
            let (lifetime, key) = owner.window.expect("mirrors omit overlays");
            let surface = head
                .members
                .surface(owner.generation)
                .expect("validated contributor");
            proof.record(surface.downgrade(), lifetime, key);
        }
    }

    fn permitted(&self, head: &Head, state: &State, share: Share<'_>) -> bool {
        self.owners.iter().all(|owner| {
            Owner::permitted(
                state,
                &head.members,
                head.id,
                owner.generation,
                owner.window.is_none(),
                Some(share),
            )
            .is_some_and(|(current, _)| &current == owner)
        })
    }
}

impl Receipt {
    // Prove coverage against the exact groups sent to the renderer. Removing
    // a ring can expose a client sample that never reached the local display.
    fn shared_windows(&self, share: Share<'_>) -> Cow<'_, [Window]> {
        let end = self
            .windows
            .partition_point(|w| w.first < self.cast_limit());
        let mut windows = Cow::Borrowed(&self.windows[..end]);
        for (index, window) in self.windows[..end].iter().enumerate() {
            let style = match share {
                Share::Cast(_) => window.style,
                Share::Mirror(_) => mirror::style(window.style),
            };
            if window.animation.is_some() || window.style != style {
                let group = &mut windows.to_mut()[index];
                group.animation = None;
                group.style = style;
            }
        }
        windows
    }

    fn mask(&self, state: &State, head: &Head, mut request: Request<'_>) -> Vec<bool> {
        let mut denied = Vec::with_capacity(self.scene.samples.len());
        let mut public = Vec::with_capacity(self.scene.samples.len());
        let (share, windows) = match &request {
            Request::File(_) => (None, self.windows.as_slice()),
            Request::Shared(_, share, windows) => (Some(*share), *windows),
        };
        for (index, (commit, _)) in self.scene.image.surfaces.iter().enumerate() {
            let sample = &self.scene.samples[index];
            let omit = share.is_some_and(|share| {
                sample.kind == SampleKind::Transient
                    || (index < self.cursor && index >= self.cast_limit())
                    || (index >= self.cursor && !share.cursor())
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
                    share,
                )
            };
            denied.push(owner.is_none());
            public.push(owner);
        }
        for window in windows {
            let group = &mut denied[window.first..window.first + window.count];
            if group.contains(&true) {
                group.fill(true);
            }
        }
        let stack = if let Some(share) = share {
            Stack::Shared {
                limit: self.cast_limit(),
                share,
            }
        } else {
            Stack::File {
                glass: self.clock.is_some(),
                hook: state.window_hook.as_ref(),
            }
        };
        self.scene.contributors(
            windows,
            stack,
            |i| denied[i],
            |i| {
                let (owner, path) = public[i].take().expect("permitted sample");
                match &mut request {
                    Request::File(sources) => match owner.window {
                        Some((_, key)) => sources.window(key),
                        None => sources.overlay(path.iter().cloned()),
                    },
                    Request::Shared(evidence, ..) => evidence.owners.push(owner),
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
        let pass = Pass {
            target,
            deadline,
            cursor,
            calibration: None,
            destination: Destination::capture(self.destination.white())
                .expect("validated output white"),
        };
        let (frame, evidence) = self.share(state, workspace, shown, pass, Share::Cast(ticket))?;
        state.record_cast(
            evidence
                .owners
                .iter()
                .filter_map(|owner| owner.window.map(|(_, key)| key)),
            evidence.owners.iter().any(|owner| owner.window.is_none()),
        );
        Ok((frame, evidence))
    }

    pub(in crate::session::gpu) fn mirror_ready(&self, epoch: u64, frame: u64) -> bool {
        self.workspace.as_ref().is_some_and(|workspace| {
            !workspace.primary_in_use()
                && workspace.shown.as_ref().is_some_and(|shown| {
                    shown.current
                        && !shown.passive
                        // The flip must cover this sink's last change, not
                        // the newest change requested by any other sink.
                        && shown.mirror_epoch >= epoch
                        && shown.frame == frame
                })
        })
    }

    pub(in crate::session::gpu) fn capture_mirror(
        &self,
        state: &mut State,
        pass: Pass<'_>,
    ) -> Result<(Frame, Evidence), Error> {
        let workspace = self.workspace.as_ref().expect("authorized workspace");
        let shown = workspace.shown.as_ref().expect("confirmed mirror source");
        let sink = pass.target.output as usize;
        self.share(state, workspace, shown, pass, Share::Mirror(sink))
    }

    fn share(
        &self,
        state: &mut State,
        workspace: &Workspace,
        shown: &Receipt,
        pass: Pass<'_>,
        share: Share<'_>,
    ) -> Result<(Frame, Evidence), Error> {
        let mut evidence = Evidence {
            presented: workspace.presented,
            owners: Vec::new(),
        };
        let mut windows = shown.shared_windows(share);
        let denied = shown.mask(state, self, Request::Shared(&mut evidence, share, &windows));
        // The mask and evidence use original indices. Rebase surviving
        // groups onto the compact draw list only when an exit was omitted.
        if matches!(share, Share::Mirror(_))
            && windows
                .iter()
                .any(|w| share.omits(&shown.scene.samples[w.first]))
        {
            let mut removed = 0;
            windows.to_mut().retain_mut(|window| {
                if share.omits(&shown.scene.samples[window.first]) {
                    removed += window.count;
                    false
                } else {
                    window.first -= removed;
                    true
                }
            });
        }
        let frame = shown.render(
            state.buffers.renderer(),
            pass,
            None,
            Content::Shared(&denied, share, &windows),
        )?;
        Ok((frame, evidence))
    }
}
