use std::cell::Cell;
use std::mem;

use smithay::reexports::wayland_protocols_misc::zwp_input_method_v2::server::{
    zwp_input_method_manager_v2 as manager, zwp_input_method_v2::Request,
    zwp_input_popup_surface_v2::{self as popup, ZwpInputPopupSurfaceV2 as Popup},
};
use smithay::wayland::compositor::give_role;
use smithay::wayland::input_method::INPUT_POPUP_SURFACE_ROLE;
use wayland_server::backend::ClientId;
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};

use super::{Method, MethodManager, Provider, Rect, State, Text, server};

pub(super) struct Role {
    pub(super) popup: Popup,
    pub(super) surface: WlSurface,
    pub(super) sent: Cell<Option<(u64, Rect)>>,
}

impl Role {
    pub(super) fn live(&self) -> bool {
        self.popup.is_alive() && self.surface.is_alive()
    }
}

#[derive(Default)]
pub(super) struct Edits {
    preedit: Option<(String, i32, i32)>,
    commit: Option<String>,
    delete: Option<(u32, u32)>,
}

impl Edits {
    fn apply(self, text: &Text, serial: u32) {
        if let Some((before, after)) = self.delete {
            text.delete_surrounding_text(before, after);
        }
        if let Some(commit) = self.commit {
            text.commit_string(Some(commit));
        }
        if let Some((preedit, begin, end)) = self.preedit {
            text.preedit_string(Some(preedit), begin, end);
        }
        text.done(serial);
    }
}

impl GlobalDispatch<MethodManager, ()> for State {
    fn can_view(client: Client, _: &()) -> bool {
        server::is_input_method(&client)
    }

    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        id: New<MethodManager>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(id, ());
    }
}

impl Dispatch<MethodManager, ()> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        _: &MethodManager,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::GetInputMethod { input_method, .. } = request {
            let ime = state.ime.as_mut().unwrap();
            let method = init.init(input_method, ());
            if !server::is_input_method(client) || ime.provider.is_some() {
                method.unavailable();
                return;
            }
            ime.provider = Some(Provider {
                method,
                serial: 0,
                active: None,
                popups: Vec::new(),
                grab: None,
                announced: None,
            });
            state.sync_ime();
        }
    }
}

impl Dispatch<Method, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        method: &Method,
        request: Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        state.sync_ime();
        let provider = state
            .ime
            .as_mut()
            .unwrap()
            .provider
            .as_mut()
            .filter(|p| p.method == *method);
        // Even requests already in flight when unavailable was sent must
        // initialize their new IDs. They do not acquire a role or a grab.
        match request {
            Request::GetInputPopupSurface { id, surface } => {
                let popup = init.init(id, ());
                let Some(provider) = provider else {
                    return;
                };
                if give_role(&surface, INPUT_POPUP_SURFACE_ROLE).is_err() {
                    method.post_error(0u32, "input popup surface already has a role");
                    return;
                }
                provider.popups.push(Role {
                    popup,
                    surface,
                    sent: Cell::new(None),
                });
                state.dirty = true;
            }
            Request::GrabKeyboard { keyboard } => {
                let grab = init.init(keyboard, ());
                if let Some(provider) = provider {
                    provider.grab = Some(grab);
                    state.refresh_ime_keyboard();
                }
            }
            Request::Destroy => {}
            _ => {
                let Some(provider) = provider else {
                    return;
                };
                let Some(field) = &mut provider.active else {
                    return;
                };
                let edits = &mut field.edits;
                match request {
                    Request::CommitString { text } => edits.commit = Some(text),
                    Request::SetPreeditString {
                        text,
                        cursor_begin,
                        cursor_end,
                    } => {
                        edits.preedit = Some((text, cursor_begin, cursor_end));
                    }
                    Request::DeleteSurroundingText {
                        before_length,
                        after_length,
                    } => {
                        edits.delete = Some((before_length, after_length));
                    }
                    Request::Commit { serial } => {
                        let edits = mem::take(edits);
                        // In-flight edits for this activation still apply, but
                        // never rewind state or cross an activation boundary.
                        // The editor's v3 commit counter is independent.
                        let progress = serial.wrapping_sub(field.first_done);
                        if progress <= provider.serial.wrapping_sub(field.first_done) {
                            edits.apply(&field.text, field.serial);
                        }
                    }
                    _ => unreachable!("only version 1 is advertised"),
                }
            }
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, method: &Method, _: &()) {
        let ime = state.ime.as_mut().unwrap();
        if ime.provider.as_ref().is_some_and(|p| p.method == *method) {
            ime.provider = None;
            ime.leave();
            state.dirty = true;
        }
    }
}

impl Dispatch<Popup, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &Popup,
        request: popup::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let popup::Request::Destroy = request else {
            unreachable!("only version 1 is advertised")
        };
    }

    fn destroyed(state: &mut Self, _: ClientId, popup: &Popup, _: &()) {
        if let Some(provider) = &mut state.ime.as_mut().unwrap().provider
            && let Some(index) = provider.popups.iter().position(|role| role.popup == *popup)
        {
            provider.popups.remove(index);
            state.dirty = true;
        }
    }
}
