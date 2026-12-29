use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Command;

use yambaru::TestInput::{Button, Key, Motion};
use yambaru_harness::Surface;
use yambaru_wayland::keyboard::Profile;
use yambaru_wayland::{InitialPlacement, PlacementRules, Session};

use self::Edge::{Down, Focus, Up};
use super::common::BTN_LEFT;
use super::{Client, Event, Server, attach, head, isolated, server};

mod alt;

const ESC: u32 = 1;
const TAB: u32 = 15;
const CTRL: u32 = 29;
const A: u32 = 30;
const GRAVE: u32 = 41;
const SHIFT: u32 = 42;
const ALT: u32 = 56;
const PAGE_UP: u32 = 104;
const PAGE_DOWN: u32 = 109;
const SUPER: u32 = 125;
const EDITOR: &str = "org.example.Editor";
const OTHER: &str = "org.example.Other";

fn run(name: &str, test: fn(&Path, &Server)) {
    isolated(
        name,
        |_, exe| Command::new(exe),
        |runtime| {
            server::run_with(runtime, Session::bind_desktop_headless, |server| {
                let profile = Profile::desktop().prepare().unwrap();
                server.call(move |s| s.install_keyboard(profile));
                test(runtime, server);
            });
        },
    );
}

fn place(server: &Server, id: &str, output: Option<&str>, floating: bool) {
    let mut rules = PlacementRules::default();
    rules
        .try_insert(
            id.into(),
            InitialPlacement {
                output: output.map(String::from),
                new_workspace: false,
                floating,
            },
        )
        .unwrap();
    server.call(move |s| s.install_placement_rules(rules));
}

fn map(runtime: &Path, name: &'static str, id: &str) -> Client {
    let mut app = Client::configured(runtime, name, 320, 480);
    app.client.set_app_id(id);
    assert!(app.client.ack_configure());
    attach(&mut app, 320, [0, 255, 0]);
    app
}

