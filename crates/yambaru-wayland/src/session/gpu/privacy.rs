//! Capture ownership follows roles, not neighboring draws. An omitted or
//! off-output ancestor can still restrict all of its visible descendants.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use smithay::desktop::Window;
use smithay::wayland::compositor::{get_parent, with_states};
use smithay::wayland::shell::xdg::XdgToplevelSurfaceData;
use wayland_server::Resource;
use wayland_server::protocol::wl_surface::WlSurface;

use super::super::{app, buffer, server, shell, subsurface};
use super::{Session, State};

// An export can still be waiting on a GPU read or an encoder after the
// displayed frame has changed. Follow its actual public roots and overlays,
// not the next presentation or every application on the desktop.
#[derive(Debug, Default)]
pub(super) struct Sources {
    windows: Vec<u64>,
    overlays: Vec<Node>,
}

#[derive(Clone, Debug)]
pub(super) struct Node {
    surface: wayland_server::Weak<WlSurface>,
    role: Option<u64>,
    mapping: u64,
}

impl Node {
    // A clipped root can own visible descendants. Retain the original
    // ancestry, never a pointer position, texture or strong client handle.
    pub(super) fn path(surface: &WlSurface) -> impl Iterator<Item = Self> {
        std::iter::successors(Some(surface.clone()), get_parent).map(|node| {
            with_states(&node, |data| Self {
                surface: node.downgrade(),
                role: subsurface::role(data),
                mapping: buffer::mapping(data).expect("sampled overlay tree"),
            })
        })
    }

    pub(super) fn current(&self) -> Option<WlSurface> {
        let surface = self.surface.upgrade().ok()?;
        with_states(&surface, |data| {
            subsurface::visible(data)
                && subsurface::role(data) == self.role
                && buffer::mapping(data) == Some(self.mapping)
        })
        .then_some(surface)
    }
}

impl Sources {
    pub(super) fn window(&mut self, key: u64) {
        if self.windows.last() != Some(&key) {
            self.windows.push(key);
        }
    }

    pub(super) fn overlay(&mut self, path: impl IntoIterator<Item = Node>) {
        self.overlays.extend(path);
    }

    fn permitted(&self, state: &State) -> bool {
        self.windows
            .iter()
            .all(|id| state.public_window(*id).is_some())
            && self.overlays.iter().all(|node| {
                node.current()
                    .is_some_and(|surface| node.role.is_some() || !state.private_overlay(&surface))
            })
    }
}

/// Authority for the public contributors to one SDR file. Keep this on
/// the session thread through encoding and check it just before linking.
#[derive(Clone, Debug)]
pub struct ExportPermit(Rc<RefCell<Option<Sources>>>);

// The encoder owns the last strong reference. Dropping it frees the source
// list even when no more requests or policy changes ever arrive.
#[derive(Default)]
pub(in crate::session) struct ExportWatch(Weak<RefCell<Option<Sources>>>);

impl ExportWatch {
    pub(super) fn issue(&mut self) -> ExportPermit {
        if let Some(prior) = self.0.upgrade() {
            prior.take();
        }
        let permit = ExportPermit(Rc::new(RefCell::new(Some(Sources::default()))));
        self.0 = Rc::downgrade(&permit.0);
        permit
    }
}

impl ExportPermit {
    pub(super) fn record(&self, sources: Sources) {
        if let Some(watched) = self.0.borrow_mut().as_mut() {
            *watched = sources;
        }
    }

    pub(super) fn revoke(&self) {
        self.0.take();
    }

    pub(super) fn check(&self, state: &State) -> bool {
        if self
            .0
            .borrow()
            .as_ref()
            .is_some_and(|sources| sources.permitted(state))
        {
            return true;
        }
        self.revoke();
        false
    }

    /// Source permission is in addition to connector, lock and profile checks.
    pub fn current(&self, session: &Session) -> bool {
        self.check(&session.state)
    }
}

impl State {
    // Run on the role event itself. A second request in the very same
    // Wayland dispatch can remove the restriction before the next poll.
    pub(in crate::session) fn recheck_export(&self) {
        if let Some(grant) = self.export_watch.0.upgrade() {
            ExportPermit(grant).check(self);
        }
    }
}

// A privileged peer can provide an ordinary-looking toplevel or cursor too.
// The connection's original authority, not just its active role, matters.
fn protected(surface: &WlSurface) -> bool {
    !surface.client().as_ref().is_some_and(server::is_ordinary)
}

impl State {
    pub(in crate::session) fn public_window(&self, key: u64) -> Option<&Window> {
        let (window, _) = self
            .windows
            .iter()
            .find(|(window, _)| shell::key(window) == key)?;
        (self.space.element_location(window).is_some() && !self.private_window(window))
            .then_some(window)
    }

    pub(in crate::session) fn transient_window(&self, window: &Window) -> bool {
        let root = window.toplevel().unwrap().wl_surface();
        !root.is_alive()
            || with_states(root, |data| {
                data.data_map
                    .get::<XdgToplevelSurfaceData>()
                    .is_none_or(|role| role.lock().unwrap().parent.is_some())
            })
    }

    pub(in crate::session) fn private_window(&self, window: &Window) -> bool {
        self.private_for(window, &self.graphics.private_apps)
    }

    pub(in crate::session) fn private_for(&self, window: &Window, apps: &[String]) -> bool {
        let root = window.toplevel().unwrap().wl_surface();
        if protected(root) {
            return true;
        }
        if apps.is_empty() {
            return false;
        }
        // Popup and subsurface layers carry their owning toplevel even when
        // the root is clipped. Follow transient parents outside that stack.
        let mut root = root.clone();
        for _ in 0..self.windows.len() {
            if !root.is_alive() {
                return true;
            }
            let parent = with_states(&root, |data| {
                let role = data
                    .data_map
                    .get::<XdgToplevelSurfaceData>()?
                    .lock()
                    .unwrap();
                // A change of live metadata can tighten privacy immediately,
                // never release pixels still owned by a protected commit.
                if role.app_id.as_ref().is_some_and(|id| apps.contains(id))
                    || app::current(data).is_some_and(|app| app.private(apps))
                {
                    return None;
                }
                Some(role.parent.clone())
            });
            match parent {
                Some(Some(next)) => root = next,
                Some(None) => return false,
                None => return true,
            }
        }
        // A malformed chain cannot authorize pixels.
        true
    }

    pub(in crate::session) fn private_overlay(&self, surface: &WlSurface) -> bool {
        if protected(surface) {
            return true;
        }
        if self.graphics.private_apps.is_empty() {
            return false;
        }
        // A cursor or drag icon belongs to the client that supplied it, not
        // to the window currently underneath. Neither role has an app id;
        // ambiguous ownership must not expose a protected window's pixels.
        let mut known = false;
        for (window, _) in &self.windows {
            let root = window.toplevel().unwrap().wl_surface();
            if surface.id().same_client_as(&root.id()) {
                if self.private_window(window) {
                    return true;
                }
                known = true;
            }
        }
        !known
    }
}
