//! Copy-only XDND sources. A matching selection owner and a live, forwarded
//! primary press are both required before a native drag can begin.

use std::os::fd::{AsFd, BorrowedFd};
use std::time::Instant;

use rustix::event::PollFlags;
use smithay_client_toolkit::data_device_manager::WritePipe;
use wayland_client::protocol::wl_data_device_manager::DndAction;
use wayland_client::protocol::wl_data_source::{Event, WlDataSource};
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Proxy, WEnum};
use xcb::{Xid, x, xfixes};

use super::writer::Writer;
use super::{Endpoint, FINISH_TIMEOUT, URI, owns_selection, property, same_client};
use crate::RealServerState;
use crate::xstate::XState;

pub(in crate::xstate) struct Outgoing {
    origin: (x::Window, u32),
    owner: x::Window,
    // Enter is not sufficient. The source must explicitly propose Copy.
    entered: bool,
    source: Option<(WlDataSource, WlSurface)>,
    accepted: bool,
    dropped: bool,
    timestamp: Option<u32>,
    transfer: Transfer,
    deadline: Option<Instant>,
}

enum Transfer {
    Idle,
    Pending(WritePipe),
    Converting(Endpoint, WritePipe),
    Writing(Writer, x::GetPropertyReply),
    Delivered,
}

impl Drop for Outgoing {
    fn drop(&mut self) {
        if let Some((source, _)) = self.source.take()
            && source.is_alive()
        {
            source.destroy();
        }
    }
}

impl Outgoing {
    pub(super) fn wait(&self) -> (Option<(BorrowedFd<'_>, PollFlags)>, Option<Instant>) {
        let pipe = match &self.transfer {
            // No payload yet. Even without POLLOUT, poll reports a lost
            // reader. Do not pin the selection until the owner replies.
            Transfer::Converting(_, pipe) => Some((pipe.as_fd(), PollFlags::empty())),
            Transfer::Writing(writer, _) => Some((writer.as_fd(), PollFlags::OUT)),
            _ => None,
        };
        (pipe, self.deadline)
    }

    pub(super) fn live(&self, state: &RealServerState) -> bool {
        if !self.dropped && state.drag_origin() != Some(self.origin) {
            return false;
        }
        self.source.as_ref().is_none_or(|(source, surface)| {
            source.is_alive()
                && state
                    .drop_target(surface)
                    .is_some_and(|(window, ..)| window == self.origin.0)
        })
    }
}

impl XState {
    pub(in crate::xstate) fn init_drop_proxy(&self) {
        let proxy = self.drop_proxy;
        let mask = xfixes::SelectionEventMask::SET_SELECTION_OWNER
            | xfixes::SelectionEventMask::SELECTION_WINDOW_DESTROY
            | xfixes::SelectionEventMask::SELECTION_CLIENT_CLOSE;
        // This belongs to the XWM, not an application. It must never become a
        // toplevel, take focus, redirect ordinary input or cover an X target.
        self.connection
            .send_and_check_request(&x::CreateWindow {
                depth: 0,
                wid: proxy,
                parent: self.root,
                x: 0,
                y: 0,
                width: 1,
                height: 1,
                border_width: 0,
                class: x::WindowClass::InputOnly,
                visual: x::COPY_FROM_PARENT,
                value_list: &[x::Cw::OverrideRedirect(true)],
            })
            .unwrap();
        self.connection
            .send_and_check_request(&x::ChangeProperty {
                mode: x::PropMode::Replace,
                window: proxy,
                property: self.atoms.dnd_aware,
                r#type: x::ATOM_ATOM,
                data: &[5u32],
            })
            .unwrap();
        self.connection
            .send_and_check_request(&xfixes::SelectSelectionInput {
                window: self.root,
                selection: self.atoms.dnd_selection,
                event_mask: mask,
            })
            .unwrap();
    }

    fn arm_export(&mut self, state: &mut RealServerState, owner: x::Window) {
        self.end_export(state, false);
        let Some(origin) = state.drag_origin() else {
            return;
        };
        if self.incoming.is_some()
            || !same_client(&self.connection, origin.0, owner)
            || !owns_selection(&self.connection, self.atoms.dnd_selection, owner)
        {
            return;
        }
        let Ok(size) =
            self.connection
                .wait_for_reply(self.connection.send_request(&x::GetGeometry {
                    drawable: x::Drawable::Window(self.root),
                }))
        else {
            return;
        };
        if self
            .connection
            .send_and_check_request(&x::ConfigureWindow {
                window: self.drop_proxy,
                value_list: &[
                    x::ConfigWindow::Width(size.width().into()),
                    x::ConfigWindow::Height(size.height().into()),
                    x::ConfigWindow::StackMode(x::StackMode::Below),
                ],
            })
            .is_err()
            || self
                .connection
                .send_and_check_request(&x::MapWindow {
                    window: self.drop_proxy,
                })
                .is_err()
        {
            return;
        }
        self.outgoing = Some(Outgoing {
            owner,
            origin,
            entered: false,
            source: None,
            accepted: false,
            dropped: false,
            timestamp: None,
            transfer: Transfer::Idle,
            deadline: None,
        });
    }

