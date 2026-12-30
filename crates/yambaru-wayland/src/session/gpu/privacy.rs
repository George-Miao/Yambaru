//! Capture ownership follows roles, not neighboring draws. An omitted or
//! off-output ancestor can still restrict all of its visible descendants.

use smithay::desktop::Window;
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::XdgToplevelSurfaceData;
use wayland_server::Resource;
use wayland_server::protocol::wl_surface::WlSurface;

use super::super::{app, server};
use super::State;

// A privileged peer can provide an ordinary-looking toplevel or cursor too.
// The connection's original authority, not just its active role, matters.
fn protected(surface: &WlSurface) -> bool {
    !surface.client().as_ref().is_some_and(server::is_ordinary)
}

impl State {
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
        let root = window.toplevel().unwrap().wl_surface();
        if protected(root) {
            return true;
        }
        let apps = &self.graphics.private_apps;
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
