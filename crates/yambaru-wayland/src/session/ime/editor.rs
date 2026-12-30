use std::mem;

use wayland_protocols::wp::text_input::zv3::server::zwp_text_input_manager_v3 as manager;
use wayland_protocols::wp::text_input::zv3::server::zwp_text_input_v3::{
    ChangeCause, ContentHint, ContentPurpose, Request,
};
use wayland_server::backend::ClientId;
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};

use super::{Field, Provider, Rect, State, Text, TextManager};

pub(super) struct Editor {
    pub(super) text: Text,
    pub(super) pending: Pending,
    serial: u32,
}

#[derive(Default)]
pub(super) struct Pending {
    enable: Option<bool>,
    surrounding: Option<(String, u32, u32)>,
    cause: Option<ChangeCause>,
    content: Option<(ContentHint, ContentPurpose)>,
    cursor: Option<Rect>,
}

impl Editor {
    fn commit(&mut self, provider: &mut Provider, generation: &mut u64) -> bool {
        let pending = mem::take(&mut self.pending);
        if provider
            .active
            .as_ref()
            .is_some_and(|field| field.text != self.text)
        {
            return false;
        }
        match pending.enable {
            Some(true) => {
                *generation += 1;
                provider.active = Some(Field {
                    text: self.text.clone(),
                    generation: *generation,
                    serial: self.serial,
                    first_done: provider.serial.wrapping_add(1),
                    cursor: Rect::default(),
                    edits: Default::default(),
                });
                provider.method.activate();
            }
            Some(false) => {
                provider.deactivate();
                return true;
            }
            None => {}
        }
        let Some(field) = &mut provider.active else {
            return false;
        };
        field.serial = self.serial;
        if let Some((text, cursor, anchor)) = pending.surrounding {
            provider.method.surrounding_text(text, cursor, anchor);
        }
        if let Some(cause) = pending.cause {
            provider.method.text_change_cause(cause);
        }
        if let Some((hint, purpose)) = pending.content {
            provider.method.content_type(hint, purpose);
        }
        let mut repaint = pending.enable.is_some();
        if let Some(cursor) = pending.cursor {
            repaint |= field.cursor != cursor;
            field.cursor = cursor;
        }
        provider.done();
        repaint
    }
}

impl GlobalDispatch<TextManager, ()> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        id: New<TextManager>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(id, ());
    }
}

impl Dispatch<TextManager, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &TextManager,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::GetTextInput { id, .. } = request {
            state.sync_ime();
            let ime = state.ime.as_mut().unwrap();
            let text = init.init(id, ());
            if let Some((parent, _)) = &ime.entered
                && parent.id().same_client_as(&text.id())
            {
                text.enter(parent);
            }
            ime.editors.push(Editor {
                text,
                pending: Pending::default(),
                serial: 0,
            });
        }
    }
}

impl Dispatch<Text, ()> for State {
    fn request(
        state: &mut Self,
        _: &Client,
        text: &Text,
        request: Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        state.sync_ime();
        let ime = state.ime.as_mut().unwrap();
        let editor = ime
            .editors
            .iter_mut()
            .find(|editor| editor.text == *text)
            .expect("live text-input resource");
        // v3 counts every commit, even those outside the current focus.
        if matches!(request, Request::Commit) {
            editor.serial = editor.serial.wrapping_add(1);
        }
        let Some((parent, _)) = &ime.entered else {
            return;
        };
        if !parent.id().same_client_as(&text.id()) {
            return;
        }
        let pending = &mut editor.pending;
        match request {
            Request::Enable | Request::Disable => {
                *pending = Pending {
                    enable: Some(matches!(request, Request::Enable)),
                    ..Pending::default()
                };
            }
            Request::SetSurroundingText {
                text,
                cursor,
                anchor,
            } => {
                if text.is_char_boundary(cursor as usize) && text.is_char_boundary(anchor as usize)
                {
                    pending.surrounding = Some((text, cursor as u32, anchor as u32));
                }
            }
            Request::SetTextChangeCause { cause } => pending.cause = cause.into_result().ok(),
            Request::SetContentType { hint, purpose } => {
                pending.content = hint.into_result().ok().zip(purpose.into_result().ok());
            }
            Request::SetCursorRectangle {
                x,
                y,
                width,
                height,
            } => {
                pending.cursor = Some(Rect::new((x, y).into(), (width, height).into()));
            }
            Request::Commit => {
                state.dirty |= editor.commit(ime.provider.as_mut().unwrap(), &mut ime.generation);
                if state.ime_active() {
                    state.revoke_assistance();
                }
            }
            Request::Destroy => {}
            _ => unreachable!("only version 1 is advertised"),
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, text: &Text, _: &()) {
        let ime = state.ime.as_mut().unwrap();
        ime.editors.retain(|editor| editor.text != *text);
        if let Some(provider) = &mut ime.provider
            && provider
                .active
                .as_ref()
                .is_some_and(|field| field.text == *text)
        {
            provider.deactivate();
            state.dirty = true;
        }
    }
}
