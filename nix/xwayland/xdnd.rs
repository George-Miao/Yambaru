//! Accept copy-only URI offers on a live rootless X11 window. The Wayland
//! seat supplies both the destination and the drop; X messages alone never
//! authorize reading a native offer.

mod body;
mod outgoing;
mod property;
mod writer;

use std::os::fd::{AsFd, BorrowedFd};
use std::rc::Rc;
use std::time::{Duration, Instant};

pub(super) use outgoing::Outgoing;
use rustix::event::{PollFlags, Timespec};
use smithay_client_toolkit::data_device_manager::data_offer::DragOffer;
use wayland_client::Proxy;
use wayland_client::protocol::wl_data_device_manager::DndAction;
use wayland_client::protocol::wl_data_source::{self, WlDataSource};
use xcb::{Xid, res, x};

use self::body::Body;
use super::{WindowDims, XState};
use crate::RealServerState;

pub(crate) const URI: &str = "text/uri-list";
const FINISH_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) enum Message {
    Enter(DragOffer),
    Motion(DragOffer),
    Drop(DragOffer),
    Leave,
    Source(WlDataSource, wl_data_source::Event),
}

// Property data arrives separately from SelectionNotify. Give each
// conversion its own requestor, just as each visit gets its own XDND
// source. A delayed owner can address neither the next property nor the
// next recipient even when the proxy, application and MIME type match.
struct Endpoint {
    connection: Rc<xcb::Connection>,
    id: x::Window,
}

impl Endpoint {
    fn new(connection: &Rc<xcb::Connection>, parent: x::Window) -> Option<Self> {
        let id = connection.generate_id();
        connection
            .send_and_check_request(&x::CreateWindow {
                depth: 0,
                wid: id,
                parent,
                x: 0,
                y: 0,
                width: 1,
                height: 1,
                border_width: 0,
                class: x::WindowClass::InputOnly,
                visual: x::COPY_FROM_PARENT,
                value_list: &[],
            })
            .ok()?;
        Some(Self {
            connection: connection.clone(),
            id,
        })
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        // Destroying our own window also releases its selection without
        // disturbing any replacement owner.
        let _ = self
            .connection
            .send_and_check_request(&x::DestroyWindow { window: self.id });
    }
}

pub(super) struct Incoming {
    source: Endpoint,
    target: x::Window,
    version: u32,
    offer: DragOffer,
    feedback: Feedback,
    phase: Phase,
    deadline: Option<Instant>,
}

enum Phase {
    Hover,
    Dropped,
    Reading { request: Request, body: Body },
    Delivered,
}

#[derive(Clone, Copy)]
struct Request {
    window: x::Window,
    property: x::Atom,
    selection: x::Atom,
    target: x::Atom,
    time: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Position {
    coords: u32,
    time: u32,
}

impl Position {
    fn new(dims: WindowDims, scale: f64, x: f64, y: f64, time: Option<u32>) -> Option<Self> {
        let axis = |origin: i16, offset: f64| {
            let pos = f64::from(origin) + (offset * scale).floor();
            (0.0..=f64::from(u16::MAX))
                .contains(&pos)
                .then_some(pos as u32)
        };
        Some(Self {
            coords: (axis(dims.x, x)? << 16) | axis(dims.y, y)?,
            time: time.unwrap_or(x::CURRENT_TIME),
        })
    }
}

// XdndStatus has no serial. Only one position may be awaiting a reply.
// Keep the most recent motion while waiting and ignore superseded feedback.
#[derive(Default)]
struct Feedback {
    waiting: bool,
    next: Option<Position>,
    accepted: bool,
}

impl Feedback {
    fn motion(&mut self, position: Position) -> bool {
        if self.waiting {
            self.next = Some(position);
            return false;
        }
        self.waiting = true;
        true
    }

