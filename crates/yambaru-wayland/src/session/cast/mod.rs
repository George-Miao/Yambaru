//! One export at a time. A portal grant can write only to its own buffer.
//! Local stills go to the encoder or the private picker. Display mirrors
//! have independent targets and never participate in an export grant.

mod display;
mod feed;
pub(super) mod paint;
mod picker;
mod protocol;
mod shm;
mod shot;
mod window;

#[cfg(test)]
pub(super) mod tests;

use std::io;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use smithay::input::pointer::CursorImageStatus;
use smithay::output::{Mode, Output};
use smithay::reexports::pixman::Region32;
use smithay::utils::{Physical, Point, Rectangle, Transform};
use wayland_protocols::ext::image_capture_source::v1::server::ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1 as Outputs;
use wayland_protocols::ext::image_copy_capture::v1::server::ext_image_copy_capture_frame_v1::{ExtImageCopyCaptureFrameV1 as Capture, FailureReason};
use wayland_protocols::ext::image_copy_capture::v1::server::ext_image_copy_capture_manager_v1::ExtImageCopyCaptureManagerV1 as Manager;
use wayland_protocols::ext::image_copy_capture::v1::server::ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1 as Stream;
use wayland_server::backend::{ClientId, DisconnectReason, ObjectId};
use wayland_server::protocol::{wl_buffer::WlBuffer, wl_output, wl_shm, wl_surface::WlSurface};
use wayland_server::{Client, Resource, Weak};
use yambaru_core::control::Lifetime;

pub(super) use self::display::Portal;
pub(super) use self::paint::indicator;
pub use self::picker::Picked;
pub(super) use self::picker::{Choice, Mark, Prompt};
use self::shm::Size;
pub use self::shot::Screenshot;
pub(super) use self::shot::Selection;
use self::shot::Shot;
use super::projected::union_rect;
use super::render::{Head, crosshair, upright_mode};
use super::{Session, State, server};

const PERIOD: Duration = Duration::from_nanos(1_000_000_000_u64.div_ceil(15));
const TIMEOUT: Duration = Duration::from_secs(5);

pub(super) fn valid_size(width: i32, height: i32) -> bool {
    Size::new(width, height).is_some()
}

#[derive(Default)]
pub(super) struct Cast {
    peer: Option<display::Peer>,
    chooser: Option<ClientId>,
    windows: window::Catalog,
    epoch: u64,
    revision: u64,
    grant: Option<Grant>,
    picker: Option<Box<picker::Picker>>,
    shot: Option<Box<Shot>>,
    paint: Option<paint::Job>,
    mirrors: Vec<paint::Mirrors>,
    sampled: Sampled,
    next: Option<Instant>,
}

// The same identity must travel with the display plan and its flip. It is
// constant across requests but never reused for a subsequent approval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Frame {
    head: usize,
    revision: u64,
}

// Only a client-requested close can retire an already submitted marker
// as desktop-only. A permission failure leaves its grant unmatched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Indicator {
    Active(Frame),
    Closed { epoch: u64 },
}

#[derive(Clone)]
struct Source {
    frame: Frame,
    window: Option<window::Selection>,
    output: Output,
    mode: Mode,
    transform: Transform,
    scale: f64,
    size: Size,
}

impl Source {
    fn new(state: &State, head: &Head) -> Option<Self> {
        state.workspace_status(head.id)?;
        let mode = upright_mode(&head.output)?;
        Some(Self {
            frame: Frame {
                head: head.id,
                revision: state.cast.revision + 1,
            },
            window: None,
            output: head.output.clone(),
            mode,
            transform: head.output.current_transform(),
            scale: head.output.current_scale().fractional_scale(),
            size: Size::new(mode.size.w, mode.size.h)?,
        })
    }

    fn current(&self, state: &State) -> bool {
        state
            .heads
            .iter()
            .any(|head| head.id == self.frame.head && head.output == self.output)
            && self.output.current_transform() == self.transform
            && upright_mode(&self.output) == Some(self.mode)
            && self.output.current_scale().fractional_scale() == self.scale
            && state.workspace_status(self.frame.head).is_some()
            && self.window.is_none_or(|choice| choice.current(state))
    }
}

// A switch suspends delivery immediately, including any outstanding GPU
// resolve. Only a new stream with its own confirmed indicator can resume.
#[derive(Clone, Copy, Eq, PartialEq)]
enum Phase {
    AwaitingIndicator,
    Sharing,
    SwitchRequested,
    SwitchSent(Instant),
}

