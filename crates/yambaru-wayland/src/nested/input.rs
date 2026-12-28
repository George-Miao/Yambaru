use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;

use wayland_client::protocol::{wl_keyboard, wl_pointer, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum};

use super::{Event, State};

// Smithay can send sealed, NUL-terminated keymaps from wl_keyboard v7.
const SEALED_KEYMAP_VERSION: u32 = 7;

#[derive(Default)]
pub(super) struct Seat {
    global: Option<(u32, wl_seat::WlSeat)>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    keys_focused: bool,
    pointer_focused: bool,
    buttons: Vec<u32>,
    time: u32,
    scroll: Option<Scroll>,
}

#[derive(Default)]
struct Scroll {
    dx: f64,
    dy: f64,
    time: u32,
    stop_x: bool,
    stop_y: bool,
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
            let version = version.min(SEALED_KEYMAP_VERSION);
            self.global = Some((name, registry.bind(name, version, qh, ())));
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

    // A stop on one axis can occur between two deltas on the other.
    // Preserve the parent's frame boundary even for stop-only frames.
    fn axis(&mut self, axis: wl_pointer::Axis, time: u32, delta: Option<f64>) {
        use wl_pointer::Axis::{HorizontalScroll, VerticalScroll};
        self.time = time;
        let scroll = self.scroll.get_or_insert_with(|| Scroll {
            time,
            ..Scroll::default()
        });
        match (axis, delta) {
            (HorizontalScroll, Some(dx)) => scroll.dx += dx,
            (VerticalScroll, Some(dy)) => scroll.dy += dy,
            (HorizontalScroll, None) => scroll.stop_x = true,
            (VerticalScroll, None) => scroll.stop_y = true,
            _ => {}
        }
    }

    fn finish_scroll(&mut self, events: &mut Vec<Event>) {
        if let Some(Scroll {
            dx,
            dy,
            time,
            stop_x,
            stop_y,
        }) = self.scroll.take()
        {
            events.push(Event::Axis {
                dx,
                dy,
                time,
                stop_x,
                stop_y,
            });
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

fn keymap(file: File, size: u32, version: u32) -> io::Result<String> {
    // Bound parent-controlled allocations. Positional I/O also rejects a
    // non-seekable descriptor instead of waiting for input on the session
    // thread.
    if !(1..=16 * 1024 * 1024).contains(&size) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid XKB keymap size",
        ));
    }
    let mut bytes = vec![0; size as usize];
    file.read_exact_at(&mut bytes, 0)?;
    // Older Smithay seats send exactly the XKB text, without the wire NUL.
    // Preserve its last byte. The XKB binding adds its own terminator and
    // requires the input string to contain no NULs.
    if bytes.last() == Some(&0) {
        bytes.pop();
    } else if version >= SEALED_KEYMAP_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "missing XKB keymap terminator",
        ));
    }
    if bytes.is_empty() || bytes.contains(&0) {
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
            } => match keymap(fd.into(), size, keyboard.version()) {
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
                input.axis(axis, time, Some(value));
                if pointer.version() < 5 {
                    input.finish_scroll(events);
                }
            }
            wl_pointer::Event::AxisStop {
                time,
                axis: WEnum::Value(axis),
            } => input.axis(axis, time, None),
            wl_pointer::Event::Frame => input.finish_scroll(events),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smithay_keymaps_round_trip_on_legacy_and_sealed_seats() {
        use smithay::input::keyboard::{KeymapFile, xkb};

        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let format = xkb::KEYMAP_FORMAT_TEXT_V1;
        let flags = xkb::KEYMAP_COMPILE_NO_FLAGS;
        let original =
            xkb::Keymap::new_from_names(&context, "evdev", "pc105", "us", "", None, flags).unwrap();
        let source = KeymapFile::new(&original);
        let expected = original.get_as_string(format);
        for version in [5, 6, 7] {
            source
                .with_fd(version >= 7, |fd, size| {
                    let file = File::from(fd.try_clone_to_owned().unwrap());
                    let text = keymap(file, size as u32, version).unwrap();
                    assert_eq!(text, expected);
                    let parsed =
                        xkb::Keymap::new_from_string(&context, text, format, flags).unwrap();
                    assert_eq!(parsed.num_layouts(), original.num_layouts());
                })
                .unwrap();
        }

        // A short advertised range may still be valid UTF-8. Smithay runs
        // this parser before installing the keymap, including on legacy seats.
        let file = tempfile::tempfile().unwrap();
        file.write_all_at(expected.as_bytes(), 0).unwrap();
        let truncated = keymap(file, expected.len() as u32 / 2, 5).unwrap();
        assert!(xkb::Keymap::new_from_string(&context, truncated, format, flags).is_none());
    }

    #[test]
    fn rejects_corrupt_or_truncated_keymap_descriptors() {
        fn decode(bytes: &[u8], size: u32, version: u32) -> io::ErrorKind {
            let file = tempfile::tempfile().unwrap();
            file.write_all_at(bytes, 0).unwrap();
            keymap(file, size, version).unwrap_err().kind()
        }

        use io::ErrorKind::{InvalidData, UnexpectedEof};
        for version in [5, 7] {
            assert_eq!(decode(b"", 0, version), InvalidData);
            assert_eq!(decode(b"", 16 * 1024 * 1024 + 1, version), InvalidData);
            assert_eq!(decode(b"x", 2, version), UnexpectedEof);
            assert_eq!(decode(b"\0", 1, version), InvalidData);
            assert_eq!(decode(b"a\0b\0", 4, version), InvalidData);
            assert_eq!(decode(b"x\0\0", 3, version), InvalidData);
            assert_eq!(decode(b"\xff\0", 2, version), InvalidData);
        }
        assert_eq!(decode(b"x", 1, 7), InvalidData);
    }

    #[test]
    fn mixed_scroll_and_stops_stay_in_their_parent_frame() {
        use wl_pointer::Axis::{HorizontalScroll, VerticalScroll};
        let mut seat = Seat::default();
        let mut events = Vec::new();
        seat.axis(HorizontalScroll, 55, Some(7.));
        seat.axis(VerticalScroll, 55, None);
        seat.axis(HorizontalScroll, 55, Some(11.));
        seat.finish_scroll(&mut events);
        seat.axis(HorizontalScroll, 55, None);
        seat.finish_scroll(&mut events);
        assert_eq!(
            events,
            [
                Event::Axis {
                    dx: 18.,
                    dy: 0.,
                    time: 55,
                    stop_x: false,
                    stop_y: true
                },
                Event::Axis {
                    dx: 0.,
                    dy: 0.,
                    time: 55,
                    stop_x: true,
                    stop_y: false
                },
            ]
        );
    }

    #[test]
    fn losing_a_grab_finishes_scroll_and_balances_buttons_before_leave() {
        let mut seat = Seat {
            pointer_focused: true,
            buttons: vec![0x110, 0x112],
            time: 125,
            scroll: Some(Scroll {
                dx: 1.5,
                dy: -3.25,
                time: 124,
                ..Scroll::default()
            }),
            ..Seat::default()
        };
        let mut events = Vec::new();
        seat.leave(&mut events);
        seat.drop_pointer(&mut events);
        assert_eq!(
            events,
            [
                Event::Axis {
                    dx: 1.5,
                    dy: -3.25,
                    time: 124,
                    stop_x: false,
                    stop_y: false
                },
                Event::Button(0x110, false, 125),
                Event::Button(0x112, false, 125),
                Event::Leave
            ]
        );
    }
}