    fn status(&mut self, accepted: bool) -> Option<Position> {
        if let Some(next) = self.next.take() {
            return Some(next);
        }
        self.waiting = false;
        self.accepted = accepted;
        None
    }
}

impl XState {
    pub(crate) fn drop_wait(&self) -> (Option<(BorrowedFd<'_>, PollFlags)>, Option<Timespec>) {
        // Both directions use the same XdndSelection. There is only one
        // active transfer, and the pipe lives no longer than its phase.
        let (pipe, deadline) = if let Some(drop) = &self.incoming {
            let pipe = match &drop.phase {
                Phase::Reading { body, .. } => Some((body.as_fd(), PollFlags::IN)),
                _ => None,
            };
            (pipe, drop.deadline)
        } else if let Some(drag) = &self.outgoing {
            drag.wait()
        } else {
            return (None, None);
        };
        let timeout = deadline.map(|end| {
            let left = end.saturating_duration_since(Instant::now());
            Timespec {
                tv_sec: left.as_secs() as _,
                tv_nsec: left.subsec_nanos().into(),
            }
        });
        (pipe, timeout)
    }

    pub(crate) fn receiver_gone(&mut self, state: &mut RealServerState) {
        self.end_export(state, false);
    }

    pub(crate) fn drop_target_live(&self, state: &RealServerState) -> bool {
        self.outgoing.as_ref().is_none_or(|drag| drag.live(state))
            && self.incoming.as_ref().is_none_or(|drop| {
                drop.offer.inner().is_alive()
                    && state
                        .drop_target(&drop.offer.surface)
                        .is_some_and(|(window, ..)| window == drop.target)
            })
    }

    pub(super) fn pump_drops(&mut self, state: &mut RealServerState) {
        while let Some(event) = state.next_drop() {
            match event {
                Message::Source(source, event) => self.source_event(state, source, event),
                Message::Enter(offer) => {
                    if self.outgoing.is_some()
                        || self.incoming.as_ref().is_some_and(|d| d.offer.dropped)
                    {
                        // Only one XdndSelection can exist. A new drag cannot
                        // displace an accepted transfer, even during its read.
                        if offer.inner().is_alive() {
                            feedback(&offer, false);
                        }
                    } else {
                        self.end_drop(false);
                        self.begin_drop(state, offer);
                    }
                }
                Message::Motion(offer) => {
                    if self.incoming.as_ref().is_some_and(|d| d.offer == offer) {
                        self.position(state, offer);
                    }
                }
                Message::Leave => {
                    // A leave normally follows a valid drop before the bytes
                    // arrive. SCTK has already destroyed a hover-only offer.
                    if self.incoming.as_ref().is_some_and(|d| !d.offer.dropped) {
                        self.end_drop(false);
                    }
                }
                Message::Drop(offer) => {
                    if let Some(drop) = self.incoming.as_mut().filter(|d| d.offer == offer) {
                        drop.offer = offer;
                        drop.deadline = Some(Instant::now() + FINISH_TIMEOUT);
                        self.submit_drop();
                    } else if offer.inner().is_alive() {
                        offer.destroy();
                    }
                }
            }
        }
        if !self.drop_target_live(state) || self.drop_timed_out() {
            self.end_drop(false);
        }
        self.progress_export(state);
    }

    // The X connection has already gone away. Destroy and flush while the
    // Wayland connection is still alive so an accepted source gets cancelled.
    pub(crate) fn abandon_drop(&mut self, state: &mut RealServerState) {
        let end = Instant::now() + Duration::from_millis(100);
        // Make room for the destroy request even if both the kernel socket
        // and Wayland's outgoing buffer were full when the child exited.
        if state.flush_drop(end) {
            self.outgoing = None;
            if let Some(drop) = self.incoming.take()
                && drop.offer.inner().is_alive()
            {
                drop.offer.destroy();
            }
            state.confirm_drop(end);
        }
    }

    fn drop_timed_out(&self) -> bool {
        self.incoming
            .as_ref()
            .and_then(|d| d.deadline)
            .is_some_and(|end| Instant::now() >= end)
    }

    fn begin_drop(&mut self, state: &RealServerState, offer: DragOffer) {
        if !offer.inner().is_alive() || offer.inner().version() < 3 {
            return;
        }
        // Do not let wl_data_offer defaults accept a region before XdndStatus.
        feedback(&offer, false);
        if !offer.with_mime_types(|types| types.iter().any(|t| t == URI)) {
            return;
        }
        let Some((target, ..)) = state.drop_target(&offer.surface) else {
            return;
        };
        let Ok(aware) =
            self.connection
                .wait_for_reply(self.connection.send_request(&x::GetProperty {
                    window: target,
                    delete: false,
                    property: self.atoms.dnd_aware,
                    r#type: x::ATOM_ATOM,
                    long_offset: 0,
                    long_length: 1,
                }))
        else {
            return;
        };
        if aware.format() != 32 || aware.r#type() != x::ATOM_ATOM {
            return;
        }
        let Some(&version) = aware.value::<u32>().first().filter(|&&v| v >= 3) else {
            return;
        };
        let version = version.min(5);
        let Some(source) = Endpoint::new(&self.connection, self.wm_window) else {
            return;
        };
        let incoming = Incoming {
            source,
            target,
            version,
            offer: offer.clone(),
            feedback: Feedback::default(),
            phase: Phase::Hover,
            deadline: None,
        };
        let sent = self.message(
            &incoming,
            self.atoms.dnd_enter,
            [version << 24, self.atoms.dnd_uri.resource_id(), 0, 0],
        );
        self.incoming = Some(incoming);
        if sent {
            self.position(state, offer);
        } else {
            self.end_drop(false);
        }
    }