struct Grant {
    source: Source,
    stream: Stream,
    cursor: bool,
    phase: Phase,
    pending: Option<Pending>,
}

impl Grant {
    // A broker that stalls before destroying the old grant must not leave
    // an unserviceable indicator on a paused or frame-less stream.
    fn deadline(&self) -> Option<Instant> {
        let pending = self.pending.as_ref().map(|pending| pending.expires);
        if let Phase::SwitchSent(by) = self.phase {
            return Some(pending.map_or(by, |due| by.min(due)));
        }
        pending
    }
}

// Keep only the roots that supplied public pixels to the outstanding copy.
// A client can tighten and restore its role before the next event-loop turn.
#[derive(Default)]
struct Sampled {
    windows: Vec<u64>,
    cursor: Option<Weak<WlSurface>>,
}

impl Sampled {
    fn clear(&mut self) {
        self.windows.clear();
        self.cursor = None;
    }

    fn permitted(&self, state: &State) -> bool {
        self.windows.iter().all(|key| {
            state
                .public_window(*key)
                .is_some_and(|window| !state.transient_window(window))
        }) && self.cursor.as_ref().is_none_or(|root| {
            root.upgrade()
                .is_ok_and(|surface| !state.private_overlay(&surface))
        })
    }
}

struct Pending {
    resource: Capture,
    buffer: WlBuffer,
    expires: Instant,
    rendering: bool,
}

#[derive(Debug)]
enum Recipient {
    Portal {
        request: ObjectId,
        window: Option<Lifetime>,
    },
    Local {
        window: Option<Lifetime>,
        area: Rectangle<i32, Physical>,
        cross: Option<Point<i32, Physical>>,
    },
}

#[derive(Debug)]
pub(super) struct Ticket {
    frame: Frame,
    recipient: Recipient,
    size: Size,
    cursor: bool,
}

impl Ticket {
    pub(super) fn head(&self) -> usize {
        self.frame.head
    }

    pub(super) fn size(&self) -> [u32; 2] {
        self.size.0
    }

    pub(super) fn cursor(&self) -> bool {
        self.cursor
    }

    pub(super) fn local(&self) -> bool {
        matches!(self.recipient, Recipient::Local { .. })
    }

    // Exclude the crop exterior and the opaque, frozen picker crosshair.
    // Neither can carry client pixels into the local file or color sample.
    pub(super) fn covered(&self) -> Region32 {
        let Recipient::Local { area, cross, .. } = self.recipient else {
            return Region32::default();
        };
        let [w, h] = self.size();
        let mut covered = if area.size.w as u32 == w && area.size.h as u32 == h {
            Region32::default()
        } else {
            Region32::init_rect(0, 0, w, h).subtract(&union_rect(&Region32::default(), area))
        };
        if let Some(hot) = cross {
            for stroke in crosshair(hot) {
                covered = union_rect(&covered, stroke);
            }
        }
        covered
    }

    pub(super) fn includes(&self, window: Lifetime) -> bool {
        match self.recipient {
            Recipient::Portal {
                window: selection, ..
            }
            | Recipient::Local {
                window: selection, ..
            } => selection.is_none_or(|selected| selected == window),
        }
    }
}

impl Cast {
    pub(super) fn sharing(&self) -> Option<Frame> {
        let grant = self.grant.as_ref()?;
        (grant.phase == Phase::Sharing).then_some(grant.source.frame)
    }
}

impl Session {
    /// Admission requires a confirmed desktop, including after a hotplug or
    /// unlock. This does not authorize starting a broker without opt-in.
    pub fn portal_ready(&self) -> bool {
        self.state.portal_ready()
            && self
                .native
                .as_ref()
                .is_none_or(|native| native.portal_ready(&self.state))
    }

    /// A stop can occur while the launcher has not yet handed over the
    /// socket. Only admit a finished launch in the same interval.
    pub fn portal_epoch(&self) -> u64 {
        self.state.cast.epoch
    }

    pub fn portal_attached(&self) -> bool {
        self.state.portal_connected()
    }

