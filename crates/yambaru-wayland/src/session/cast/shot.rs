//! One filtered still, either for the private picker or for a file. Only
//! file captures retain the selection through PNG encoding.

use std::time::Instant;
use std::{io, mem};

use smithay::utils::{Physical, Point, Rectangle, Transform};
use wayland_server::protocol::wl_surface::WlSurface;
use yambaru_core::control::{Lifetime, Target};
use yambaru_core::{OutputId, WorkspaceId};

use super::{Frame, Recipient, Session, Source, State, TIMEOUT, Ticket, paint};
use crate::session::projected::pixel;
use crate::session::render::crosshair;
use crate::session::scene::{Layer, mapped_under};
use crate::session::{Export, VirtualDisplay};

type Pixel = Point<i32, Physical>;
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
    authority: Authority,
    source: Source,
    page: (WorkspaceId, u64),
    window: Option<Lifetime>,
    area: Pixels,
    visible: Vec<(WlSurface, Lifetime)>,
    expires: Instant,
    phase: Phase,
}

// The seat and the operator are independent authorities, including while
// the encoder holds the image. Neither can renew the other's request.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Authority {
    Seat,
    Operator,
}

impl Authority {
    fn permits(self, state: &State) -> bool {
        if !state.desktop() || state.locked() {
            return false;
        }
        match self {
            Self::Seat => state.virtual_display.is_none() && state.keyboard_active,
            Self::Operator => state
                .virtual_display
                .is_some_and(VirtualDisplay::capture_enabled),
        }
    }
}

#[derive(Clone, Copy)]
enum Destination {
    File { cursor: Option<Pixel> },
    Sample,
}

enum Phase {
    Requested(Destination),
    Rendering(Destination),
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
    fn sampling(&self) -> bool {
        matches!(
            self.phase,
            Phase::Requested(Destination::Sample) | Phase::Rendering(Destination::Sample)
        )
    }

    pub(super) fn current(&self, state: &State) -> bool {
        let head = self.source.frame.head;
        let now = Instant::now();
        now < self.expires
            && (!self.sampling() || state.cast.picker.as_ref().is_some_and(|p| now < p.expires))
            && self.authority.permits(state)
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
        if matches!(self.phase, Phase::Requested(_)) {
            Instant::now()
        } else {
            self.expires
        }
    }

    pub(super) fn start(&mut self) -> Option<Ticket> {
        let Phase::Requested(destination) = self.phase else {
            return None;
        };
        self.phase = Phase::Rendering(destination);
        Some(Ticket {
            frame: self.source.frame,
            recipient: Recipient::Local {
                window: self.window,
                area: self.area,
                cross: match destination {
                    Destination::File { cursor } => cursor,
                    Destination::Sample => None,
                },
            },
            size: self.source.size,
            cursor: false,
        })
    }

    pub(super) fn rendering(&self, frame: Frame) -> bool {
        self.source.frame == frame && matches!(self.phase, Phase::Rendering(_))
    }

    pub(super) fn accepts(&self, state: &State, frame: Frame) -> bool {
        self.rendering(frame) && self.current(state)
    }

    pub(super) fn complete(&mut self, bgra: &[u8]) -> Option<[u8; 3]> {
        let cursor = match self.phase {
            Phase::Rendering(Destination::Sample) => {
                // The validated point is in the same upright, tightly packed
                // output as a screenshot. Never materialize a cropped image.
                let point = self.area.loc;
                let index = point.y as usize * self.source.size.0[0] as usize + point.x as usize;
                let [b, g, r, _] = bgra.as_chunks::<4>().0[index];
                return Some([r, g, b]);
            }
            Phase::Rendering(Destination::File { cursor }) => cursor,
            _ => unreachable!(),
        };
        let mut image = self.source.extract(self.area, bgra);
        // Freeze the picker's own crosshair at confirmation. Never sample
        // a client cursor that arrives after the pointer is handed back.
        if let Some(hot) = cursor {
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
        None
    }
}

impl State {
    pub(in crate::session) fn pending_still(&self, id: usize) -> bool {
        self.cast
            .shot
            .as_ref()
            .is_some_and(|shot| shot.source.frame.head == id)
    }

    pub(in crate::session) fn capturing(&self, id: usize) -> bool {
        self.pending_still(id)
            || self
                .cast
                .grant
                .as_ref()
                .is_some_and(|grant| grant.source.frame.head == id)
            || self.picking()
    }