fn trio(runtime: &Path) -> [Client; 3] {
    let mut a = map(runtime, "First", EDITOR);
    a.expect(Event::KeyboardFocus(true));
    let mut b = map(runtime, "Second", OTHER);
    b.expect(Event::KeyboardFocus(true));
    a.expect(Event::KeyboardFocus(false));
    let mut c = map(runtime, "Third", EDITOR);
    c.expect(Event::KeyboardFocus(true));
    b.expect(Event::KeyboardFocus(false));
    [a, b, c]
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Edge {
    Down(u32),
    Up(u32),
    Focus(bool),
}

// Compare the wire order, including the old owner's Alt up before leave.
// No consumed key may reappear in the new owner's wl_keyboard.enter array.
fn seat(app: &mut Client, expected: &[Edge]) {
    let keyboard = |e: &Event| {
        matches!(
            e,
            Event::KeyboardFocus(_) | Event::EnterKey(_) | Event::Key { .. }
        )
    };
    for &edge in expected {
        let actual = match app.take("keyboard edge", keyboard) {
            Event::KeyboardFocus(focus) => Focus(focus),
            Event::Key {
                key, pressed: true, ..
            } => Down(key),
            Event::Key {
                key,
                pressed: false,
                ..
            } => Up(key),
            event => panic!("{}: unexpected {event:?}", app.name),
        };
        assert_eq!(actual, edge, "{}", app.name);
    }
    app.sync();
    assert!(
        !app.pending.iter().any(keyboard),
        "{}: {:?}",
        app.name,
        app.pending
    );
}

fn preview(server: &Server, owner: &mut Client, code: u32, time: u32) {
    server.input(Key(ALT, true, time));
    server.refresh(move |s| s.input(Key(code, true, time + 1)));
    seat(owner, &[Down(ALT)]);
    assert_eq!(owner.client.keyboard_focus(), Some(Surface::Toplevel));
}

fn confirm(server: &Server, old: &mut Client, new: &mut Client, time: u32) {
    server.refresh(move |s| s.input(Key(ALT, false, time)));
    seat(old, &[Up(ALT), Focus(false)]);
    seat(new, &[Focus(true)]);
}

fn type_a(server: &Server, app: &mut Client, time: u32) {
    server.input(Key(A, true, time));
    server.input(Key(A, false, time + 1));
    seat(app, &[Down(A), Up(A)]);
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn recent_order_and_direction_follow_physical_presses() {
    run(
        "recent::recent_order_and_direction_follow_physical_presses",
        |runtime, server| {
            let [mut a, mut b, mut c] = trio(runtime);
            preview(server, &mut c, TAB, 1);
            seat(&mut a, &[]);
            seat(&mut b, &[]);
            // Leave Tab physically down across the new keyboard enter.
            confirm(server, &mut c, &mut b, 3);
            server.input(Key(TAB, false, 4));
            type_a(server, &mut b, 5);

            // B, C, A: a quick tap must still return to C, not continue to A.
            server.refresh(|s| {
                let owner = s.workspace_keyboard().unwrap().1.unwrap();
                s.input(Key(ALT, true, 7));
                s.input(Key(TAB, true, 8));
                s.input(Key(TAB, false, 9));
                s.input(Key(ALT, false, 10));
                assert_eq!(s.workspace_keyboard().unwrap().1, Some(owner));
            });
            seat(&mut b, &[Down(ALT), Up(ALT), Focus(false)]);
            seat(&mut c, &[Focus(true)]);

            // C, B, A: reverse reaches the offscreen first column.
            server.input(Key(SHIFT, true, 11));
            server.input(Key(ALT, true, 12));
            server.refresh(|s| s.input(Key(TAB, true, 13)));
            server.input(Key(TAB, false, 14));
            server.input(Key(SHIFT, false, 15));
            seat(&mut c, &[Down(SHIFT), Down(ALT), Up(SHIFT)]);
            confirm(server, &mut c, &mut a, 16);

            // A, C, B: two distinct presses before the first frame select B.
            server.refresh(|s| {
                s.input(Key(ALT, true, 17));
                s.input(Key(TAB, true, 18));
                s.input(Key(TAB, false, 19));
                s.input(Key(TAB, true, 20));
                s.input(Key(TAB, false, 21));
            });
            seat(&mut a, &[Down(ALT)]);
            confirm(server, &mut a, &mut b, 22);

            // B, A, C: advance twice, then reverse once with a late Shift.
            preview(server, &mut b, TAB, 23);
            server.input(Key(TAB, false, 25));
            server.refresh(|s| s.input(Key(TAB, true, 26)));
            server.input(Key(TAB, false, 27));
            server.input(Key(SHIFT, true, 28));
            server.refresh(|s| s.input(Key(TAB, true, 29)));
            server.input(Key(TAB, false, 30));
            server.input(Key(SHIFT, false, 31));
            confirm(server, &mut b, &mut a, 32);
            type_a(server, &mut a, 33);
            seat(&mut c, &[]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn escape_and_inhibition_disarm_alt_release() {
    run(
        "recent::escape_and_inhibition_disarm_alt_release",
        |runtime, server| {
            let [mut a, mut b, mut c] = trio(runtime);
            preview(server, &mut c, TAB, 1);
            server.input(Key(TAB, false, 3));
            server.refresh(|s| {
                s.input(Key(ESC, true, 4));
                s.input(Key(ESC, false, 5));
                s.input(Key(ALT, false, 6));
            });
            seat(&mut c, &[Up(ALT)]);
            type_a(server, &mut c, 7);

            preview(server, &mut c, TAB, 9);
            c.client.inhibit_shortcuts().unwrap();
            c.expect(Event::ShortcutsInhibited(true));
            server.input(Key(TAB, false, 11));
            // Wait for the output that removes the cancelled HUD before
            // expecting a fresh chord to reach the inhibited client.
            server.refresh(|s| {
                s.input(Key(ALT, false, 12));
                s.input(Motion(450., 160., 12));
            });
            seat(&mut c, &[Up(ALT)]);
            // Even the opening chord belongs to the client while inhibited.
            server.input(Key(ALT, true, 13));
            server.input(Key(TAB, true, 14));
            server.input(Key(TAB, false, 15));
            server.input(Key(ALT, false, 16));
            seat(&mut c, &[Down(ALT), Down(TAB), Up(TAB), Up(ALT)]);
            c.client.release_shortcuts().unwrap();
            c.sync();
            type_a(server, &mut c, 17);
            seat(&mut a, &[]);
            seat(&mut b, &[]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn grave_uses_applied_app_id_not_title_or_recency_alone() {
    run(
        "recent::grave_uses_applied_app_id_not_title_or_recency_alone",
        |runtime, server| {
            let [mut a, mut b, mut c] = trio(runtime);
            // A pending xdg_toplevel request is not an applied identity.
            c.client.set_app_id(OTHER);
            c.sync();
            preview(server, &mut c, GRAVE, 1);
            server.input(Key(GRAVE, false, 3));
            confirm(server, &mut c, &mut a, 4);
            type_a(server, &mut a, 5);
            seat(&mut b, &[]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn late_map_does_not_take_the_keyboard_during_preview() {
    run(
        "recent::late_map_does_not_take_the_keyboard_during_preview",
        |runtime, server| {
            place(server, "late", None, true);
            let [mut a, mut b, mut c] = trio(runtime);
            preview(server, &mut c, TAB, 1);
            server.input(Key(TAB, false, 3));
            let mut late = map(runtime, "New", "late");
            seat(&mut late, &[]);
            seat(&mut c, &[]);
            assert_eq!(c.client.keyboard_focus(), Some(Surface::Toplevel));
            confirm(server, &mut c, &mut b, 4);
            type_a(server, &mut b, 5);
            seat(&mut a, &[]);
            seat(&mut late, &[]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn switcher_keeps_typed_keys_private_without_opening_ime_admission() {
    run(
        "recent::switcher_keeps_typed_keys_private_without_opening_ime_admission",
        |runtime, server| {
            let [mut a, mut b, mut c] = trio(runtime);
            preview(server, &mut c, TAB, 1);
            server.input(Key(TAB, false, 3));

            // The workspace lab has a private IME. An open switcher must not
            // grant that authority on an ordinary desktop connection.
            let (stream, _peer) = UnixStream::pair().unwrap();
            let error = server
                .call(move |s| s.admit_input_method(stream))
                .unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
            server.input(Key(A, true, 4));
            server.refresh(|s| s.input(Key(ESC, true, 5)));
            server.input(Key(ESC, false, 6));
            server.input(Key(ALT, false, 7));
            // Even an up after the closing frame belongs to the switcher.
            server.input(Key(A, false, 8));
            seat(&mut c, &[Up(ALT)]);
            seat(&mut b, &[]);
            seat(&mut a, &[]);
            type_a(server, &mut c, 9);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn a_new_app_id_revokes_the_displayed_same_app_choice() {
    run(
        "recent::a_new_app_id_revokes_the_displayed_same_app_choice",
        |runtime, server| {
            let [mut a, mut b, mut c] = trio(runtime);
            preview(server, &mut c, GRAVE, 1);
            server.input(Key(GRAVE, false, 3));
            a.client.set_app_id(OTHER);
            a.client.surface().commit();
            a.sync();
            server.refresh(|s| {
                s.input(Key(ALT, false, 4));
                s.input(Motion(450., 160., 5));
            });
            seat(&mut c, &[Up(ALT)]);
            type_a(server, &mut c, 6);
            seat(&mut a, &[]);
            seat(&mut b, &[]);
        },
    );
}

fn page(server: &Server, key: u32, time: u32) {
    server.refresh(move |s| {
        s.input(Key(SUPER, true, time));
        s.input(Key(key, true, time + 1));
        s.input(Key(key, false, time + 2));
        s.input(Key(SUPER, false, time + 3));
    });
}

fn click(server: &Server, app: &mut Client, x: f64, time: u32) {
    server.input(Motion(x, 220., time));
    server.input(Button(BTN_LEFT, true, time + 1));
    server.input(Button(BTN_LEFT, false, time + 2));
    app.left_button(true, time + 1);
    app.left_button(false, time + 2);
    app.expect(Event::KeyboardFocus(true));
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn workspace_output_and_global_have_distinct_rings() {
    run(
        "recent::workspace_output_and_global_have_distinct_rings",
        |runtime, server| {
            let mut b = map(runtime, "Left", EDITOR);
            b.expect(Event::KeyboardFocus(true));
            let mut c = map(runtime, "Right", OTHER);
            c.expect(Event::KeyboardFocus(true));
            b.expect(Event::KeyboardFocus(false));
            let (output, first) = server.call(|s| head(s, 0));
            page(server, PAGE_DOWN, 1);
            c.expect(Event::KeyboardFocus(false));
            let mut a = map(runtime, "Next", EDITOR);
            a.expect(Event::KeyboardFocus(true));
            let next = server.call(|s| head(s, 0).1);
            assert_ne!(first, next);
            page(server, PAGE_UP, 5);
            c.expect(Event::KeyboardFocus(true));
            a.expect(Event::KeyboardFocus(false));

            place(server, "dock", Some("Yambaru-1"), false);
            let mut d = map(runtime, "Dock", "dock");
            click(server, &mut d, 800., 9);
            c.expect(Event::KeyboardFocus(false));
            click(server, &mut c, 450., 12);
            d.expect(Event::KeyboardFocus(false));
            for app in [&mut a, &mut c] {
                app.sync();
                app.pending.clear();
            }

            // C, D, A, B: skip both the other head and our inactive page.
            server.input(Key(ALT, true, 15));
            server.input(Key(CTRL, true, 16));
            server.refresh(|s| s.input(Key(TAB, true, 17)));
            server.input(Key(TAB, false, 18));
            server.input(Key(CTRL, false, 19));
            seat(&mut c, &[Down(ALT), Down(CTRL), Up(CTRL)]);
            confirm(server, &mut c, &mut b, 20);

            // B, C, D, A: release Super before cycling; the scope stays fixed.
            server.input(Key(ALT, true, 21));
            server.input(Key(SUPER, true, 22));
            server.refresh(|s| s.input(Key(TAB, true, 23)));
            server.input(Key(TAB, false, 24));
            server.input(Key(SUPER, false, 25));
            server.refresh(|s| s.input(Key(TAB, true, 26)));
            server.input(Key(TAB, false, 27));
            seat(&mut b, &[Down(ALT), Down(SUPER), Up(SUPER)]);
            seat(&mut a, &[]);
            server.call(move |s| assert_eq!(s.displayed_workspace(output).unwrap().0, first));
            confirm(server, &mut b, &mut a, 28);
            server.call(move |s| assert_eq!(s.displayed_workspace(output).unwrap().0, next));

            // A, B, C, D: global reverse reaches the other output.
            server.input(Key(ALT, true, 29));
            server.input(Key(SHIFT, true, 30));
            server.refresh(|s| s.input(Key(TAB, true, 31)));
            server.input(Key(TAB, false, 32));
            server.input(Key(SHIFT, false, 33));
            seat(&mut a, &[Down(ALT), Down(SHIFT), Up(SHIFT)]);
            confirm(server, &mut a, &mut d, 34);
            type_a(server, &mut d, 35);
            server.call(|s| assert_eq!(s.workspace_keyboard().unwrap().0, head(s, 1).0));
        },
    );
}