    /// A request to reopen the chooser is not permission to capture. It
    /// belongs to one already presented stream on this broker connection.
    pub fn take_sharing_switch(&mut self) -> Option<u32> {
        if self.state.cast.grant.as_ref()?.phase != Phase::SwitchRequested {
            return None;
        }
        self.state.sync_cast();
        let grant = self.state.cast.grant.as_mut()?;
        grant.phase = Phase::SwitchSent(Instant::now() + TIMEOUT);
        Some(grant.stream.id().protocol_id())
    }

    /// Admit only the compositor end of a dedicated socketpair created by
    /// the trusted desktop launcher. Never transfer an existing public peer.
    pub fn admit_portal(&mut self, stream: UnixStream) -> io::Result<()> {
        if self.state.workspaces.is_none() {
            return Err(io::ErrorKind::Unsupported.into());
        }
        self.state.sync_cast();
        if self.portal_attached() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        if !self.portal_ready() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if !stream.local_addr()?.is_unnamed() || !stream.peer_addr()?.is_unnamed() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a private portal socketpair",
            ));
        }
        self.server.portal = Some(Portal::new(&mut self.state, stream)?);
        Ok(())
    }

    /// Revoke before replacing a child even if its socket is still open.
    pub fn portal_exited(&mut self) {
        self.state.stop_sharing();
        self.server.portal = None;
    }
}

impl State {
    fn portal_ready(&self) -> bool {
        self.virtual_display.is_none()
            && self.keyboard_active
            && !self.locked()
            && !self.heads.is_empty()
            && self.heads.iter().all(|head| {
                self.workspace_status(head.id).is_some()
                    || (self.withheld_scanout(head.id) && self.sharing_elsewhere(head.id))
            })
    }

    fn portal_connected(&self) -> bool {
        self.cast
            .peer
            .as_ref()
            .is_some_and(display::Peer::connected)
    }

    fn may_choose(&self, client: &Client) -> bool {
        self.cast
            .peer
            .as_ref()
            .is_some_and(|peer| peer.owns(client))
            && self.cast.grant.is_none()
            && self.cast.shot.is_none()
            && !self.picking()
            && self.keyboard_active
            && !self.locked()
    }

    fn cast_source(&self, client: &Client, output: &wl_output::WlOutput) -> Option<Source> {
        if !self.may_choose(client) {
            return None;
        }
        let live = display::monitor(output)?;
        let head = self.heads.iter().find(|head| head.output == live)?;
        Source::new(self, head)
    }

    fn start_cast(
        &mut self,
        client: &Client,
        source: Option<&Source>,
        stream: Stream,
        cursor: bool,
    ) {
        let Some(source) = source.filter(|source| {
            self.may_choose(client)
                && (!cursor || source.window.is_none())
                && source.frame.revision == self.cast.revision + 1
                && source.current(self)
        }) else {
            stream.stopped();
            return;
        };
        // Consume this selection and all competing sources from its interval.
        self.cast.revision = source.frame.revision;
        let [width, height] = source.size.0;
        stream.buffer_size(width, height);
        stream.shm_format(wl_shm::Format::Xrgb8888);
        stream.done();
        self.cast.grant = Some(Grant {
            source: source.clone(),
            stream,
            cursor,
            phase: Phase::AwaitingIndicator,
            pending: None,
        });
        self.dirty = true;
    }

    fn end_cast(&mut self) {
        let Some(grant) = self.cast.grant.take() else {
            return;
        };
        self.cast.paint = None;
        self.dirty = true;
        let connected = self.portal_connected();
        if let Some(pending) = grant.pending {
            // A disconnected client can leave a live shared memory pool in
            // another process. Smithay retains that pool with the resource.
            if pending.buffer.is_alive() || !connected {
                grant.source.size.write(&pending.buffer, None);
            }
            if connected && pending.resource.is_alive() {
                pending.resource.failed(FailureReason::Stopped);
            }
        }
        if connected && grant.stream.is_alive() {
            grant.stream.stopped();
        }
    }

    // The helper uses the desktop display. Retire its input and surfaces
    // even if its process or the broker stalls with the socket still open.
    pub(super) fn replace_chooser(&mut self, next: Option<ClientId>) {
        if let Some(old) = std::mem::replace(&mut self.cast.chooser, next) {
            let mut desktop = self.display.backend_handle();
            desktop.kill_client(old.clone(), DisconnectReason::ConnectionClosed);
            // The supervisor can retire a chooser after this turn's flush.
            // A flush arms libwayland's wake for deferred destructors. Do
            // not dispatch other requests or flush unrelated clients here.
            let _ = desktop.flush(Some(old));
        }
    }