    fn position(&mut self, state: &RealServerState, offer: DragOffer) {
        let Some(drop) = &mut self.incoming else {
            return;
        };
        let Some((_, dims, scale)) = state
            .drop_target(&offer.surface)
            .filter(|(id, ..)| *id == drop.target)
        else {
            self.end_drop(false);
            return;
        };
        let Some(position) = Position::new(dims, scale, offer.x, offer.y, offer.time) else {
            self.end_drop(false);
            return;
        };
        drop.offer = offer;
        if drop.feedback.motion(position) {
            self.send_position(position);
        }
    }

    fn send_position(&mut self, position: Position) {
        let Some(drop) = &self.incoming else {
            return;
        };
        if !self.message(
            drop,
            self.atoms.dnd_position,
            [
                0,
                position.coords,
                position.time,
                self.atoms.dnd_copy.resource_id(),
            ],
        ) {
            self.end_drop(false);
        }
    }

    fn submit_drop(&mut self) {
        let Some(drop) = &mut self.incoming else {
            return;
        };
        if drop.feedback.waiting {
            return;
        }
        if !drop.feedback.accepted
            || !drop.offer.source_actions.contains(DndAction::Copy)
            || drop.offer.selected_action != DndAction::Copy
            || !drop.offer.inner().is_alive()
        {
            self.end_drop(false);
            return;
        }
        drop.phase = Phase::Dropped;
        let drop = self.incoming.as_ref().unwrap();
        let selected = self
            .connection
            .send_and_check_request(&x::SetSelectionOwner {
                owner: drop.source.id,
                selection: self.atoms.dnd_selection,
                time: x::CURRENT_TIME,
            });
        if selected.is_err()
            || !self.message(
                drop,
                self.atoms.dnd_drop,
                [0, drop.offer.time.unwrap_or(x::CURRENT_TIME), 0, 0],
            )
        {
            self.end_drop(false);
        }
    }

    fn message(&self, drop: &Incoming, kind: x::Atom, args: [u32; 4]) -> bool {
        let [a, b, c, d] = args;
        let data = x::ClientMessageData::Data32([drop.source.id.resource_id(), a, b, c, d]);
        self.connection
            .send_and_check_request(&x::SendEvent {
                propagate: false,
                destination: x::SendEventDest::Window(drop.target),
                event_mask: x::EventMask::empty(),
                event: &x::ClientMessageEvent::new(drop.target, kind, data),
            })
            .is_ok()
    }

