//! The workspace pilot exposes text fields to one inherited provider. Smithay
//! owns focus; the two wire transactions and the lifetime of each activation
//! live here. In particular, an IME keyboard is not a modal seat grab.

mod editor;
mod keyboard;
mod method;

#[cfg(test)]
mod tests;

use smithay::reexports::wayland_protocols_misc::zwp_input_method_v2::server::{
    zwp_input_method_keyboard_grab_v2::ZwpInputMethodKeyboardGrabV2 as Grab,
    zwp_input_method_manager_v2::ZwpInputMethodManagerV2 as MethodManager,
    zwp_input_method_v2::ZwpInputMethodV2 as Method,
};
use smithay::utils::{Logical, Rectangle, Serial};
use smithay::wayland::text_input::TextInputSeat;
use wayland_protocols::wp::text_input::zv3::server::{
    zwp_text_input_manager_v3::ZwpTextInputManagerV3 as TextManager,
    zwp_text_input_v3::ZwpTextInputV3 as Text,
};
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{DisplayHandle, Resource};

use self::editor::Editor;
pub(super) use self::keyboard::ImeKeyboard;
use self::method::{Edits, Role};
use super::{State, server};

type Rect = Rectangle<i32, Logical>;

#[derive(Default)]
pub(super) struct Ime {
    pub(super) admitted: bool,
    editors: Vec<Editor>,
    provider: Option<Provider>,
    generation: u64,

    // Last enter sent on the text wire. A leave/enter on the same surface
    // invalidates both pending transactions, even within one dispatch.
    entered: Option<(WlSurface, Serial)>,
}

struct Provider {
    method: Method,
    serial: u32,
    active: Option<Field>,
    popups: Vec<Role>,
    grab: Option<Grab>,
    announced: Option<u64>,
}

struct Field {
    text: Text,
    serial: u32,
    first_done: u32,
    generation: u64,
    cursor: Rect,
    edits: Edits,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Popup {
    pub(super) parent: WlSurface,
    pub(super) surface: WlSurface,
    pub(super) cursor: Rect,
    generation: u64,
}

impl Popup {
    pub(in crate::session) fn same_activation(&self, other: &Self) -> bool {
        self.generation == other.generation
            && self.parent == other.parent
            && self.surface == other.surface
    }
}

impl Provider {
    fn done(&mut self) {
        self.method.done();
        self.serial = self.serial.wrapping_add(1);
    }

    fn deactivate(&mut self) {
        if self.active.take().is_some() {
            self.method.deactivate();
            self.done();
            self.announced = None;
        }
    }
}

impl Ime {
    pub(super) fn new(display: &DisplayHandle) -> Self {
        display.create_global::<State, TextManager, _>(1, ());
        display.create_global::<State, MethodManager, _>(1, ());
        Self::default()
    }

    fn leave(&mut self) {
        let Some((old, _)) = self.entered.take() else {
            return;
        };
        for editor in &mut self.editors {
            if old.is_alive()
                && editor.text.is_alive()
                && old.id().same_client_as(&editor.text.id())
            {
                editor.text.leave(&old);
            }
            editor.pending = Default::default();
        }
    }
}

impl State {
    fn text_focus(&self) -> Option<(WlSurface, Serial)> {
        let parent = self.seat.text_input().focus()?;
        if self.locked()
            || !self.keyboard_active
            || !parent.is_alive()
            || !self.desktop_surface(&parent)
        {
            return None;
        }
        Some((parent, self.keyboard.last_enter()?))
    }

    pub(super) fn sync_ime(&mut self) {
        let Some(provider) = self.ime.as_ref().and_then(|ime| ime.provider.as_ref()) else {
            return;
        };
        let focus = self.text_focus();
        let keyboard = self.ime_keyboard();
        let generation = keyboard.as_ref().map(|target| target.generation);
        let refresh = provider.announced != generation;
        let ime = self.ime.as_mut().expect("registered provider");
        if ime.entered != focus {
            ime.provider
                .as_mut()
                .expect("registered provider")
                .deactivate();
            ime.leave();
            if let Some((parent, _)) = &focus {
                for editor in &ime.editors {
                    if parent.id().same_client_as(&editor.text.id()) {
                        editor.text.enter(parent);
                    }
                }
            }
            ime.entered = focus;
            self.dirty = true;
        }
        if refresh {
            ime.provider.as_mut().unwrap().announced = generation;
            if let Some(target) = keyboard {
                target.modifiers(
                    smithay::utils::SERIAL_COUNTER.next_serial(),
                    self.keyboard.modifier_state(),
                );
            }
        }
    }

    pub(super) fn ime_active(&self) -> bool {
        self.ime_field().is_some()
    }

    fn ime_field(&self) -> Option<(&WlSurface, &Provider, &Field)> {
        let ime = self.ime.as_ref()?;
        let provider = ime.provider.as_ref()?;
        let field = provider.active.as_ref()?;
        let (parent, serial) = ime.entered.as_ref()?;
        let (focus, current) = self.text_focus()?;
        (parent == &focus
            && *serial == current
            && field.text.is_alive()
            && provider.method.is_alive())
        .then_some((parent, provider, field))
    }

    // Stack new candidates above older ones. A role can outlive any number
    // of activations and receive a fresh rectangle on each one.
    pub(super) fn ime_popups(&self) -> impl Iterator<Item = Popup> + '_ {
        self.ime_field()
            .into_iter()
            .flat_map(|(parent, provider, field)| {
                provider
                    .popups
                    .iter()
                    .rev()
                    .filter(|role| role.live())
                    .map(move |role| Popup {
                        parent: parent.clone(),
                        surface: role.surface.clone(),
                        cursor: field.cursor,
                        generation: field.generation,
                    })
            })
    }

    // Sent only by the presentation owner, after confirming a matching frame.
    pub(super) fn ime_rectangle(&self, popup: &Popup, local: Rect) {
        let Some((parent, provider, field)) = self.ime_field() else {
            return;
        };
        if *parent != popup.parent
            || field.generation != popup.generation
            || field.cursor != popup.cursor
        {
            return;
        }
        let Some(role) = provider
            .popups
            .iter()
            .find(|role| role.surface == popup.surface && role.live())
        else {
            return;
        };
        let value = Some((popup.generation, local));
        if role.sent.replace(value) != value {
            role.popup
                .text_input_rectangle(local.loc.x, local.loc.y, local.size.w, local.size.h);
        }
    }
}