    // Even an idle peer might have a chooser open. It may not turn a delayed
    // selection into a new grant after this boundary.
    pub(super) fn stop_sharing(&mut self) {
        self.cast.epoch += 1;
        self.cancel_picker();
        self.cancel_screenshot();
        self.end_cast();
        self.cast.windows.clear();
        self.replace_chooser(None);
        if let Some(peer) = self.cast.peer.take() {
            peer.disconnect();
        }
    }

    // A refresh-only failure can spare exactly one existing grant on
    // another head. No chooser, switch or outstanding partial admission.
    pub(super) fn sharing_elsewhere(&self, head: usize) -> bool {
        self.cast.sharing().is_some_and(|frame| frame.head != head)
    }

    pub(super) fn discard_capture(&mut self, head: usize, refresh_only: bool) {
        if !refresh_only || !self.sharing_elsewhere(head) {
            self.stop_sharing();
        }
    }

    pub(super) fn sync_cast(&mut self) {
        if self.cast.peer.is_none() {
            return;
        }
        if !self.portal_ready() || !self.portal_connected() {
            self.stop_sharing();
            return;
        }
        self.sync_windows();
        let Some(grant) = &self.cast.grant else {
            return;
        };
        if !grant.source.current(self)
            || !grant.stream.is_alive()
            || grant.deadline().is_some_and(|due| Instant::now() >= due)
        {
            self.stop_sharing();
            return;
        }
        if let Some(pending) = &grant.pending
            && !pending.buffer.is_alive()
        {
            pending.resource.failed(FailureReason::BufferConstraints);
            self.cast.grant.as_mut().unwrap().pending = None;
            self.cast.paint = None;
        }
    }

    pub(super) fn cast_frame(&self, head: usize) -> Option<Frame> {
        let grant = self.cast.grant.as_ref()?;
        let frame = grant.source.frame;
        (head == frame.head
            && self.keyboard_active
            && !self.locked()
            && grant.stream.is_alive()
            && grant.source.current(self)
            && self.portal_connected())
        .then_some(frame)
    }

    // A stream can open, close or switch while an ordinary frame is
    // at KMS. Only Active can confirm an indicator. Neither an unmarked
    // nor a retiring frame can supply the first shared pixels.
    pub(super) fn cast_allows_flip(&self, id: usize, submitted: Option<Indicator>) -> bool {
        let current = self.cast_frame(id);
        match submitted {
            Some(Indicator::Active(frame)) => return current == Some(frame),
            Some(Indicator::Closed { epoch })
                if epoch != self.cast.epoch || !self.portal_connected() =>
            {
                return false;
            }
            _ => (),
        }
        current.is_none()
            || self
                .cast
                .grant
                .as_ref()
                .is_some_and(|grant| grant.phase == Phase::AwaitingIndicator)
    }

    pub(super) fn cast_presented(&mut self, frame: Frame) {
        if self.cast_frame(frame.head) == Some(frame)
            && let Some(grant) = &mut self.cast.grant
            && grant.phase == Phase::AwaitingIndicator
        {
            grant.phase = Phase::Sharing;
        }
    }

    pub(super) fn switch_sharing(&mut self) {
        if let Some(grant) = &mut self.cast.grant
            && grant.phase == Phase::Sharing
        {
            grant.phase = Phase::SwitchRequested;
            self.cast.paint = None;
        }
    }

    pub(super) fn cast_deadline(&self) -> Option<Instant> {
        let picker = self.cast.picker.as_ref().map(|picker| picker.expires);
        let shot = self.cast.shot.as_ref().map(|shot| shot.deadline());
        if let Some(due) = picker.into_iter().chain(shot).min() {
            return Some(due);
        }
        let grant = self.cast.grant.as_ref()?;
        let expires = grant.deadline()?;
        if grant.phase == Phase::Sharing && grant.pending.as_ref().is_some_and(|p| !p.rendering) {
            Some(self.cast.next.unwrap_or(self.started).min(expires))
        } else {
            Some(expires)
        }
    }

