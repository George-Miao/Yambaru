use std::ops::Range;
use std::path::Path;

use yambaru_wayland::keyboard::Profile;
use yambaru_wayland::{Session, WorkspaceMode, WorkspaceStatus};

use super::{BTN_LEFT, Button, ENTER, ESC, Event, Key, Motion, SUPER, keys, pinch, shortcut};
use crate::{BLUE, GREEN, Pages, RED, Server, pixel, reset, run, status, window};

const TWO: u32 = 3;
const THREE: u32 = 4;
const KP_ONE: u32 = 79;
const UP: u32 = 103;
const DOWN: u32 = 108;

fn tap(s: &mut Session, code: u32, time: u32) {
    s.input(Key(code, true, time));
    s.input(Key(code, false, time + 1));
}

// Compare the white ink of one 12x27 atlas cell, not its padding, tinted
// background or highlight. The ordinary workspace chip reads "*1", "*2".
fn digit(s: &Session, columns: Range<usize>, center: usize) -> [u32; 12] {
    let mut ink = [0; 12];
    let mut left = None;
    for x in columns {
        let bits = (center - 15..center + 15).fold(0, |bits, y| {
            bits << 1 | u32::from(pixel(s, 1, x, y) == [255; 3])
        });
        if bits != 0 {
            ink[x - *left.get_or_insert(x)] = bits;
        }
    }
    assert!(left.is_some(), "missing digit at physical y={center}");
    let bottom = ink.iter().map(|bits| bits.trailing_zeros()).min().unwrap();
    ink.map(|bits| bits >> bottom)
}

