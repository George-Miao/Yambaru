use super::{
    A, ALT, Client, Down, Event, Focus, Key, Server, TAB, Up, confirm, preview, run, seat, trio,
    type_a,
};
use crate::pixel;

const RIGHT_ALT: u32 = 100;

// Releasing one Alt need not damage the display. Wait for a real frame
// before the next key can change the selection.
fn repaint(owner: &mut Client) {
    owner.client.request_frame().unwrap();
    owner.expect(Event::Frame(0));
}

// Sample the padding before the labels in the three rows (C, B, A).
fn rows(server: &Server) -> [[u8; 3]; 3] {
    server.call(|s| [225, 255, 285].map(|y| pixel(s, 0, 96, y)))
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn right_alt_pressed_during_preview_keeps_browsing_after_left_alt_up() {
    run(
        "recent::alt::right_alt_pressed_during_preview_keeps_browsing_after_left_alt_up",
        |runtime, server| {
            let [mut a, mut b, mut c] = trio(runtime);
            preview(server, &mut c, TAB, 1);
            let [plain, selected, last] = rows(server);
            assert_ne!(plain, selected);
            assert_eq!(last, plain);

            server.input(Key(TAB, false, 3));
            server.input(Key(RIGHT_ALT, true, 4));
            server.input(Key(ALT, false, 5));
            repaint(&mut c);
            seat(&mut c, &[Up(ALT)]);
            seat(&mut b, &[]);
            seat(&mut a, &[]);
            assert_eq!(rows(server), [plain, selected, plain]);

            // Continue the same list and hold Tab across the keyboard enter.
            server.refresh(|s| s.input(Key(TAB, true, 6)));
            assert_eq!(rows(server), [plain, plain, selected]);
            for app in [&mut a, &mut b, &mut c] {
                seat(app, &[]);
            }

            server.refresh(|s| {
                s.input(Key(RIGHT_ALT, false, 7));
                // The clean destination frame has not yet replaced the HUD.
                s.input(Key(A, true, 8));
                s.input(Key(A, false, 9));
            });
            seat(&mut c, &[Focus(false)]);
            seat(&mut a, &[Focus(true)]);
            // Revealing A pans the strip. Look for the removed HUD colors,
            // not the previously visible client's pixels.
            assert!(
                rows(server)
                    .into_iter()
                    .all(|p| p != selected && p != plain)
            );
            server.input(Key(TAB, false, 10));
            type_a(server, &mut a, 11);
            seat(&mut c, &[]);
            seat(&mut b, &[]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn both_alts_pressed_before_tab_release_to_the_original_owner() {
    run(
        "recent::alt::both_alts_pressed_before_tab_release_to_the_original_owner",
        |runtime, server| {
            let [mut a, mut b, mut c] = trio(runtime);
            server.input(Key(RIGHT_ALT, true, 1));
            seat(&mut c, &[Down(RIGHT_ALT)]);
            preview(server, &mut c, TAB, 2);
            server.input(Key(TAB, false, 4));
            server.input(Key(RIGHT_ALT, false, 5));
            repaint(&mut c);
            seat(&mut c, &[Up(RIGHT_ALT)]);
            seat(&mut b, &[]);

            confirm(server, &mut c, &mut b, 6);
            type_a(server, &mut b, 7);
            seat(&mut a, &[]);
        },
    );
}
