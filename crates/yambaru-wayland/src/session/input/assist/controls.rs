//! Delivery never traverses desktop shortcuts, XKB mutation, idle,
//! activation, clipboard, popup or grab authorization. Only the keyboard
//! resources that received a down are owed an up, before focus can move.

use std::time::{Duration, Instant};

use smithay::backend::input::AxisSource;
use smithay::input::keyboard::keysyms;
use smithay::input::pointer::AxisFrame;
use smithay::utils::SERIAL_COUNTER;
use wayland_server::Resource;
use wayland_server::protocol::wl_keyboard::{KeyState, WlKeyboard};

use super::super::Position;
use super::super::plane::Plane;
use super::wire::Input;
use super::{Grant, State};

const RECIPIENTS: usize = 16;
const HOLD: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(super) struct Held {
    key: Option<(u32, Instant)>,
    recipients: Vec<WlKeyboard>,
}

impl Held {
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.key.map(|(_, end)| end)
    }

    pub(super) fn release(&mut self, time: u32) {
        let Some((code, _)) = self.key.take() else {
            return;
        };
        let serial = SERIAL_COUNTER.next_serial().into();
        for keyboard in self.recipients.drain(..) {
            if keyboard.is_alive() && keyboard.client().is_some() {
                keyboard.key(serial, time, code, KeyState::Released);
            }
        }
    }
}

impl Grant {
    fn pointer_at(&self, state: &State, location: Position) -> bool {
        matches!(state.pointer_plane(location), Some(Plane::Window(layer))
            if layer.surface == self.root && layer.lifetime == Some(self.source)
              && layer.current(state))
    }
}

impl State {
    pub(super) fn deliver_assisted(&mut self, input: Input) -> bool {
        let grant = self.assistance.grant.as_ref().unwrap();
        if !grant.current(self) {
            return false;
        }
        let time = self.time();
        if let Input::Key { code, pressed } = input {
            return self.assisted_key(code, pressed, time);
        }
        let Some(client) = grant.root.client() else {
            return false;
        };
        let recipients = self
            .pointer
            .client_pointers(&client)
            .take(RECIPIENTS + 1)
            .count();
        if !(1..=RECIPIENTS).contains(&recipients) {
            return false;
        }
        let start = self.pointer.current_location();
        if !self.pointer_inside
            || self.pointer.current_focus().as_ref() != Some(&grant.root)
            || !grant.pointer_at(self, start)
        {
            return false;
        }
        match input {
            Input::Motion(dx, dy) => {
                let to = start + Position::from((dx, dy));
                if !grant.pointer_at(self, to) {
                    return false;
                }
                let hit = self.pointer_hit(to);
                self.move_pointer(to, hit, time);
            }
            Input::Wheel { axis, value, steps } => {
                let mut frame = AxisFrame::new(time)
                    .source(AxisSource::Wheel)
                    .value(axis, value);
                if steps != 0 {
                    frame = frame.v120(axis, steps * 120);
                }
                let pointer = self.pointer.clone();
                pointer.axis(self, frame);
                pointer.frame(self);
            }
            Input::Key { .. } => unreachable!("handled above"),
        }
        true
    }

    fn assisted_key(&mut self, code: u32, pressed: bool, time: u32) -> bool {
        let Some(symbol) = navigation(code) else {
            return false;
        };
        let grant = self.assistance.grant.as_mut().unwrap();
        if !pressed {
            if grant.held.key.is_none_or(|(held, _)| held != code) {
                return false;
            }
            grant.held.release(time);
            return true;
        }
        if grant.held.key.is_some() {
            return false;
        }
        let Some(client) = grant.root.client() else {
            return false;
        };
        // A custom layout can remap even an arrow to a printable symbol.
        let matches = self.keyboard.clone().with_xkb_state(self, |ctx| {
            let xkb = ctx.xkb().lock().unwrap();
            // SAFETY: the state is read only under the keyboard lock and
            // no xkb reference escapes this comparison.
            unsafe { xkb.state() }
                .key_get_one_sym((code + 8).into())
                .raw()
                == symbol
        });
        if !matches {
            return false;
        }
        let held = &mut self.assistance.grant.as_mut().unwrap().held;
        held.recipients
            .extend(self.keyboard.client_keyboards(&client).take(RECIPIENTS + 1));
        if !(1..=RECIPIENTS).contains(&held.recipients.len()) {
            return false;
        }
        let serial = SERIAL_COUNTER.next_serial().into();
        for keyboard in &held.recipients {
            keyboard.key(serial, time, code, KeyState::Pressed);
        }
        held.key = Some((code, Instant::now() + HOLD));
        true
    }
}

fn navigation(code: u32) -> Option<u32> {
    Some(match code {
        102 => keysyms::KEY_Home,
        103 => keysyms::KEY_Up,
        104 => keysyms::KEY_Page_Up,
        105 => keysyms::KEY_Left,
        106 => keysyms::KEY_Right,
        107 => keysyms::KEY_End,
        108 => keysyms::KEY_Down,
        109 => keysyms::KEY_Page_Down,
        _ => return None,
    })
}
