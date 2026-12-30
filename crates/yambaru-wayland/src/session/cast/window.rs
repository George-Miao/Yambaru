//! The portal sees numbered, public presentations, never desktop clients or
//! their titles. A number can be recycled. A listing cannot.

use std::collections::BTreeMap;
use std::mem;

use wayland_protocols::ext::foreign_toplevel_list::v1::server::ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1 as Handle;
use wayland_protocols::ext::foreign_toplevel_list::v1::server::ext_foreign_toplevel_list_v1::{self as list, ExtForeignToplevelListV1 as List};
use wayland_protocols::ext::image_capture_source::v1::server::ext_foreign_toplevel_image_capture_source_manager_v1::{self as windows, ExtForeignToplevelImageCaptureSourceManagerV1 as Windows};
use wayland_server::backend::ClientId;
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};
use yambaru_core::WindowId;
use yambaru_core::control::{Lifetime, Role};

use super::{Source, State, display::Peer, paint, server};
use crate::session::scene::{Layer, mapped_under};
use crate::session::shell;

// The chooser returns one byte. A vacant slot can admit a later root, but
// never redirect any of the choices the broker has already offered.
const LIMIT: usize = 256;

pub(super) fn advertise(display: &DisplayHandle) {
    display.create_global::<State, List, _>(1, ());
    display.create_global::<State, Windows, _>(1, ());
}

#[derive(Default)]
pub(super) struct Catalog {
    serial: u64,
    lists: Vec<List>,
    shown: BTreeMap<WindowId, Entry>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Selection {
    pub(super) lifetime: Lifetime,
    head: usize,
    serial: u64,
}

struct Entry {
    choice: Selection,
    handles: Vec<Handle>,
    seen: bool,
}

fn candidate(state: &State, layer: &Layer) -> Option<(Lifetime, usize)> {
    let lifetime = layer.lifetime?;
    let head = layer.output?;
    let root = shell::top(&layer.window).wl_surface();
    // A clipped root can be visible entirely through its subsurfaces.
    // Popups, transients and mirrors cannot stand in for the owner.
    (layer.current(state)
        && state.control()?.role(lifetime.target()) == Some(Role::Owner)
        && shell::listable(&layer.window)
        && state.space.element_location(&layer.window).is_some()
        && paint::allowed(state, layer) == Some(lifetime)
        && mapped_under(&layer.surface, root))
    .then_some((lifetime, head))
}

impl Selection {
    fn id(self) -> WindowId {
        self.lifetime.target().placement.window
    }

    fn listed(self, state: &State) -> bool {
        state
            .cast
            .windows
            .shown
            .get(&self.id())
            .is_some_and(|entry| entry.choice == self)
    }

    pub(super) fn current(self, state: &State) -> bool {
        self.listed(state)
            && state.layers.iter().any(|layer| {
                layer.lifetime == Some(self.lifetime)
                    && candidate(state, layer) == Some((self.lifetime, self.head))
            })
    }
}

impl Entry {
    fn send(&mut self, peer: &Peer, list: &List) {
        let Ok(handle) =
            peer.client
                .create_resource::<Handle, _, State>(&peer.display, 1, self.choice)
        else {
            return;
        };
        list.toplevel(&handle);
        handle.identifier(format!("w{}", self.choice.serial));
        // Match the number used by desktop accessibility announcements.
        handle.title(format!("Window {}", u64::from(self.choice.id().slot()) + 1));
        handle.app_id(String::new());
        handle.done();
        self.handles.push(handle);
    }

    fn close(&mut self) {
        for handle in self.handles.drain(..) {
            handle.closed();
        }
    }
}

impl Catalog {
    pub(super) fn clear(&mut self) {
        self.lists.clear();
        self.shown.clear();
    }

