use std::{fs::File, io, os::unix::fs::FileExt};

use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, WEnum,
    protocol::{wl_keyboard, wl_pointer, wl_registry, wl_seat},
};

use super::{Event, State};

#[derive(Default)]
pub(super) struct Seat {
    global: Option<(u32, wl_seat::WlSeat)>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    keys_focused: bool,
    pointer_focused: bool,
    buttons: Vec<u32>,
    time: u32,
    scroll: Option<(f64, f64, u32)>,
}

impl Seat {
    pub fn bind(
        &mut self,
        registry: &wl_registry::WlRegistry,
        name: u32,
        version: u32,
        qh: &QueueHandle<State>,
    ) {
        if self.global.is_none() {
            self.global = Some((name, registry.bind(name, version.min(5), qh, ())));
        }
    }

    pub fn remove(&mut self, name: u32, events: &mut Vec<Event>) {
        if self.global.as_ref().is_some_and(|(id, _)| *id == name) {
            self.drop_pointer(events);
            self.drop_keyboard(events);
            if let Some((_, seat)) = self.global.take()
                && seat.version() >= 5
            {
                seat.release();
            }
        }
    }

    fn drop_pointer(&mut self, events: &mut Vec<Event>) {
        self.leave(events);
        if let Some(pointer) = self.pointer.take()
            && pointer.version() >= 3
        {
            pointer.release();
        }
    }

    fn drop_keyboard(&mut self, events: &mut Vec<Event>) {
        if self.keys_focused {
            events.push(Event::KeyboardLeave);
            self.keys_focused = false;
        }
        if let Some(keyboard) = self.keyboard.take()
            && keyboard.version() >= 3
        {
            keyboard.release();
        }
    }

    fn leave(&mut self, events: &mut Vec<Event>) {
        self.finish_scroll(events);
        // A grab lost to the parent must not strand a child button press.
        for button in self.buttons.drain(..) {
            events.push(Event::Button(button, false, self.time));
        }
        if self.pointer_focused {
            events.push(Event::Leave);
            self.pointer_focused = false;
        }
    }

    fn finish_scroll(&mut self, events: &mut Vec<Event>) {
        if let Some((x, y, time)) = self.scroll.take() {
            events.push(Event::Axis(x, y, time));
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let input = &mut state.seat;
        if input.global.as_ref().map(|(_, proxy)| proxy) != Some(seat) {
            return;
        }
        let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        else {
            return;
        };
        if !caps.contains(wl_seat::Capability::Keyboard) {
            input.drop_keyboard(&mut state.events);
        } else if input.keyboard.is_none() {
            input.keyboard = Some(seat.get_keyboard(qh, ()));
        }
        if !caps.contains(wl_seat::Capability::Pointer) {
            input.drop_pointer(&mut state.events);
        } else if input.pointer.is_none() {
            input.pointer = Some(seat.get_pointer(qh, ()));
        }
    }
}

fn keymap(file: File, size: u32) -> io::Result<String> {
    // Bound parent-controlled allocations. Positional I/O also rejects a
    // non-seekable descriptor instead of waiting for input on the session thread.
    if !(1..=16 * 1024 * 1024).contains(&size) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid XKB keymap size",
        ));
    }
    let mut bytes = vec![0; size as usize];
    file.read_exact_at(&mut bytes, 0)?;
    if bytes.pop() != Some(0) || bytes.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid XKB keymap terminator",
        ));
    }
    String::from_utf8(bytes).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for State {
    fn event(
        state: &mut Self,
        keyboard: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if state.seat.keyboard.as_ref() != Some(keyboard) {
            return;
        }
        state.events.push(match event {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                fd,
                size,
            } => match keymap(fd.into(), size) {
                Ok(text) => Event::Keymap(text),
                Err(err) => {
                    state.error = Some(err);
                    return;
                }
            },
            wl_keyboard::Event::Enter { keys, .. } => {
                state.seat.keys_focused = true;
                Event::KeyboardEnter(
                    keys.as_chunks::<4>()
                        .0
                        .iter()
                        .copied()
                        .map(u32::from_ne_bytes)
                        .collect(),
                )
            }
            wl_keyboard::Event::Leave { .. } => {
                state.seat.keys_focused = false;
                Event::KeyboardLeave
            }
            wl_keyboard::Event::Key {
                time,
                key,
                state: WEnum::Value(key_state),
                ..
            } => Event::Key(key, key_state == wl_keyboard::KeyState::Pressed, time),
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => Event::Modifiers(mods_depressed, mods_latched, mods_locked, group),
            _ => return,
        });
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for State {
    fn event(
        state: &mut Self,
        pointer: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wl_pointer::Axis::{HorizontalScroll, VerticalScroll};
        let input = &mut state.seat;
        if input.pointer.as_ref() != Some(pointer) {
            return;
        }
        let events = &mut state.events;
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface_x,
                surface_y,
                ..
            } => {
                pointer.set_cursor(serial, None, 0, 0);
                input.pointer_focused = true;
                events.push(Event::Motion(surface_x, surface_y, input.time));
            }
            wl_pointer::Event::Motion {
                time,
                surface_x,
                surface_y,
            } => {
                input.time = time;
                events.push(Event::Motion(surface_x, surface_y, time));
            }
            wl_pointer::Event::Leave { .. } => input.leave(events),
            wl_pointer::Event::Button {
                time,
                button,
                state: WEnum::Value(button_state),
                ..
            } => {
                input.time = time;
                let pressed = button_state == wl_pointer::ButtonState::Pressed;
                if pressed {
                    input.buttons.push(button);
                } else {
                    input.buttons.retain(|&held| held != button);
                }
                events.push(Event::Button(button, pressed, time));
            }
            wl_pointer::Event::Axis {
                time,
                axis: WEnum::Value(axis),
                value,
            } => {
                input.time = time;
                let scroll = input.scroll.get_or_insert((0., 0., time));
                match axis {
                    HorizontalScroll => scroll.0 += value,
                    VerticalScroll => scroll.1 += value,
                    _ => return,
                }
                if pointer.version() < 5 {
                    input.finish_scroll(events);
                }
            }
            wl_pointer::Event::AxisStop {
                time,
                axis: WEnum::Value(axis),
            } => {
                input.time = time;
                input.finish_scroll(events);
                events.push(Event::AxisStop(axis == HorizontalScroll, time));
            }
            wl_pointer::Event::Frame => input.finish_scroll(events),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn losing_a_grab_finishes_scroll_and_balances_buttons_before_leave() {
        let mut seat = Seat {
            pointer_focused: true,
            buttons: vec![0x110, 0x112],
            time: 125,
            scroll: Some((1.5, -3.25, 124)),
            ..Seat::default()
        };
        let mut events = Vec::new();
        seat.leave(&mut events);
        seat.drop_pointer(&mut events);
        assert_eq!(
            events,
            [
                Event::Axis(1.5, -3.25, 124),
                Event::Button(0x110, false, 125),
                Event::Button(0x112, false, 125),
                Event::Leave
            ]
        );
    }
}