    pub(super) fn drop_event(&mut self, event: &xcb::Event, state: &mut RealServerState) -> bool {
        if self.export_event(event, state) {
            return true;
        }
        let xcb::Event::X(event) = event else {
            return false;
        };
        if !self.drop_target_live(state) || self.drop_timed_out() {
            self.end_drop(false);
        }
        // The selection request may already be queued when an unmap, leave
        // or timeout retires its owner. Always answer the requestor.
        if let x::Event::SelectionRequest(e) = event
            && e.selection() == self.atoms.dnd_selection
        {
            self.request_drop(e);
            return true;
        }
        let Some(drop) = &self.incoming else {
            return false;
        };
        match event {
            x::Event::UnmapNotify(e) if e.window() == drop.target => {
                self.end_drop(false);
                return false;
            }
            x::Event::DestroyNotify(e)
                if e.window() == drop.target
                    || matches!(&drop.phase,
                Phase::Reading { request, .. } if request.window == e.window()) =>
            {
                self.end_drop(false);
                return false;
            }
            x::Event::ClientMessage(e) if e.window() == drop.source.id => {
                let x::ClientMessageData::Data32(data) = e.data() else {
                    return true;
                };
                if data[0] != drop.target.resource_id() {
                    return true;
                }
                let accepted = data[1] & 1 != 0;
                if e.r#type() == self.atoms.dnd_status {
                    self.status(accepted && data[4] == self.atoms.dnd_copy.resource_id());
                } else if e.r#type() == self.atoms.dnd_finished {
                    let success = matches!(drop.phase, Phase::Delivered)
                        && (drop.version < 5
                            || (accepted && data[2] == self.atoms.dnd_copy.resource_id()));
                    self.end_drop(success);
                }
            }
            x::Event::SelectionClear(e)
                if e.selection() == self.atoms.dnd_selection && e.owner() == drop.source.id =>
            {
                self.end_drop(false);
            }
            _ => return false,
        }
        true
    }

    fn status(&mut self, accepted: bool) {
        let Some(drop) = &mut self.incoming else {
            return;
        };
        if !drop.feedback.waiting {
            return;
        }
        if let Some(position) = drop.feedback.status(accepted) {
            self.send_position(position);
        } else if drop.offer.dropped {
            self.submit_drop();
        } else {
            feedback(&drop.offer, accepted);
        }
    }

    fn request_drop(&mut self, event: &x::SelectionRequestEvent) {
        let request = Request {
            window: event.requestor(),
            property: event.property(),
            target: event.target(),
            selection: event.selection(),
            time: event.time(),
        };
        let Some(drop) = self.incoming.as_ref().filter(|drop| {
            matches!(drop.phase, Phase::Dropped)
                && drop.source.id == event.owner()
                && request.property != x::ATOM_NONE
                && recipient(
                    &self.connection,
                    self.atoms.dnd_selection,
                    drop.source.id,
                    drop.target,
                    request.window,
                )
        }) else {
            request.reply(&self.connection, false);
            return;
        };
        if request.target == self.atoms.targets {
            let sent = self
                .connection
                .send_and_check_request(&x::ChangeProperty {
                    mode: x::PropMode::Replace,
                    window: request.window,
                    property: request.property,
                    r#type: x::ATOM_ATOM,
                    data: &[self.atoms.targets, self.atoms.dnd_uri],
                })
                .is_ok();
            request.reply(&self.connection, sent);
            return;
        }
        if request.target != self.atoms.dnd_uri {
            request.reply(&self.connection, false);
            return;
        }
        let body = drop
            .offer
            .receive(URI.to_string())
            .and_then(|pipe| Body::new(pipe, self.max_req_bytes));
        match body {
            Ok(body) => self.incoming.as_mut().unwrap().phase = Phase::Reading { request, body },
            Err(_) => {
                request.reply(&self.connection, false);
                self.end_drop(false);
            }
        }
    }

    pub(super) fn next_event(
        &mut self,
        state: &RealServerState,
    ) -> xcb::Result<Option<xcb::Event>> {
        if let Some(event) = self.connection.poll_for_event()? {
            return Ok(Some(event));
        }
        if !self.drop_target_live(state) || self.drop_timed_out() {
            self.end_drop(false);
            return self.connection.poll_for_event();
        }
        let Some(drop) = &mut self.incoming else {
            return Ok(None);
        };
        let Phase::Reading { request, body } = &mut drop.phase else {
            return Ok(None);
        };
        let request = *request;
        let delivered = match body.read() {
            Ok(None) => return Ok(None),
            Err(_) => false,
            Ok(Some(bytes)) => {
                // The helper can outlive the chosen window. Keep the final
                // owner and map checks, property and notification in one X
                // transaction. No client or pipe wait under the server grab.
                let connection = &*self.connection;
                let atoms = &self.atoms;
                if connection
                    .send_and_check_request(&x::GrabServer {})
                    .is_err()
                {
                    false
                } else {
                    let _release = ServerGrab(connection);
                    // The checked grab is a round trip. Dispatch anything
                    // queued before it, especially destruction followed by
                    // reuse of the very same XID. EOF remains readable.
                    if let Some(event) = connection.poll_for_queued_event()? {
                        return Ok(Some(event));
                    }
                    recipient(
                        connection,
                        atoms.dnd_selection,
                        drop.source.id,
                        drop.target,
                        request.window,
                    ) && connection
                        .send_and_check_request(&x::ChangeProperty {
                            mode: x::PropMode::Replace,
                            window: request.window,
                            property: request.property,
                            r#type: atoms.dnd_uri,
                            data: bytes,
                        })
                        .is_ok()
                        && request.reply(connection, true)
                }
            }
        };
        if delivered {
            drop.phase = Phase::Delivered;
        } else {
            self.end_drop(false);
        }
        self.connection.poll_for_event()
    }

    fn end_drop(&mut self, success: bool) {
        let Some(drop) = self.incoming.take() else {
            return;
        };
        match &drop.phase {
            Phase::Hover => {
                self.message(&drop, self.atoms.dnd_leave, [0; 4]);
            }
            Phase::Reading { request, .. } => {
                request.reply(&self.connection, false);
            }
            _ => {}
        }
        if drop.offer.inner().is_alive() {
            if drop.offer.dropped {
                if success {
                    drop.offer.finish();
                }
                drop.offer.destroy();
            } else {
                feedback(&drop.offer, false);
            }
        }
    }
}