fn card(s: &Session, y: usize, color: [u8; 3]) -> ([u8; 3], [u32; 12]) {
    assert_eq!(pixel(s, 1, 390, y), color);
    // The card ends at physical x=630. Its separate chip spans [642, 690).
    let border = pixel(s, 1, 629, y);
    let accent = pixel(s, 1, 642, y);
    assert_ne!(border, pixel(s, 1, 630, y));
    assert_ne!(accent, pixel(s, 1, 641, y));
    assert_ne!(accent, pixel(s, 1, 648, y));
    assert_eq!(accent, pixel(s, 1, 689, y));
    assert_ne!(accent, pixel(s, 1, 690, y));
    (border, digit(s, 646..686, y))
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn digits_follow_shown_cards_and_stay_out_of_keyboard_enter() {
    run(
        "overview::jumps::digits_follow_shown_cards_and_stay_out_of_keyboard_enter",
        jump,
    );
}

fn jump(runtime: &Path, server: &Server) {
    // A French keymap does not type a digit on the unshifted number row.
    let profile = Profile {
        layouts: vec!["fr".into()],
        ..Profile::default()
    }
    .prepare()
    .unwrap();
    server.call(move |s| s.install_keyboard(profile));
    let _left = window(runtime, server, 0, "Left", RED);
    let mut right = window(runtime, server, 0, "Right", BLUE);
    let mut pages = Pages::new(runtime, server, 1);
    let other = status(server, 0);
    reset(&mut right);
    server.input(Motion(742., 168., 1));
    let one = server.call(|s| digit(s, 33..45, 30));
    pinch(server, 2);
    let (selected, neighbor, two) = server.call(move |s| {
        let (selected, first) = card(s, 360, RED);
        let (neighbor, second) = card(s, 600, GREEN);
        assert_eq!(first, one);
        assert_ne!(first, second);
        assert_ne!(selected, neighbor);
        assert_eq!(pixel(s, 1, 642, 120), pixel(s, 1, 641, 120));
        assert_eq!(pixel(s, 0, 444, 240), BLUE);
        (selected, neighbor, second)
    });

    // The empty third workspace exists but is offscreen. Neither it, Up at
    // the first card, nor a click on the number beside card 2 can activate.
    server.refresh(|s| {
        tap(s, THREE, 5);
        tap(s, UP, 7);
        s.input(Motion(1084., 400., 9));
        s.input(Button(BTN_LEFT, true, 10));
        s.input(Button(BTN_LEFT, false, 11));
        s.input(Motion(742., 169., 12));
    });
    server.call(move |s| assert_eq!(card(s, 360, RED), (selected, one)));

    // Enter and 3 arrive before the new selection and third card are shown.
    server.refresh(|s| {
        tap(s, DOWN, 13);
        tap(s, ENTER, 15);
        tap(s, THREE, 17);
    });
    server.call(move |s| {
        assert_eq!(card(s, 120, RED), (neighbor, one));
        assert_eq!(card(s, 360, GREEN), (selected, two));
        let three = digit(s, 646..686, 600);
        assert_ne!(three, one);
        assert_ne!(three, two);
    });
    server.refresh(|s| tap(s, UP, 19));
    server.call(move |s| {
        assert_eq!(card(s, 360, RED), (selected, one));
        assert_eq!(card(s, 600, GREEN), (neighbor, two));
    });
    let preview = WorkspaceStatus {
        mode: WorkspaceMode::Overview,
        overview_number: Some(1),
        ..pages.start
    };
    assert_eq!(status(server, 1), preview);
    pages.passive();

    // Hold 2 through the handoff, including duplicate downs on both sides
    // of the frame. The new owner's wl_keyboard.enter must not seed it.
    server.refresh(move |s| {
        s.input(Key(TWO, true, 21));
        s.input(Key(TWO, true, 22));
        assert_eq!(s.workspace_status(1), Some(preview));
    });
    assert_eq!(status(server, 1), pages.switched());
    pages.red.expect(Event::KeyboardFocus(false));
    pages.green.expect(Event::KeyboardFocus(true));
    server.call(move |s| {
        assert_eq!(pixel(s, 1, 150, 300), GREEN);
        assert_eq!(digit(s, 33..45, 30), two);
        assert_eq!(pixel(s, 0, 444, 240), BLUE);
        tap(s, TWO, 23);
    });
    keys(&mut pages.red, &[]);
    keys(&mut pages.green, &[]);
    server.call(|s| tap(s, TWO, 25));
    keys(&mut pages.green, &[(TWO, true), (TWO, false)]);
    keys(&mut right, &[]);
    assert!(
        !right
            .pending
            .iter()
            .any(|e| matches!(e, Event::KeyboardFocus(_)))
    );
    assert_eq!(status(server, 0), other);
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn bare_browse_presses_accumulate_but_cannot_outlive_the_gesture_source() {
    run(
        "overview::jumps::bare_browse_presses_accumulate_but_cannot_outlive_the_gesture_source",
        |runtime, server| {
            use super::Input;

            let mut pages = Pages::new(runtime, server, 1);
            server.input(Motion(742., 168., 1));
            pinch(server, 2);
            server.refresh(|s| {
                s.workspace_input(Input::DeviceLost { device: 8 });
                s.input(Key(42, true, 5));
                tap(s, DOWN, 6);
                s.input(Key(42, false, 8));
                tap(s, DOWN, 9);
            });
            assert_eq!(status(server, 1).overview_number, Some(2));
            server.refresh(|s| tap(s, DOWN, 11));
            assert_eq!(status(server, 1).overview_number, Some(3));
            server.refresh(|s| {
                tap(s, UP, 13);
                tap(s, UP, 15);
                tap(s, ENTER, 17);
            });
            assert_eq!(status(server, 1).overview_number, Some(1));
            server.refresh(|s| {
                s.workspace_input(Input::DeviceLost { device: 7 });
                tap(s, TWO, 19);
            });
            assert_eq!(status(server, 1), pages.start);
            pages.passive();
            keys(&mut pages.red, &[]);
            keys(&mut pages.green, &[]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn escape_and_origin_dismiss_but_enter_commits_the_arrow_selection() {
    run(
        "overview::jumps::escape_and_origin_dismiss_but_enter_commits_the_arrow_selection",
        |runtime, server| {
            let mut pages = Pages::new(runtime, server, 0);
            server.input(Motion(100., 120., 1));
            for (time, exit) in [(2, ESC), (10, KP_ONE), (18, ENTER)] {
                shortcut(server, time);
                server.refresh(move |s| tap(s, DOWN, time + 4));
                server.call(|s| {
                    assert_eq!(pixel(s, 0, 260, 80), RED);
                    assert_eq!(pixel(s, 0, 260, 240), GREEN);
                });
                pages.passive();
                server.refresh(move |s| tap(s, exit, time + 6));
                keys(&mut pages.red, &[(SUPER, true), (SUPER, false)]);
                keys(&mut pages.green, &[]);
                if exit != ENTER {
                    assert_eq!(status(server, 0), pages.start);
                    server.call(|s| assert_eq!(pixel(s, 0, 200, 240), RED));
                    pages.passive();
                    reset(&mut pages.red);
                }
            }
            assert_eq!(status(server, 0), pages.switched());
            server.call(|s| assert_eq!(pixel(s, 0, 200, 240), GREEN));
            pages.red.expect(Event::KeyboardFocus(false));
            pages.green.expect(Event::KeyboardFocus(true));
        },
    );
}