    pub(super) fn next_cast(&mut self) -> Option<Ticket> {
        self.sync_cast();
        if let Some(shot) = &mut self.cast.shot {
            return shot.start();
        }
        let grant = self.cast.grant.as_mut()?;
        let pending = grant.pending.as_mut()?;
        if grant.phase != Phase::Sharing
            || pending.rendering
            || self.cast.next.is_some_and(|due| Instant::now() < due)
        {
            return None;
        }
        self.cast.sampled.clear();
        pending.rendering = true;
        self.cast.next = Some(Instant::now() + PERIOD);
        Some(Ticket {
            frame: grant.source.frame,
            recipient: Recipient::Portal {
                request: pending.resource.id(),
                window: grant.source.window.map(|choice| choice.lifetime),
            },
            size: grant.source.size,
            cursor: grant.cursor,
        })
    }

    // Only one copy can be active, either for a grant or for a local still.
    // Retries disarm the previous list before painting a replacement.
    pub(super) fn record_cast(&mut self, windows: impl Iterator<Item = u64>, cursor: bool) {
        let cursor = if cursor && let CursorImageStatus::Surface(surface) = self.visible_cursor() {
            Some(surface.downgrade())
        } else {
            None
        };
        let sampled = &mut self.cast.sampled;
        for key in windows {
            if sampled.windows.last() != Some(&key) {
                sampled.windows.push(key);
            }
        }
        sampled.cursor = cursor;
    }

    // A later commit or a restored app ID cannot redeem a revoked copy.
    pub(super) fn recheck_captures(&mut self) {
        self.recheck_export();
        self.sync_windows();
        // Scene equality is a delivery check. Only a loss of permission
        // for pixels we actually copied must latch between dispatches.
        if self.cast.shot.is_some() {
            if !self.cast.sampled.permitted(self) {
                self.cancel_screenshot();
            }
        } else if let Some(picker) = &self.cast.picker {
            if !picker.sample_permitted(self) {
                self.cancel_picker();
            }
        } else if let Some(grant) = &self.cast.grant
            && grant.pending.as_ref().is_some_and(|p| p.rendering)
            && !self.cast.sampled.permitted(self)
        {
            self.end_cast();
        }
    }

    pub(super) fn cast_current(&self, ticket: &Ticket) -> bool {
        let Recipient::Portal { request, .. } = &ticket.recipient else {
            return self
                .cast
                .shot
                .as_ref()
                .is_some_and(|shot| shot.accepts(self, ticket.frame));
        };
        self.cast_frame(ticket.head()) == Some(ticket.frame)
            && self.cast.grant.as_ref().is_some_and(|grant| {
                grant.phase == Phase::Sharing
                    && grant.pending.as_ref().is_some_and(|pending| {
                        pending.rendering
                            && pending.resource.id() == *request
                            && pending.resource.is_alive()
                            && pending.buffer.is_alive()
                            && Instant::now() < pending.expires
                    })
            })
    }

    pub(super) fn fail_cast(&mut self, ticket: Ticket) {
        if ticket.local() {
            // Losing eligibility is itself a failure. Match ownership even
            // when the frame is no longer authorized for publication.
            if self
                .cast
                .shot
                .as_ref()
                .is_some_and(|shot| shot.rendering(ticket.frame))
            {
                self.cancel_screenshot();
            }
        } else if self.cast_current(&ticket) {
            self.end_cast();
        }
    }

    pub(super) fn publish_cast(&mut self, ticket: Ticket, bgra: &[u8], presented: Duration) {
        if !self.cast_current(&ticket) {
            if ticket.local() {
                self.fail_cast(ticket);
            }
            return;
        }
        if ticket.local() {
            if let Some(rgb) = self.cast.shot.as_mut().unwrap().complete(bgra) {
                self.cast.shot = None;
                self.sampled_color(rgb);
            }
            return;
        }
        let grant = self.cast.grant.as_mut().unwrap();
        let pending = grant.pending.as_ref().unwrap();
        if !ticket.size.write(&pending.buffer, Some(bgra)) {
            self.end_cast();
            return;
        }
        let resource = &pending.resource;
        let [width, height] = ticket.size.0;
        let seconds = presented.as_secs();
        resource.transform(wl_output::Transform::Normal);
        resource.damage(0, 0, width as i32, height as i32);
        resource.presentation_time(
            (seconds >> 32) as u32,
            seconds as u32,
            presented.subsec_nanos(),
        );
        resource.ready();
        grant.pending = None;
        self.cast.paint = None;
        self.cast.next = Some(Instant::now() + PERIOD);
    }
}
