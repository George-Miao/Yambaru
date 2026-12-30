use std::io;

use smithay::backend::input::Axis;
use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::input::keyboard::{KeyboardTarget, ModifiersState, SerializedMods, xkb};
use smithay::input::pointer::AxisFrame;
use smithay::output::{Mode, Output};
use smithay::reexports::pixman::{FormatCode, Image};
use smithay::utils::SERIAL_COUNTER;

use super::State;
use crate::nested::{Event, Host};

pub(super) struct Nested {
    pub host: Host,
    output: Output,
}

impl Nested {
    pub fn connect(state: &mut State) -> io::Result<Self> {
        let size = (960, 640);
        let host = Host::connect(size.0, size.1)?;
        let output = state.output(0, (0, 0).into(), 1.0, size);
        state.pointer_inside = false;
        state.keyboard_active = false;
        Ok(Self { host, output })
    }

    pub fn dispatch(&mut self, state: &mut State) -> io::Result<bool> {
        for event in self.host.dispatch()? {
            match event {
                Event::Close => return Ok(false),
                Event::Resize(w, h) => state.resize_host(&self.output, w, h),
                Event::Motion(x, y, time) => state.motion((x, y).into(), time),
                Event::Leave => state.leave_pointer(),
                Event::Button(code, down, time) => state.button(0, code, down, time),
                Event::Axis {
                    dx,
                    dy,
                    time,
                    stop_x,
                    stop_y,
                } => {
                    state.clear_resize_click();
                    let mut frame = AxisFrame::new(time);
                    for (axis, delta, stop) in
                        [(Axis::Horizontal, dx, stop_x), (Axis::Vertical, dy, stop_y)]
                    {
                        if delta != 0.0 {
                            frame = frame.value(axis, delta);
                        }
                        if stop {
                            frame = frame.stop(axis);
                        }
                    }
                    let pointer = state.pointer.clone();
                    pointer.axis(state, frame);
                    pointer.frame(state);
                }
                Event::Keymap(text) => state
                    .keyboard
                    .clone()
                    .set_keymap_from_string(state, text)
                    .map_err(io::Error::other)?,
                Event::Key(code, down, time) => state.key(code, down, time),
                Event::KeyboardLeave => state.leave_keyboard(),
                Event::KeyboardEnter(held) => state.enter_keyboard(held),
                Event::Modifiers(depressed, latched, locked, layout_effective) => {
                    let serialized = SerializedMods {
                        depressed,
                        latched,
                        locked,
                        layout_effective,
                    };
                    state.host_modifiers = Some(serialized);
                    if let Some(surface) = state.keyboard.current_focus() {
                        let modifiers = ModifiersState {
                            serialized,
                            ..Default::default()
                        };
                        surface.modifiers(
                            &state.seat.clone(),
                            state,
                            modifiers,
                            SERIAL_COUNTER.next_serial(),
                        );
                    }
                }
            }
        }
        Ok(true)
    }

    pub fn present(
        &mut self,
        state: &mut State,
        renderer: &mut PixmanRenderer,
    ) -> io::Result<bool> {
        let submitted = self.host.present(|bytes, w, h| {
            state.publish();
            let (width, height) = (w as usize, h as usize);
            let stride = width * 4;
            assert_eq!(bytes.len(), stride * height);
            let bits = bytes.as_mut_ptr().cast::<u32>();
            assert!(bits.is_aligned());
            // SAFETY: Host exclusively lends the complete mapped XRGB8888 slot.
            // Smithay binds a static Image, but Pixman completes synchronously;
            // both the binding and image drop before the slot can be submitted.
            let mut image = unsafe {
                Image::from_raw_mut(FormatCode::X8R8G8B8, width, height, bits, stride, false)
            }
            .map_err(io::Error::other)?;
            state.draw(renderer, &self.output, &mut image)
        })?;
        if submitted {
            state.frame(&self.output);
        }
        Ok(submitted)
    }
}

impl State {
    fn resize_host(&mut self, output: &Output, w: i32, h: i32) {
        let old = output
            .current_mode()
            .expect("nested output has an initial mode");
        let mode = Mode {
            size: (w, h).into(),
            ..old
        };
        if mode == old {
            return;
        }
        output.set_preferred(mode);
        output.change_current_state(Some(mode), None, None, None);
        output.delete_mode(old);
        for top in self
            .shell
            .toplevel_surfaces()
            .iter()
            .filter(|top| top.is_initial_configure_sent())
        {
            top.with_pending_state(|state| state.size = Some((w, h).into()));
            top.send_pending_configure();
        }
        self.dirty = true;
    }

    pub(super) fn host_modifier_state(&mut self) -> ModifiersState {
        let Some(mask) = self.host_modifiers else {
            return self.keyboard.modifier_state();
        };
        // The host's latched modifiers need not be in our physical key set.
        // Decode only the rare recovery chord, without mutating seat XKB.
        self.keyboard.clone().with_xkb_state(self, |ctx| {
            let keyboard = ctx.xkb().lock().unwrap();
            // SAFETY: the borrowed keymap and derived state stay under the
            // keyboard lock. Only the resulting scalar masks escape.
            let mut state = xkb::State::new(unsafe { keyboard.keymap() });
            state.update_mask(
                mask.depressed,
                mask.latched,
                mask.locked,
                0,
                0,
                mask.layout_effective,
            );
            let mut mods = ModifiersState::default();
            mods.update_with(&state);
            mods
        })
    }

    fn leave_keyboard(&mut self) {
        self.dismiss_popup();
        self.keyboard_active = false;
        self.focus(None);
        for key in self.keyboard.pressed_keys() {
            self.key(key.raw() - 8, false, self.time());
        }
        self.keys.host_escape = None;
        self.binding_down = false;
        self.host_modifiers = None;
        self.trigger = None;
    }

    fn enter_keyboard(&mut self, held: Vec<u32>) {
        // Seed the enter array while unfocused. A key held before host entry
        // is not a binding press and must not run a session action.
        if self.keyboard_active {
            self.leave_keyboard();
        }
        for key in held {
            if key == Self::KEY_F12 {
                self.binding_down = true;
            } else {
                self.key(key, true, self.time());
            }
        }
        self.trigger = None;
        self.keyboard_active = true;
        let window = self.space.elements().next_back().cloned();
        self.focus(window.as_ref());
    }
}
