//! A compositor shortcut authorizes one filtered still, not a stream. Keep
//! the selection alive through PNG encoding, not just through readback.

use std::mem;
use std::time::Instant;

use smithay::utils::{Physical, Point, Rectangle};
use wayland_server::protocol::wl_surface::WlSurface;
use yambaru_core::control::{Lifetime, Target};
use yambaru_core::{OutputId, WorkspaceId};

use super::{Frame, Recipient, Session, Source, State, TIMEOUT, Ticket, paint};
use crate::session::Export;
use crate::session::projected::pixel;
use crate::session::render::crosshair;
use crate::session::scene::{Layer, mapped_under};

type Pixels = Rectangle<i32, Physical>;

pub(in crate::session) enum Selection {
    Output(OutputId),
    Window(Target),
    Region(OutputId, Pixels),
}

/// Single-use permission to publish an encoded file in the originating session.
#[must_use]
pub struct Screenshot(Frame, WorkspaceId);

pub(super) struct Shot {
    source: Source,
    page: (WorkspaceId, u64),
    window: Option<Lifetime>,
    area: Pixels,
    cursor: Option<Point<i32, Physical>>,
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
fn visible(
    state: &State,
    head: usize,
    window: Option<Lifetime>,
) -> impl Iterator<Item = (&Layer, Lifetime)> {
    state.layers.iter().filter_map(move |layer| {
        if layer.output != Some(head)
            || window.is_some_and(|id| layer.lifetime != Some(id))
            || !layer.current(state)
        {
            return None;
        }
        let lifetime = paint::allowed(state, layer)?;
        let root = layer.window.toplevel()?.wl_surface();
        mapped_under(&layer.surface, root).then_some((layer, lifetime))
    })
}

impl Source {
    pub(super) fn window_area(&self, state: &State, window: Lifetime) -> Option<Pixels> {
        let (layer, _) = visible(state, self.frame.head, Some(window)).next()?;
        let [left, top, right, bottom] = layer.projection?.fit.clip();
        let origin = self.output.current_location().to_f64();
        let snap = |point| pixel(point, origin, self.scale).to_i32_round::<i32>();
        let a = snap((left, top).into());
        let b = snap((right, bottom).into());
        if a.x >= b.x || a.y >= b.y {
            return None;
        }
        Pixels::from_extremities(a, b).intersection(Pixels::from_size(self.mode.size))
    }

    // The render pass already rejected every other placement. Transfer only
    // this crop, never the rest of the output, to the asynchronous encoder.
    fn extract(&self, area: Pixels, bytes: &[u8]) -> Export {
        let stride = self.size.0[0] as usize * 4;
        let row = area.size.w as usize * 4;
        let len = row * area.size.h as usize;
        let left = area.loc.x as usize * 4;
        let rows = &bytes[area.loc.y as usize * stride..][..area.size.h as usize * stride];
        let bgra = if stride == row {
            rows.to_vec()
        } else {
            let mut pixels = Vec::with_capacity(len);
            for line in rows.chunks_exact(stride) {
                pixels.extend_from_slice(&line[left..left + row]);
            }
            pixels
        };
        Export {
            width: area.size.w as u32,
            height: area.size.h as u32,
            bgra,
        }
    }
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
            && self
                .window
                .is_none_or(|window| self.source.window_area(state, window) == Some(self.area))
            && visible(state, head, self.window)
                .map(|(layer, role)| (&layer.surface, role))
                .eq(self.visible.iter().map(|(surface, role)| (surface, *role)))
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
            recipient: Recipient::Screenshot(self.window),
            size: self.source.size,
            cursor: false,
        })
    }

    pub(super) fn accepts(&self, state: &State, frame: Frame) -> bool {
        self.source.frame == frame && matches!(self.phase, Phase::Rendering) && self.current(state)
    }

    pub(super) fn complete(&mut self, bgra: &[u8]) {
        let mut image = self.source.extract(self.area, bgra);
        // Freeze the picker's own crosshair at confirmation. Never sample
        // a client cursor that arrives after the pointer is handed back.
        if let Some(hot) = self.cursor {
            for stroke in crosshair(hot) {
                if let Some(visible) = stroke.intersection(self.area) {
                    let local = visible.loc - self.area.loc;
                    for y in local.y..local.y + visible.size.h {
                        let start = (y as usize * image.width as usize + local.x as usize) * 4;
                        image.bgra[start..start + visible.size.w as usize * 4].fill(255);
                    }
                }
            }
        }
        self.phase = Phase::Ready(image);
    }
}

impl State {
    pub(super) fn capture_source(&self, output: OutputId) -> Option<Source> {
        let lab = self.workspaces.as_ref()?;
        let head = self
            .heads
            .iter()
            .find(|head| lab.heads.get(&head.id).is_some_and(|(id, _)| *id == output))?;
        Source::new(self, head)
    }

    pub(in crate::session) fn screenshot(&mut self, selection: Selection, cursor: bool) {
        if !self.desktop()
            || !self.keyboard_active
            || self.locked()
            || self.cast.grant.is_some()
            || self.cast.shot.is_some()
            || self.picking()
        {
            return;
        }
        let output = match selection {
            Selection::Output(output) | Selection::Region(output, _) => output,
            Selection::Window(target) => target.output,
        };
        let Some(source) = self.capture_source(output) else {
            return;
        };
        let head = source.frame.head;
        let Some(page) = self.workspaces.as_ref().unwrap().capture_page(head) else {
            return;
        };
        let full = Pixels::from_size(source.mode.size);
        let (window, area) = match selection {
            Selection::Output(_) => (None, full),
            Selection::Region(_, region) => {
                let Some(area) = full.intersection(region) else {
                    return;
                };
                (None, area)
            }
            Selection::Window(target) => {
                let Some(window) = self.control().and_then(|control| control.lifetime(target))
                else {
                    return;
                };
                let Some(area) = source.window_area(self, window) else {
                    return;
                };
                (Some(window), area)
            }
        };
        let cursor =
            (cursor && self.pointer_output() == Some(output)).then(|| source.pointer(self));
        // Invalidate any competing chooser source for this same interval.
        self.cast.revision = source.frame.revision;
        self.cast.shot = Some(Box::new(Shot {
            source,
            page,
            window,
            area,
            cursor,
            visible: visible(self, head, window)
                .map(|(layer, role)| (layer.surface.clone(), role))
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
