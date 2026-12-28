use smithay::input::keyboard::{KeymapFile, ModifiersState};
use smithay::reexports::wayland_protocols_misc::zwp_input_method_v2::server::zwp_input_method_keyboard_grab_v2::Request;
use smithay::utils::{SERIAL_COUNTER, Serial};
use wayland_server::backend::ClientId;
use wayland_server::protocol::wl_keyboard::{KeyState, KeymapFormat};
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, Resource};

use super::{Grab, State};

/// A pressed route is valid only for this grab and this editor activation.
/// Capturing with Smithay's seat grab instead would also intercept inactive
/// keys and prevent ordinary focus changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::session) struct ImeKeyboard {
    grab: Grab,
    pub(super) generation: u64,
}

impl ImeKeyboard {
    pub(in crate::session) fn key(
        &self,
        key: u32,
        down: bool,
        time: u32,
        serial: Serial,
        modifiers: Option<ModifiersState>,
    ) {
        let action = if down {
            KeyState::Pressed
        } else {
            KeyState::Released
        };
        self.grab.key(serial.into(), time, key, action);
        if let Some(modifiers) = modifiers {
            self.modifiers(serial, modifiers);
        }
    }

    pub(super) fn modifiers(&self, serial: Serial, modifiers: ModifiersState) {
        let mods = modifiers.serialized;
        self.grab.modifiers(
            serial.into(),
            mods.depressed,
            mods.latched,
            mods.locked,
            mods.layout_effective,
        );
    }
}

impl State {
    pub(in crate::session) fn ime_keyboard(&self) -> Option<ImeKeyboard> {
        let (parent, provider, field) = self.ime_field()?;
        let grab = provider.grab.as_ref()?;
        if !grab.is_alive() || self.keyboard.is_grabbed() || !self.ime_editor(parent) {
            return None;
        }
        Some(ImeKeyboard {
            grab: grab.clone(),
            generation: field.generation,
        })
    }

    pub(in crate::session) fn ime_modifiers(&self, modifiers: ModifiersState) {
        if let Some(keyboard) = self.ime_keyboard() {
            keyboard.modifiers(SERIAL_COUNTER.next_serial(), modifiers);
        }
    }

    pub(in crate::session) fn refresh_ime_keyboard(&mut self) {
        let current = self.ime_keyboard();
        let Some(provider) = self.ime.as_mut().and_then(|ime| ime.provider.as_mut()) else {
            return;
        };
        let Some(grab) = provider.grab.clone() else {
            return;
        };
        provider.announced = current.as_ref().map(|target| target.generation);
        let map = self.keyboard.clone().with_xkb_state(self, |ctx| {
            let xkb = ctx.xkb().lock().unwrap();
            // SAFETY: KeymapFile serializes the borrowed map under this lock;
            // it retains no xkb objects or references.
            KeymapFile::new(unsafe { xkb.keymap() })
        });
        if map
            .with_fd(false, |fd, size| {
                grab.keymap(KeymapFormat::XkbV1, fd, size as u32);
            })
            .is_err()
        {
            grab.post_error(0u32, "cannot provide the seat keymap");
            return;
        }
        let (rate, delay) = self.keyboard_repeat();
        grab.repeat_info(rate, delay);
        if let Some(keyboard) = current {
            keyboard.modifiers(SERIAL_COUNTER.next_serial(), self.keyboard.modifier_state());
        }
    }
}

impl Dispatch<Grab, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &Grab,
        request: Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Request::Release = request else {
            unreachable!("only version 1 is advertised")
        };
    }

    fn destroyed(state: &mut Self, _: ClientId, grab: &Grab, _: &()) {
        if let Some(provider) = &mut state.ime.as_mut().unwrap().provider
            && provider.grab.as_ref() == Some(grab)
        {
            provider.grab = None;
            provider.announced = None;
        }
    }
}
