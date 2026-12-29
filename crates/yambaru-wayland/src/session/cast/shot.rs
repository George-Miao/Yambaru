//! A compositor shortcut authorizes one filtered still, not a stream. Keep
//! the selection alive through PNG encoding, not just through readback.

use std::mem;
use std::time::Instant;

use wayland_server::protocol::wl_surface::WlSurface;
use yambaru_core::control::Lifetime;
use yambaru_core::{OutputId, WorkspaceId};

use super::{Frame, Recipient, Session, Source, State, TIMEOUT, Ticket, paint};
use crate::session::Export;
use crate::session::scene::mapped_under;

/// Single-use permission to publish an encoded file in the originating session.
#[must_use]
pub struct Screenshot(Frame, WorkspaceId);

pub(super) struct Shot {
    source: Source,
    page: (WorkspaceId, u64),
    visible: Vec<(WlSurface, Lifetime)>,
    expires: Instant,
    phase: Phase,
}

enum Phase {
    Requested,
    Rendering,
    Ready(Export),
    Encoding,
}

// A subsequent presentation may update a client's pixels, but it cannot
// substitute another placement, uncover protected content or add a new root.
fn visible(state: &State, head: usize) -> impl Iterator<Item = (&WlSurface, Lifetime)> {
    state.layers.iter().filter_map(move |layer| {
        if layer.output != Some(head) || !layer.current(state) {
            return None;
        }
        paint::allowed(state, layer)?;
        let root = layer.window.toplevel()?.wl_surface();
        mapped_under(&layer.surface, root).then_some((&layer.surface, layer.lifetime?))
    })
}

impl Shot {
    fn current(&self, state: &State) -> bool {
        let head = self.source.frame.head;
        Instant::now() < self.expires
            && state.keyboard_active
            && !state.locked()
            && self.source.current(state)
            && state
                .workspaces
                .as_ref()
                .and_then(|lab| lab.capture_page(head))
                == Some(self.page)
            && visible(state, head).eq(self.visible.iter().map(|(surface, role)| (surface, *role)))
    }

    pub(super) fn deadline(&self) -> Instant {
        if matches!(self.phase, Phase::Requested) {
            Instant::now()
        } else {
            self.expires
        }
    }

    pub(super) fn start(&mut self) -> Option<Ticket> {
        if !matches!(self.phase, Phase::Requested) {
            return None;
        }
        self.phase = Phase::Rendering;
        Some(Ticket {
            frame: self.source.frame,
            recipient: Recipient::Screenshot,
            size: self.source.size,
            cursor: false,
        })
    }

    pub(super) fn accepts(&self, state: &State, frame: Frame) -> bool {
        self.source.frame == frame && matches!(self.phase, Phase::Rendering) && self.current(state)
    }

    pub(super) fn complete(&mut self, bgra: &[u8]) {
        let [width, height] = self.source.size.0;
        self.phase = Phase::Ready(Export {
            width,
            height,
            bgra: bgra.to_vec(),
        });
    }
}

impl State {
    pub(in crate::session) fn screenshot(&mut self, output: OutputId) {
        if !self.desktop()
            || !self.keyboard_active
            || self.locked()
            || self.cast.grant.is_some()
            || self.cast.shot.is_some()
        {
            return;
        }
        let lab = self.workspaces.as_ref().unwrap();
        let Some(head) = self
            .heads
            .iter()
            .find(|head| lab.heads.get(&head.id).is_some_and(|(id, _)| *id == output))
        else {
            return;
        };
        let Some(page) = lab.capture_page(head.id) else {
            return;
        };
        let Some(source) = Source::new(self, head) else {
            return;
        };
        // Invalidate any competing chooser source for this same interval.
        self.cast.revision = source.frame.revision;
        self.cast.shot = Some(Box::new(Shot {
            source,
            page,
            visible: visible(self, head.id)
                .map(|(surface, role)| (surface.clone(), role))
                .collect(),
            expires: Instant::now() + TIMEOUT,
            phase: Phase::Requested,
        }));
    }

    pub(super) fn cancel_screenshot(&mut self) {
        if self.cast.shot.take().is_some() {
            self.cast.paint = None;
        }
    }
}

impl Session {
    pub(super) fn sync_screenshot(&mut self) {
        if let Some(shot) = &self.state.cast.shot
            && (!self.portal_ready()
                || !shot.current(&self.state)
                || self
                    .idle_lock_deadline()
                    .is_some_and(|due| due <= Instant::now()))
        {
            self.state.cancel_screenshot();
        }
    }

    /// Transfer private pixels to an encoder once. Do not publish a path until
    /// `finish_screenshot` accepts the matching receipt, even if encoding
    /// fails.
    pub fn take_screenshot(&mut self) -> Option<(Screenshot, Export)> {
        if !matches!(self.state.cast.shot.as_ref()?.phase, Phase::Ready(_)) {
            return None;
        }
        self.sync_screenshot();
        let shot = self.state.cast.shot.as_mut()?;
        let Phase::Ready(image) = mem::replace(&mut shot.phase, Phase::Encoding) else {
            unreachable!()
        };
        Some((Screenshot(shot.source.frame, shot.page.0), image))
    }

    /// Return the receipt immediately before linking the unnamed file. An old
    /// completion cannot consume a newer request, even for the same monitor.
    #[must_use]
    pub fn finish_screenshot(&mut self, receipt: Screenshot) -> bool {
        self.sync_screenshot();
        self.state
            .cast
            .shot
            .take_if(|shot| {
                matches!(shot.phase, Phase::Encoding)
                    && shot.source.frame == receipt.0
                    && shot.page.0 == receipt.1
            })
            .is_some()
    }
}