    pub(super) fn capture_source(&self, output: OutputId) -> Option<Source> {
        let lab = self.workspaces.as_ref()?;
        let head = self
            .heads
            .iter()
            .find(|head| lab.heads.get(&head.id).is_some_and(|(id, _)| *id == output))?;
        Source::new(self, head)
    }

    fn shot_source(&self, output: OutputId) -> Option<Source> {
        if !Authority::Seat.permits(self) || self.cast.grant.is_some() || self.cast.shot.is_some() {
            return None;
        }
        self.capture_source(output)
    }

    pub(in crate::session) fn screenshot(&mut self, selection: Selection, cursor: bool) {
        if self.picking() {
            return;
        }
        let output = match selection {
            Selection::Output(output) | Selection::Region(output, _) => output,
            Selection::Window(target) => target.output,
        };
        let Some(source) = self.shot_source(output) else {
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
        self.start_shot(
            Authority::Seat,
            source,
            window,
            area,
            Destination::File { cursor },
        );
    }

    pub(in crate::session::cast) fn start_sample(
        &mut self,
        output: OutputId,
        point: Pixel,
    ) -> bool {
        if !self.picking() {
            return false;
        }
        let Some(source) = self.shot_source(output) else {
            return false;
        };
        if !Pixels::from_size(source.mode.size).contains(point) {
            return false;
        }
        let area = Pixels::new(point, (1, 1).into());
        self.start_shot(Authority::Seat, source, None, area, Destination::Sample)
    }

    fn start_shot(
        &mut self,
        authority: Authority,
        source: Source,
        window: Option<Lifetime>,
        area: Pixels,
        destination: Destination,
    ) -> bool {
        let head = source.frame.head;
        let Some(page) = self.workspaces.as_ref().unwrap().capture_page(head) else {
            return false;
        };
        // Invalidate any competing chooser source for this same interval.
        self.cast.revision = source.frame.revision;
        self.cast.sampled.clear();
        self.cast.shot = Some(Box::new(Shot {
            authority,
            source,
            page,
            window,
            area,
            visible: visible(self, head, window)
                .map(|(layer, role)| (layer.surface.clone(), role))
                .collect(),
            expires: Instant::now() + TIMEOUT,
            phase: Phase::Requested(destination),
        }));
        true
    }

    pub(in crate::session::cast) fn cancel_sample(&mut self) {
        if self.cast.shot.take_if(|shot| shot.sampling()).is_some() {
            self.cast.paint = None;
        }
    }

    pub(super) fn cancel_screenshot(&mut self) {
        if let Some(shot) = self.cast.shot.take() {
            self.cast.paint = None;
            // Dismissal also withdraws a pending sample. Remove it first so
            // neither cancellation can reach a subsequent capture.
            if shot.sampling() {
                self.cancel_picker();
            }
        }
    }
}

impl Session {
    /// Request one cursorless still of the confirmed private output. Only
    /// the operator's explicit capture opt-in permits this request. A busy
    /// or unconfirmed display cannot queue a request for a later scene.
    pub fn request_virtual_screenshot(&mut self) -> io::Result<()> {
        if !Authority::Operator.permits(&self.state) || self.idle_lock_due() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let state = &mut self.state;
        if state.cast.shot.is_some() || state.cast.grant.is_some() || state.picking() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let [head] = state.heads.as_slice() else {
            return Err(io::ErrorKind::NotFound.into());
        };
        let source = Source::new(state, head)
            .filter(|source| {
                head.id == 0
                    && source.transform == Transform::Normal
                    && source.scale == 1.
                    && state
                        .virtual_display
                        .is_some_and(|d| d.mode() == source.mode)
            })
            .ok_or(io::ErrorKind::WouldBlock)?;
        let area = Pixels::from_size(source.mode.size);
        if !state.start_shot(
            Authority::Operator,
            source,
            None,
            area,
            Destination::File { cursor: None },
        ) {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        Ok(())
    }

    fn idle_lock_due(&self) -> bool {
        self.idle_lock_deadline()
            .is_some_and(|due| due <= Instant::now())
    }

    pub(in crate::session) fn sync_screenshot(&mut self) {
        if let Some(shot) = &self.state.cast.shot
            && ((shot.authority == Authority::Seat && !self.portal_ready())
                || !shot.current(&self.state)
                || self.idle_lock_due())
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
