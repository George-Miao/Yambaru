//! XDG updates the role immediately on set_app_id. Placement, appearance and
//! hidden-frame policy follow the ID of the last applied root commit instead.

use std::cell::{Ref, RefCell};
use std::mem;

use smithay::desktop::Window;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::{SurfaceData, with_states};
use smithay::wayland::shell::xdg::XdgToplevelSurfaceData;

use super::super::shell::top;
use super::State;

#[derive(Default)]
pub(super) struct App {
    pub id: String,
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

impl State {
    pub(in crate::session) fn latch_app(surface: &WlSurface) {
        with_states(surface, |data| {
            let Some(role) = data.data_map.get::<XdgToplevelSurfaceData>() else {
                return;
            };
            let role = role.lock().unwrap();
            let id = role
                .app_id
                .as_deref()
                .filter(|id| id.len() <= 255)
                .unwrap_or_default();
            data.data_map
                .get_or_insert(RefCell::<App>::default)
                .borrow_mut()
                .latch(id);
        });
    }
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

pub(super) fn committed<T>(window: &Window, read: impl FnOnce(&String) -> Option<T>) -> Option<T> {
    with_states(top(window).wl_surface(), |data| read(&current(data)?.id))
}

#[cfg(test)]
mod tests {
    use super::*;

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
