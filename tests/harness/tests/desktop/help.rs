use std::path::Path;
use std::process::Command;

use yambaru::TestInput::{Key, Motion};
use yambaru_harness::Surface;
use yambaru_wayland::keyboard::{Action, Binding, Key as Match, Modifiers, Profile, Trigger};
use yambaru_wayland::{InitialPlacement, PlacementRules, Session, WorkspaceMode, WorkspaceStatus};

use super::{Client, Event, Server, head, isolated, pixel, server};

const ESC: u32 = 1;
const BACKSPACE: u32 = 14;
const A: u32 = 30;
const Z: u32 = 44;
const F1: u32 = 59;
const F2: u32 = 60;
const UP: u32 = 103;
const PAGE_UP: u32 = 104;
const DOWN: u32 = 108;
const PAGE_DOWN: u32 = 109;
const SUPER: u32 = 125;

fn run(name: &str, test: fn(&Path, &Server, &mut Client)) {
    isolated(
        name,
        |_, exe| Command::new(exe),
        |runtime| {
            server::run_with(runtime, Session::bind_desktop_headless, |server| {
                let keys = Profile::desktop().prepare().unwrap();
                server.call(move |s| s.install_keyboard(keys));
                let mut app = Client::configured(runtime, "Editor", 320, 480);
                app.present(320, 480);
                app.expect(Event::KeyboardFocus(true));
                test(runtime, server, &mut app);
            });
        },
    );
}

fn shown(s: &Session) -> [WorkspaceStatus; 2] {
    [0, 1].map(|index| s.workspace_status(index).unwrap())
}

// Neither opening nor removal is public until the frame lands. Search and
// selection must not change any other field on either display.
fn frame(server: &Server, mode: WorkspaceMode, change: impl FnOnce(&mut Session) + Send + 'static) {
    let mut expected = server.call(|s| shown(s));
    server.refresh(move |s| {
        change(s);
        assert_eq!(shown(s), expected);
    });
    expected[0].mode = mode;
    assert_eq!(server.call(|s| shown(s)), expected);
}

fn tap(s: &mut Session, code: u32, time: u32) {
    s.input(Key(code, true, time));
    s.input(Key(code, false, time + 1));
}

fn chord(s: &mut Session, code: u32, time: u32) {
    s.input(Key(SUPER, true, time));
    tap(s, code, time + 1);
    s.input(Key(SUPER, false, time + 3));
}

// Include every edge up to a wire barrier. A consumed down must not be
// replayed in the pressed-key array of a new wl_keyboard.enter either.
fn keys(app: &mut Client, expected: &[(u32, bool, u32)]) {
    app.sync();
    let received = app.pending.iter().filter_map(|event| match *event {
        Event::Key {
            key, pressed, time, ..
        } => Some((key, pressed, time)),
        Event::EnterKey(_) | Event::KeyboardFocus(_) => {
            panic!("{}: unexpected focus change", app.name)
        }
        _ => None,
    });
    assert!(
        received.eq(expected.iter().copied()),
        "{}: unexpected keyboard stream",
        app.name
    );
    app.pending.retain(|e| !matches!(e, Event::Key { .. }));
}

