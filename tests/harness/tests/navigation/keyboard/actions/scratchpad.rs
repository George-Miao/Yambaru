use super::{
    A, Client, Event, GREEN, Key, Motion, PAGE_DOWN, PAGE_UP, RED, SHIFT, SUPER, Server, Surface,
    desktop, editor, head, keys, pair, pixel, reset, tap, window,
};

const MINUS: u32 = 12;
const CTRL: u32 = 29;

fn chord(server: &Server, modifier: Option<u32>, key: u32, time: u32) {
    server.input(Key(SUPER, true, time));
    if let Some(code) = modifier {
        server.input(Key(code, true, time + 1));
    }
    server.refresh(move |s| s.input(Key(key, true, time + 2)));
    server.input(Key(key, false, time + 3));
    if let Some(code) = modifier {
        server.input(Key(code, false, time + 4));
    }
    server.input(Key(SUPER, false, time + 5));
}

fn resize(app: &mut Client, height: i32, color: [u8; 3]) {
    app.sync();
    let serial = app.client.pending_configure().expect("resize configure");
    app.expect(Event::Configure {
        serial,
        width: 320,
        height,
    });
    assert!(app.client.ack_configure());
    let frame = app.client.commit_acked(320, height, color).unwrap();
    app.expect(Event::Frame(frame));
}

fn focus(app: &mut Client, focused: bool) {
    reset(app);
    assert_eq!(
        app.client.keyboard_focus(),
        focused.then_some(Surface::Toplevel),
        "{}",
        app.name
    );
}

fn overlay(server: &Server, color: Option<[u8; 3]>) {
    server.call(move |s| {
        for (x, y) in [(159, 240), (480, 240), (240, 59), (240, 420)] {
            assert!(![RED, GREEN].contains(&pixel(s, 0, x, y)));
        }
        for (x, y) in [(160, 60), (479, 419), (320, 240)] {
            let actual = pixel(s, 0, x, y);
            if let Some(expected) = color {
                assert_eq!(actual, expected);
            } else {
                assert!(![RED, GREEN].contains(&actual));
            }
        }
    });
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn cycle_from_the_last_stash_and_release_to_the_original_columns() {
    desktop(
        "keyboard::actions::scratchpad::cycle_from_the_last_stash_and_release_to_the_original_columns",
        |runtime, server| {
            let mut left = window(runtime, server, 0, "Left", RED);
            let mut right = editor(runtime, server, GREEN);
            server.input(Motion(800., 240., 1));
            let columns = || server.call(|s| [pixel(s, 0, 319, 20), pixel(s, 0, 320, 20)]);
            assert_eq!(columns(), [RED, GREEN]);
            chord(server, Some(SHIFT), MINUS, 2);
            focus(&mut right, false);
            focus(&mut left, true);
            assert!(!columns().contains(&GREEN));
            chord(server, Some(SHIFT), MINUS, 8);
            focus(&mut left, false);
            overlay(server, None);

            chord(server, None, MINUS, 14);
            resize(&mut left, 360, RED);
            focus(&mut left, true);
            focus(&mut right, false);
            overlay(server, Some(RED));
            chord(server, Some(CTRL), MINUS, 20);
            resize(&mut right, 360, GREEN);
            focus(&mut left, false);
            focus(&mut right, true);
            overlay(server, Some(GREEN));
            tap(server, A, 26);
            pair(&mut right, A, 26);
            keys(&mut left, &[]);

            chord(server, Some(SHIFT), MINUS, 28);
            resize(&mut right, 480, GREEN);
            focus(&mut right, true);
            chord(server, Some(CTRL), MINUS, 34);
            focus(&mut right, false);
            focus(&mut left, true);
            server.call(|s| assert_eq!(pixel(s, 0, 320, 240), RED));
            chord(server, Some(SHIFT), MINUS, 40);
            resize(&mut left, 480, RED);
            assert_eq!(columns(), [RED, GREEN]);
            focus(&mut left, true);
            tap(server, A, 46);
            pair(&mut left, A, 46);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn switching_dismisses_the_pad_without_losing_focusless_access() {
    desktop(
        "keyboard::actions::scratchpad::switching_dismisses_the_pad_without_losing_focusless_access",
        |runtime, server| {
            let mut app = editor(runtime, server, GREEN);
            server.input(Motion(800., 240., 1));
            let page = || server.call(|s| head(s, 0));
            let home = page();
            chord(server, Some(SHIFT), MINUS, 2);
            focus(&mut app, false);
            chord(server, None, PAGE_DOWN, 8);
            assert_ne!(page(), home);
            chord(server, Some(CTRL), MINUS, 14);
            resize(&mut app, 360, GREEN);
            focus(&mut app, true);
            overlay(server, Some(GREEN));

            chord(server, None, PAGE_UP, 20);
            assert_eq!(page(), home);
            focus(&mut app, false);
            overlay(server, None);
            tap(server, A, 26);
            keys(&mut app, &[]);

            // The retained float already fits. No resize is needed to type.
            chord(server, None, MINUS, 28);
            focus(&mut app, true);
            overlay(server, Some(GREEN));
            tap(server, A, 34);
            pair(&mut app, A, 34);
            chord(server, None, MINUS, 36);
            focus(&mut app, false);
            overlay(server, None);
        },
    );
}