    fn refresh(&mut self, state: &State, peer: &Peer, binding: Option<&List>) {
        for entry in self.shown.values_mut() {
            entry.seen = false;
        }
        for layer in &state.layers {
            let Some((lifetime, head)) = candidate(state, layer) else {
                continue;
            };
            let id = lifetime.target().placement.window;
            if let Some(entry) = self.shown.get_mut(&id) {
                if entry.choice.lifetime == lifetime && entry.choice.head == head {
                    if !entry.seen
                        && let Some(list) = binding
                    {
                        entry.send(peer, list);
                    }
                    entry.seen = true;
                    continue;
                }
                entry.close();
                self.shown.remove(&id);
            }
            if self.lists.is_empty() || self.shown.len() == LIMIT {
                continue;
            }
            self.serial += 1;
            let mut entry = Entry {
                choice: Selection {
                    lifetime,
                    head,
                    serial: self.serial,
                },
                handles: Vec::new(),
                seen: true,
            };
            for list in &self.lists {
                entry.send(peer, list);
            }
            self.shown.insert(id, entry);
        }
        self.shown.retain(|_, entry| {
            if !entry.seen {
                entry.close();
            }
            entry.seen
        });
    }
}

impl State {
    pub(super) fn sync_windows(&mut self) {
        let Some(peer) = &self.cast.peer else {
            return;
        };
        if self.cast.windows.lists.is_empty() && self.cast.windows.shown.is_empty() {
            return;
        }
        let mut catalog = mem::take(&mut self.cast.windows);
        catalog.refresh(self, peer, None);
        self.cast.windows = catalog;
        // Both a visibility change at a flip and an immediate permission
        // change retire a window grant, even if the receiver is paused.
        if self
            .cast
            .grant
            .as_ref()
            .and_then(|grant| grant.source.window)
            .is_some_and(|choice| !choice.listed(self))
        {
            self.end_cast();
        }
    }

    fn cast_window_source(&self, client: &Client, handle: &Handle) -> Option<Source> {
        let choice = *handle.data::<Selection>()?;
        if !self.may_choose(client) || !choice.current(self) {
            return None;
        }
        let head = self.heads.iter().find(|head| head.id == choice.head)?;
        let mut source = Source::new(self, head)?;
        source.window = Some(choice);
        Some(source)
    }
}

impl GlobalDispatch<List, ()> for State {
    fn can_view(client: Client, _: &()) -> bool {
        server::is_portal(&client)
    }

    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        client: &Client,
        id: New<List>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        let list = init.init(id, ());
        let Some(peer) = state.cast.peer.as_ref().filter(|peer| peer.owns(client)) else {
            list.finished();
            return;
        };
        let mut catalog = mem::take(&mut state.cast.windows);
        catalog.lists.push(list.clone());
        catalog.refresh(state, peer, Some(&list));
        state.cast.windows = catalog;
    }
}

impl Dispatch<List, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        list: &List,
        request: list::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let list::Request::Stop = request
            && let Some(index) = state
                .cast
                .windows
                .lists
                .iter()
                .position(|item| item == list)
        {
            state.cast.windows.lists.swap_remove(index);
            list.finished();
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, list: &List, _: &()) {
        state.cast.windows.lists.retain(|item| item != list);
    }
}

impl Dispatch<Handle, Selection> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &Handle,
        _: <Handle as Resource>::Request,
        _: &Selection,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(state: &mut Self, _: ClientId, handle: &Handle, choice: &Selection) {
        if let Some(entry) = state.cast.windows.shown.get_mut(&choice.id()) {
            entry.handles.retain(|item| item != handle);
        }
    }
}

impl GlobalDispatch<Windows, ()> for State {
    fn can_view(client: Client, _: &()) -> bool {
        server::is_portal(&client)
    }

    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        id: New<Windows>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(id, ());
    }
}

impl Dispatch<Windows, ()> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        _: &Windows,
        request: windows::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let windows::Request::CreateSource {
            source,
            toplevel_handle,
        } = request
        {
            init.init(source, state.cast_window_source(client, &toplevel_handle));
        }
    }
}