// Sample the middle of the static editor display, away from the search
// field. Filtering should repaint the rows, not just echo the query.
fn rows(server: &Server) -> [[u8; 3]; 512] {
    server.call(|s| std::array::from_fn(|i| pixel(s, 0, 64 + 16 * (i % 32), 128 + 14 * (i / 32))))
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn search_stays_on_the_keyboard_display_until_escape_is_presented() {
    run(
        "help::search_stays_on_the_keyboard_display_until_escape_is_presented",
        |runtime, server, app| {
            let mut rules = PlacementRules::default();
            rules
                .try_insert(
                    "dock".into(),
                    InitialPlacement {
                        output: Some("Yambaru-1".into()),
                        new_workspace: false,
                        floating: false,
                    },
                )
                .unwrap();
            server.call(move |s| s.install_placement_rules(rules));
            let mut dock = Client::configured(runtime, "Dock", 320, 480);
            dock.client.set_app_id("dock");
            dock.present(320, 480);
            dock.expect(Event::PreferredScale(180));
            server.refresh(|s| s.input(Motion(800., 220., 1)));
            dock.expect(Event::PointerFocus(Some(Surface::Toplevel)));
            let secondary = server.call(|s| {
                assert_eq!(s.workspace_keyboard().unwrap().0, head(s, 0).0);
                pixel(s, 1, 450, 360)
            });
            let editor = rows(server);
            frame(server, WorkspaceMode::Help, |s| chord(s, F1, 2));
            keys(app, &[(SUPER, true, 2), (SUPER, false, 5)]);
            let all = rows(server);
            assert!(all != editor);
            assert_eq!(server.call(|s| pixel(s, 1, 450, 360)), secondary);

            frame(server, WorkspaceMode::Help, |s| {
                tap(s, DOWN, 6);
                tap(s, UP, 8);
                tap(s, PAGE_DOWN, 10);
                tap(s, PAGE_UP, 12);
                tap(s, Z, 14);
                tap(s, Z, 16);
            });
            assert!(rows(server) != all);
            frame(server, WorkspaceMode::Help, |s| {
                tap(s, BACKSPACE, 18);
                tap(s, BACKSPACE, 20);
            });
            assert!(rows(server) == all);
            keys(app, &[]);

            // A stays held across the removal. Even a complete new pair
            // before the clean frame is still private.
            frame(server, WorkspaceMode::Idle, |s| {
                s.input(Key(A, true, 22));
                tap(s, ESC, 23);
                tap(s, Z, 25);
            });
            assert!(rows(server) == editor);
            server.input(Key(A, false, 27));
            server.call(|s| tap(s, A, 28));
            keys(app, &[(A, true, 28), (A, false, 29)]);
            assert_eq!(app.client.keyboard_focus(), Some(Surface::Toplevel));
            keys(&mut dock, &[]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn inhibition_and_profile_replacement_retire_active_help() {
    run(
        "help::inhibition_and_profile_replacement_retire_active_help",
        |_, server, app| {
            let idle = server.call(|s| shown(s));
            frame(server, WorkspaceMode::Help, |s| chord(s, F1, 1));
            frame(server, WorkspaceMode::Help, |s| tap(s, A, 5));
            const LABEL: &str = "Private shortcut index";
            let replacement = Profile {
                bindings: Some(vec![Binding {
                    key: Match::Code(F2),
                    modifiers: Modifiers {
                        logo: true,
                        ..Modifiers::default()
                    },
                    action: Action::ShortcutHelp,
                    trigger: Trigger::Press,
                    cooldown_ms: 0,
                    label: Some(LABEL.into()),
                }]),
                ..Profile::default()
            }
            .prepare()
            .unwrap();
            frame(server, WorkspaceMode::Idle, move |s| {
                s.install_keyboard(replacement)
            });
            server.call(|s| chord(s, F1, 7));
            keys(
                app,
                &[
                    (SUPER, true, 1),
                    (SUPER, false, 4),
                    (SUPER, true, 7),
                    (F1, true, 8),
                    (F1, false, 9),
                    (SUPER, false, 10),
                ],
            );
            frame(server, WorkspaceMode::Help, |s| chord(s, F2, 11));
            server.input(Key(A, true, 15));
            app.client.inhibit_shortcuts().unwrap();
            app.expect(Event::ShortcutsInhibited(true));
            app.client.request_frame().unwrap();
            app.expect(Event::Frame(0));
            assert_eq!(server.call(|s| shown(s)), idle);
            server.input(Key(A, false, 16));
            server.call(|s| chord(s, F2, 17));
            keys(
                app,
                &[
                    (SUPER, true, 11),
                    (SUPER, false, 14),
                    (SUPER, true, 17),
                    (F2, true, 18),
                    (F2, false, 19),
                    (SUPER, false, 20),
                ],
            );
            assert!(!app.client.keymap().unwrap().contains(LABEL));
            app.client.release_shortcuts().unwrap();
            app.sync();
            server.call(|s| tap(s, A, 21));
            keys(app, &[(A, true, 21), (A, false, 22)]);
        },
    );
}