struct ServerGrab<'a>(&'a xcb::Connection);

impl Drop for ServerGrab<'_> {
    fn drop(&mut self) {
        let _ = self.0.send_and_check_request(&x::UngrabServer {});
    }
}

impl Request {
    fn reply(self, connection: &xcb::Connection, success: bool) -> bool {
        let property = if success { self.property } else { x::ATOM_NONE };
        let event = x::SelectionNotifyEvent::new(
            self.time,
            self.window,
            self.selection,
            self.target,
            property,
        );
        connection
            .send_and_check_request(&x::SendEvent {
                propagate: false,
                destination: x::SendEventDest::Window(self.window),
                event_mask: x::EventMask::empty(),
                event: &event,
            })
            .is_ok()
    }
}

fn recipient(
    connection: &xcb::Connection,
    selection: x::Atom,
    owner: x::Window,
    target: x::Window,
    requestor: x::Window,
) -> bool {
    // An X client may leave its conversion window alive after withdrawing
    // the chosen toplevel. Its UnmapNotify may still be in XCB's queue.
    owns_selection(connection, selection, owner)
        && same_client(connection, target, requestor)
        && connection
            .wait_for_reply(connection.send_request(&x::GetWindowAttributes { window: target }))
            .is_ok_and(|reply| reply.map_state() == x::MapState::Viewable)
}

// GTK can use a separate invisible window on the destination's connection
// for conversion. Do not expose the native offer to another X11 client.
fn same_client(connection: &xcb::Connection, target: x::Window, requestor: x::Window) -> bool {
    x_client(connection, target).is_some_and(|id| x_client(connection, requestor) == Some(id))
}

fn x_client(connection: &xcb::Connection, window: x::Window) -> Option<u32> {
    if window == x::WINDOW_NONE {
        return None;
    }
    let request = res::QueryClientIds {
        specs: &[res::ClientIdSpec {
            client: window.resource_id(),
            mask: res::ClientIdMask::CLIENT_XID,
        }],
    };
    let reply = connection
        .wait_for_reply(connection.send_request(&request))
        .ok()?;
    Some(reply.ids().next()?.spec().client)
}

fn owns_selection(connection: &xcb::Connection, selection: x::Atom, owner: x::Window) -> bool {
    connection
        .wait_for_reply(connection.send_request(&x::GetSelectionOwner { selection }))
        .is_ok_and(|reply| reply.owner() == owner)
}

fn feedback(offer: &DragOffer, accepted: bool) {
    let action = if accepted {
        DndAction::Copy
    } else {
        DndAction::empty()
    };
    offer.accept_mime_type(offer.serial, accepted.then(|| URI.to_string()));
    offer.set_actions(action, action);
}

#[cfg(test)]
mod tests {
    use super::{Feedback, Position, WindowDims};

    #[test]
    fn position_scales_before_rounding_and_respects_the_root_offset() {
        let dims = WindowDims {
            x: 1280,
            y: 45,
            width: 400,
            height: 300,
        };
        let pos = Position::new(dims, 1.25, 256.85, 7.8, Some(81)).unwrap();
        assert_eq!(
            pos,
            Position {
                coords: (1601 << 16) | 54,
                time: 81
            }
        );
        assert_eq!(Position::new(dims, 1.25, 60_000., 0., None), None);
    }

    #[test]
    fn stale_acceptance_cannot_approve_the_last_motion() {
        let mut feedback = Feedback::default();
        let point = |coords| Position { coords, time: 17 };
        assert!(feedback.motion(point(1)));
        assert!(!feedback.motion(point(2)));
        assert!(!feedback.motion(point(3)));
        assert_eq!(feedback.status(true), Some(point(3)));
        assert!(feedback.waiting && !feedback.accepted);
        assert_eq!(feedback.status(false), None);
        assert!(!feedback.waiting && !feedback.accepted);
        assert!(feedback.motion(point(4)));
        assert_eq!(feedback.status(true), None);
        assert!(!feedback.waiting && feedback.accepted);
    }
}