    pub(super) fn export_event(&mut self, event: &xcb::Event, state: &mut RealServerState) -> bool {
        if let xcb::Event::XFixes(xfixes::Event::SelectionNotify(e)) = event
            && e.selection() == self.atoms.dnd_selection
        {
            if self.incoming.is_some() {
                return true;
            }
            if e.subtype() == xfixes::SelectionEvent::SetSelectionOwner
                && e.owner() != x::WINDOW_NONE
            {
                self.arm_export(state, e.owner());
            } else {
                self.end_export(state, false);
            }
            return true;
        }
        let xcb::Event::X(event) = event else {
            return false;
        };
        match event {
            // The root's SubstructureNotify feed also contains our own
            // InputOnly window. Never pass it to the XDG window mapper.
            x::Event::CreateNotify(e) if e.window() == self.drop_proxy => {}
            x::Event::MapNotify(e) if e.window() == self.drop_proxy => {}
            x::Event::ConfigureNotify(e) if e.window() == self.drop_proxy => {}
            x::Event::UnmapNotify(e) if e.window() == self.drop_proxy => {}
            x::Event::ClientMessage(e) if e.window() == self.drop_proxy => {
                if let x::ClientMessageData::Data32(data) = e.data() {
                    self.export_message(state, e.r#type(), data);
                }
            }
            x::Event::SelectionNotify(e) if e.selection() == self.atoms.dnd_selection => {
                self.export_property(state, e);
            }
            _ => return false,
        }
        true
    }

    fn export_message(&mut self, state: &mut RealServerState, kind: x::Atom, data: [u32; 5]) {
        let Some(drag) = &mut self.outgoing else {
            return;
        };
        if data[0] != drag.owner.resource_id() {
            return;
        }
        if kind == self.atoms.dnd_enter && drag.source.is_none() {
            let supported = if data[1] & 1 == 0 {
                data[2..].contains(&self.atoms.dnd_uri.resource_id())
            } else {
                property::offers(
                    &self.connection,
                    drag.owner,
                    self.atoms.dnd_types,
                    self.atoms.dnd_uri,
                )
            };
            drag.entered = (data[1] >> 24) >= 3 && supported;
        } else if kind == self.atoms.dnd_position {
            if drag.dropped {
                return;
            }
            if !drag.entered || data[4] != self.atoms.dnd_copy.resource_id() {
                if drag.source.is_some() {
                    self.end_export(state, false);
                } else {
                    self.send_status();
                }
                return;
            }
            if drag.source.is_none() {
                if !owns_selection(&self.connection, self.atoms.dnd_selection, drag.owner)
                    || !same_client(&self.connection, drag.origin.0, drag.owner)
                {
                    self.end_export(state, false);
                    return;
                }
                drag.source = state.start_export(drag.origin);
            }
            self.send_status();
        } else if kind == self.atoms.dnd_leave {
            if drag.source.is_some() {
                self.end_export(state, false);
            } else {
                drag.entered = false;
            }
        } else if kind == self.atoms.dnd_drop && drag.timestamp.is_none() {
            // Even a rejected XdndDrop requires a final XdndFinished,
            // not another hover status. It cannot authorize a conversion.
            drag.timestamp = Some(data[2]);
            if !drag.dropped || !drag.accepted {
                self.end_export(state, false);
                return;
            }
            self.convert_export(state);
        }
    }

    fn send_status(&self) {
        let Some(drag) = &self.outgoing else {
            return;
        };
        let action = if drag.accepted {
            self.atoms.dnd_copy.resource_id()
        } else {
            0
        };
        self.proxy_reply(
            drag.owner,
            self.atoms.dnd_status,
            [2 | u32::from(drag.accepted), 0, 0, action],
        );
    }

    fn proxy_reply(&self, owner: x::Window, atom: x::Atom, params: [u32; 4]) {
        let [a, b, c, d] = params;
        let data = x::ClientMessageData::Data32([self.drop_proxy.resource_id(), a, b, c, d]);
        let _ = self.connection.send_and_check_request(&x::SendEvent {
            propagate: false,
            destination: x::SendEventDest::Window(owner),
            event_mask: x::EventMask::empty(),
            event: &x::ClientMessageEvent::new(owner, atom, data),
        });
    }

    pub(super) fn source_event(
        &mut self,
        state: &mut RealServerState,
        source: WlDataSource,
        event: Event,
    ) {
        let Some(drag) = self
            .outgoing
            .as_mut()
            .filter(|drag| drag.source.as_ref().is_some_and(|(id, _)| id == &source))
        else {
            return;
        };
        match event {
            Event::Action { dnd_action } if !drag.dropped => {
                drag.accepted = dnd_action == WEnum::Value(DndAction::Copy);
                self.send_status();
            }
            Event::DndDropPerformed if !drag.dropped => {
                drag.dropped = true;
                drag.deadline = Some(Instant::now() + FINISH_TIMEOUT);
                if !drag.accepted {
                    self.end_export(state, false);
                } else {
                    state.release_export(drag.origin.1);
                }
            }
            Event::Send { mime_type, fd }
                if drag.dropped
                    && drag.accepted
                    && mime_type == URI
                    && matches!(drag.transfer, Transfer::Idle) =>
            {
                drag.transfer = Transfer::Pending(fd.into());
                self.convert_export(state);
            }
            Event::Cancelled => self.end_export(state, false),
            Event::DndFinished => {
                let success = matches!(drag.transfer, Transfer::Delivered);
                self.end_export(state, success);
            }
            _ => {}
        }
    }

    fn convert_export(&mut self, state: &mut RealServerState) {
        let Some(drag) = &mut self.outgoing else {
            return;
        };
        let Some(time) = drag.timestamp else {
            return;
        };
        if !matches!(drag.transfer, Transfer::Pending(_)) {
            return;
        }
        let Some(requestor) = Endpoint::new(&self.connection, self.wm_window) else {
            self.end_export(state, false);
            return;
        };
        if !owns_selection(&self.connection, self.atoms.dnd_selection, drag.owner)
            || self
                .connection
                .send_and_check_request(&x::ConvertSelection {
                    requestor: requestor.id,
                    selection: self.atoms.dnd_selection,
                    target: self.atoms.dnd_uri,
                    property: self.atoms.dnd_payload,
                    time,
                })
                .is_err()
        {
            self.end_export(state, false);
            return;
        }
        let Transfer::Pending(pipe) = std::mem::replace(&mut drag.transfer, Transfer::Idle) else {
            unreachable!()
        };
        drag.transfer = Transfer::Converting(requestor, pipe);
    }

    fn export_property(&mut self, state: &mut RealServerState, e: &x::SelectionNotifyEvent) {
        let Some(drag) = &mut self.outgoing else {
            return;
        };
        if !matches!(&drag.transfer, Transfer::Converting(requestor,_) if requestor.id == e.requestor())
            || e.target() != self.atoms.dnd_uri
            || Some(e.time()) != drag.timestamp
        {
            return;
        }
        let Transfer::Converting(requestor, pipe) =
            std::mem::replace(&mut drag.transfer, Transfer::Idle)
        else {
            unreachable!()
        };
        if e.property() == self.atoms.dnd_payload
            && owns_selection(&self.connection, self.atoms.dnd_selection, drag.owner)
            && let Some(reply) = property::receive(
                &self.connection,
                requestor.id,
                e.property(),
                self.atoms.dnd_uri,
            )
            && let Ok(writer) = Writer::new(pipe)
        {
            drag.transfer = Transfer::Writing(writer, reply);
            self.progress_export(state);
        } else {
            self.end_export(state, false);
        }
    }

    pub(super) fn progress_export(&mut self, state: &mut RealServerState) {
        let Some(drag) = &mut self.outgoing else {
            return;
        };
        if !drag.live(state) || drag.deadline.is_some_and(|end| Instant::now() >= end) {
            self.end_export(state, false);
            return;
        }
        let Transfer::Writing(writer, reply) = &mut drag.transfer else {
            return;
        };
        match writer.progress(reply.value::<u8>()) {
            Ok(true) => drag.transfer = Transfer::Delivered,
            Ok(false) => {}
            Err(_) => self.end_export(state, false),
        }
    }

    pub(super) fn end_export(&mut self, state: &mut RealServerState, success: bool) {
        let Some(drag) = self.outgoing.take() else {
            return;
        };
        if drag.timestamp.is_some() {
            let action = if success {
                self.atoms.dnd_copy.resource_id()
            } else {
                0
            };
            self.proxy_reply(
                drag.owner,
                self.atoms.dnd_finished,
                [u32::from(success), action, 0, 0],
            );
        } else if drag.source.is_some() {
            self.proxy_reply(drag.owner, self.atoms.dnd_status, [2, 0, 0, 0]);
        }
        if drag.source.is_some() {
            state.release_export(drag.origin.1);
        }
        let _ = self.connection.send_and_check_request(&x::UnmapWindow {
            window: self.drop_proxy,
        });
    }
}
