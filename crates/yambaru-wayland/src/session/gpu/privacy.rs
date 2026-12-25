//! Capture ownership follows roles, not neighboring draws. An omitted or
//! off-output ancestor can still restrict all of its visible descendants.

use smithay::desktop::Window;
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::XdgToplevelSurfaceData;
use wayland_server::Resource;
use wayland_server::protocol::wl_surface::WlSurface;

use super::State;

impl State {
    pub(super) fn private_window(&self, window: &Window) -> bool {
        let apps = &self.graphics.private_apps;
        if apps.is_empty() {
            return false;
        }
        // Popup and subsurface layers carry their owning toplevel even when
        // the root is clipped. Follow transient parents outside that stack.
        let mut root = window.toplevel().unwrap().wl_surface().clone();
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
                if role.app_id.as_ref().is_some_and(|app| apps.contains(app)) {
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

    pub(super) fn private_overlay(&self, surface: &WlSurface) -> bool {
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
