use super::{
    A, Action, BLUE, Binding, Client, Event, GREEN, Match, Modifiers, Motion, Path, Profile, RED,
    Server, Trigger, desktop, focus, install, keys, pair, pixel, reset, resize, resize_pair, tap,
    window,
};

const MASTER: u32 = 63;
const MORE: u32 = 64;
const LESS: u32 = 65;
const WIDTH: u32 = 66;
const DECK: u32 = 67;
const DOWN: u32 = 108;

fn tiles(runtime: &Path, server: &Server) -> [Client; 3] {
    let mut profile = Profile::desktop();
    let bindings = profile.bindings.as_mut().unwrap();
    for (code, action) in [
        (MASTER, Action::ToggleLayout),
        (MORE, Action::IncreaseMasterCount),
        (LESS, Action::DecreaseMasterCount),
        (WIDTH, Action::CycleMasterWidth),
        (DECK, Action::ToggleDeck),
    ] {
        bindings.push(Binding {
            key: Match::Code(code),
            modifiers: Modifiers::default(),
            action,
            trigger: Trigger::Press,
            cooldown_ms: 0,
            label: None,
        });
    }
    install(server, profile);
    let mut apps = [
        window(runtime, server, 0, "Left", RED),
        window(runtime, server, 0, "Middle", GREEN),
        window(runtime, server, 0, "Last", BLUE),
    ];
    apps[2].expect(Event::KeyboardFocus(true));
    server.input(Motion(800., 240., 1));
    for app in &mut apps {
        reset(app);
    }
    apps
}

// Sample the very last master pixel and the very first stack pixel on
// both rows. Committing a configure without painting it cannot pass.
fn boundary(server: &Server, width: usize, rows: [[[u8; 3]; 2]; 2]) {
    server.call(move |s| {
        for (y, expected) in [120, 360].into_iter().zip(rows) {
            assert_eq!([pixel(s, 0, width - 1, y), pixel(s, 0, width, y)], expected);
        }
    });
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn master_settings_survive_deck_and_restore_the_scrolled_strip() {
    desktop(
        "keyboard::actions::master::master_settings_survive_deck_and_restore_the_scrolled_strip",
        |runtime, server| {
            let [mut a, mut b, mut c] = tiles(runtime, server);
            tap(server, MORE, 2);
            tap(server, WIDTH, 4);
            // Overflow centers the 320-wide last column on this 640-wide head.
            boundary(server, 160, [[GREEN, BLUE]; 2]);
            tap(server, MASTER, 6);
            resize_pair([(&mut b, GREEN, 240), (&mut c, BLUE, 240)]);
            boundary(server, 320, [[RED, GREEN], [RED, BLUE]]);
            tap(server, MORE, 8);
            resize_pair([(&mut a, RED, 240), (&mut c, BLUE, 480)]);
            boundary(server, 320, [[RED, BLUE], [GREEN, BLUE]]);
            // The final stack member cannot become another master.
            tap(server, MORE, 10);
            tap(server, WIDTH, 12);
            resize([
                (&mut a, RED, 426, 240),
                (&mut b, GREEN, 426, 240),
                (&mut c, BLUE, 214, 480),
            ]);
            boundary(server, 426, [[RED, BLUE], [GREEN, BLUE]]);
            tap(server, DECK, 14);
            resize_pair([(&mut a, RED, 480), (&mut c, BLUE, 480)]);
            boundary(server, 320, [[RED, BLUE]; 2]);
            for (time, width) in [(16, 426), (18, 213)] {
                tap(server, WIDTH, time);
                resize([(&mut a, RED, width, 480), (&mut c, BLUE, 640 - width, 480)]);
                boundary(server, width as usize, [[RED, BLUE]; 2]);
            }
            tap(server, DECK, 20);
            resize([(&mut a, RED, 426, 240), (&mut c, BLUE, 214, 480)]);
            boundary(server, 426, [[RED, BLUE], [GREEN, BLUE]]);
            tap(server, LESS, 22);
            resize([
                (&mut a, RED, 426, 480),
                (&mut b, GREEN, 214, 240),
                (&mut c, BLUE, 214, 240),
            ]);
            boundary(server, 426, [[RED, GREEN], [RED, BLUE]]);
            tap(server, LESS, 24);
            tap(server, MASTER, 26);
            resize_pair([(&mut b, GREEN, 480), (&mut c, BLUE, 480)]);
            boundary(server, 160, [[GREEN, BLUE]; 2]);
            tap(server, A, 28);
            pair(&mut c, A, 28);
            for app in [&mut a, &mut b, &mut c] {
                keys(app, &[]);
                assert!(
                    !app.pending
                        .iter()
                        .any(|e| matches!(e, Event::KeyboardFocus(_)))
                );
            }
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn deck_promotion_and_demotion_follow_the_focused_member() {
    desktop(
        "keyboard::actions::master::deck_promotion_and_demotion_follow_the_focused_member",
        |runtime, server| {
            let [mut a, mut b, mut c] = tiles(runtime, server);
            super::change(server, DECK, 2);
            focus(server, &mut c, &mut b, DOWN, 4);
            boundary(server, 320, [[RED, GREEN]; 2]);
            c.client.request_frame().unwrap();
            c.sync();
            assert!(!c.pending.contains(&Event::Frame(0)));
            tap(server, MORE, 10);
            resize_pair([(&mut a, RED, 240), (&mut b, GREEN, 240)]);
            c.expect(Event::Frame(0));
            boundary(server, 320, [[RED, BLUE], [GREEN, BLUE]]);
            tap(server, A, 12);
            pair(&mut b, A, 12);
            tap(server, LESS, 14);
            resize_pair([(&mut a, RED, 480), (&mut b, GREEN, 480)]);
            boundary(server, 320, [[RED, GREEN]; 2]);
            tap(server, A, 16);
            pair(&mut b, A, 16);
            keys(&mut c, &[]);
            assert!(
                !b.pending
                    .iter()
                    .any(|e| matches!(e, Event::KeyboardFocus(_)))
            );
            assert!(!c.pending.contains(&Event::KeyboardFocus(true)));
            focus(server, &mut b, &mut c, DOWN, 18);
            boundary(server, 320, [[RED, BLUE]; 2]);
        },
    );
}
