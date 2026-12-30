//! XDG updates set_app_id immediately. Keep the exact ID of the last applied
//! root and the pending transaction. Placement only sees the bounded selector;
//! capture must honor every restrictive ID, including the live role.

use std::cell::{Ref, RefCell};
use std::mem;

use smithay::desktop::Window;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::{SurfaceData, with_states};
use smithay::wayland::shell::xdg::XdgToplevelSurfaceData;

use super::shell::top;

#[derive(Default)]
pub(super) struct App {
    id: String,
    pub revision: u64,
    next: Next,
}

#[derive(Default)]
enum Next {
    #[default]
    Idle,
    Same,
    Change(String),
}

impl App {
    // A newer commit can supersede a buffer still waiting on an acquire
    // fence. Retain only its ID, without copying on ordinary frame commits.
    fn latch(&mut self, id: &str) {
        if self.id == id {
            self.next = Next::Same;
        } else if let Next::Change(next) = &mut self.next {
            if next != id {
                id.clone_into(next);
            }
        } else {
            self.next = Next::Change(id.to_owned());
        }
    }

    pub fn selector(&self) -> &str {
        if self.id.len() <= 255 { &self.id } else { "" }
    }

    pub fn private(&self, apps: &[String]) -> bool {
        apps.contains(&self.id) || matches!(&self.next, Next::Change(id) if apps.contains(id))
    }

    pub fn waiting(&self) -> bool {
        !matches!(self.next, Next::Idle)
    }

    fn apply(&mut self) -> bool {
        let Next::Change(id) = mem::take(&mut self.next) else {
            return false;
        };
        self.id = id;
        self.revision += 1;
        true
    }
}

pub(super) fn latch(surface: &WlSurface) {
    with_states(surface, |data| {
        let Some(role) = data.data_map.get::<XdgToplevelSurfaceData>() else {
            return;
        };
        let role = role.lock().unwrap();
        data.data_map
            .get_or_insert(RefCell::<App>::default)
            .borrow_mut()
            .latch(role.app_id.as_deref().unwrap_or_default());
    });
}

pub(super) fn discard(surface: &WlSurface) {
    with_states(surface, |data| {
        if let Some(app) = data.data_map.get::<RefCell<App>>() {
            app.borrow_mut().next = Next::Idle;
        }
    });
}

pub(super) fn apply(window: &Window) -> bool {
    with_states(top(window).wl_surface(), |data| {
        data.data_map
            .get::<RefCell<App>>()
            .expect("latched toplevel")
            .borrow_mut()
            .apply()
    })
}

pub(super) fn current(data: &SurfaceData) -> Option<Ref<'_, App>> {
    Some(data.data_map.get::<RefCell<App>>()?.borrow())
}

// A named input grant requires agreement between the visible identity,
// any commit waiting on a fence, and the live role.
pub(super) fn matches(surface: &WlSurface, id: &str) -> bool {
    with_states(surface, |data| {
        current(data).is_some_and(|app| app.id == id && !matches!(app.next, Next::Change(_)))
            && data
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .is_some_and(|role| role.lock().unwrap().app_id.as_deref() == Some(id))
    })
}

pub(super) fn committed<T>(window: &Window, read: impl FnOnce(&str) -> Option<T>) -> Option<T> {
    with_states(top(window).wl_surface(), |data| {
        read(current(data)?.selector())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_waiting_root_can_only_tighten_capture_permission() {
        let mut app = App::default();
        let protected = ["vault".to_owned()];
        app.latch("editor");
        app.apply();
        app.latch("vault");
        assert!(app.private(&protected));
        assert_eq!(app.selector(), "editor");
        app.apply();
        app.latch("editor");
        assert!(app.private(&protected));
        assert_eq!(app.selector(), "vault");
        app.apply();
        assert!(!app.private(&protected));
    }

    #[test]
    fn superseded_ids_never_change_the_visible_match_or_restart_the_budget() {
        let mut app = App::default();
        app.latch("editor");
        assert!(app.apply());
        let original = app.revision;
        app.latch("other");
        assert!(app.waiting());
        assert_eq!(app.id, "editor");
        app.latch("editor");
        assert!(!app.apply());
        assert_eq!(app.revision, original);
        assert!(!app.waiting());
        app.latch("other");
        app.latch("player");
        assert_eq!(app.id, "editor");
        assert!(app.apply());
        assert_eq!(app.id, "player");
        assert_eq!(app.revision, original + 1);
    }
}
