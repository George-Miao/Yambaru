use std::process::Command;

use yambaru::TestInput::{Button, Key, Motion};
use yambaru_harness::Surface;
use yambaru_wayland::WorkspaceMode::{Idle, KeyMode};
use yambaru_wayland::keyboard::{Action, Binding, Key as Match, Modifiers, Profile, Trigger};
use yambaru_wayland::{InitialPlacement, PlacementRules, Session, WorkspaceMode};

use super::common::BTN_LEFT;
use super::{Client, Event, Server, head, isolated, server};

const ESC: u32 = 1;
const D: u32 = 32;
const G: u32 = 34;
const B: u32 = 48;
const M: u32 = 50;
const SUPER: u32 = 125;

fn binding(code: u32, action: Action) -> Binding {
    Binding {
        key: Match::Code(code),
        modifiers: Modifiers::default(),
        action,
        trigger: Trigger::Press,
        cooldown_ms: 0,
        label: None,
    }
}

fn install(s: &mut Session) {
    let mut profile = Profile::desktop();
    let mut prefix = binding(D, Action::EnterMode("Arrange".into()));
    prefix.modifiers.logo = true;
    profile.bindings.as_mut().unwrap().push(prefix);
    profile.modes.insert(
        "Arrange".into(),
        vec![binding(M, Action::EnterMode("More".into()))],
    );
    profile.modes.insert(
        "More".into(),
        vec![
            binding(G, Action::TogglePresentation),
            binding(B, Action::ShortcutHelp),
        ],
    );
    s.install_keyboard(profile.prepare().unwrap());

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
    s.install_placement_rules(rules);
}

fn run(name: &str, test: fn(&Server, &mut Client)) {
    isolated(
        name,
        |_, exe| Command::new(exe),
        |runtime| {
            server::run_with(runtime, Session::bind_desktop_headless, |server| {
                server.call(install);
                let mut left = Client::configured(runtime, "Editor", 320, 480);
                left.present(320, 480);
                left.expect(Event::KeyboardFocus(true));
                let mut dock = Client::configured(runtime, "Dock", 320, 480);
                dock.client.set_app_id("dock");
                dock.present(320, 480);
                server.input(Motion(800., 220., 1));
                server.input(Button(BTN_LEFT, true, 2));
                server.input(Button(BTN_LEFT, false, 3));
                dock.left_button(true, 2);
                dock.left_button(false, 3);
                dock.expect(Event::KeyboardFocus(true));
                left.expect(Event::KeyboardFocus(false));
                // Neither the primary output nor the pointer owns the keyboard.
                server.refresh(|s| s.input(Motion(100., 220., 4)));
                frame(server, KeyMode, |s| prefix(s, 5));
                keys(&mut dock, &[(SUPER, true, 5), (SUPER, false, 8)]);
                test(server, &mut dock);
                keys(&mut left, &[]);
                assert_eq!(dock.client.keyboard_focus(), Some(Surface::Toplevel));
            });
        },
    );
}

fn mode(s: &Session) -> WorkspaceMode {
    assert_eq!(s.workspace_keyboard().unwrap().0, head(s, 1).0);
    assert_eq!(s.workspace_status(0).unwrap().mode, Idle);
    s.workspace_status(1).unwrap().mode
}

fn frame(
    server: &Server,
    expected: WorkspaceMode,
    change: impl FnOnce(&mut Session) + Send + 'static,
) {
    server.refresh(move |s| {
        let before = mode(s);
        change(s);
        assert_eq!(mode(s), before);
    });
    assert_eq!(server.call(|s| mode(s)), expected);
}

fn tap(s: &mut Session, code: u32, time: u32) {
    s.input(Key(code, true, time));
    s.input(Key(code, false, time + 1));
}

fn prefix(s: &mut Session, time: u32) {
    s.input(Key(SUPER, true, time));
    tap(s, D, time + 1);
    s.input(Key(SUPER, false, time + 3));
}

fn keys(app: &mut Client, expected: &[(u32, bool, u32)]) {
    app.sync();
    let mut edges = expected.iter().copied();
    app.pending.retain(|event| match *event {
        Event::Key {
            key, pressed, time, ..
        } => {
            assert_eq!(edges.next(), Some((key, pressed, time)), "{}", app.name);
            false
        }
        Event::KeyboardFocus(_) | Event::EnterKey(_) => panic!("{}: {event:?}", app.name),
        _ => true,
    });
    assert_eq!(edges.next(), None, "{}", app.name);
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn unbound_keys_and_escape_stay_private_through_retirement() {
    run(
        "modes::unbound_keys_and_escape_stay_private_through_retirement",
        |server, app| {
            server.input(Key(G, true, 9));
            app.client.request_frame().unwrap();
            app.expect(Event::Frame(0));
            assert_eq!(server.call(|s| mode(s)), KeyMode);
            frame(server, Idle, |s| {
                tap(s, ESC, 10);
                tap(s, M, 12);
            });
            server.input(Key(G, false, 14));
            server.call(|s| tap(s, G, 15));
            keys(app, &[(G, true, 15), (G, false, 16)]);
            assert!(!server.call(|s| s.presenting()));
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn only_the_first_command_in_the_visible_submap_runs() {
    run(
        "modes::only_the_first_command_in_the_visible_submap_runs",
        |server, app| {
            frame(server, KeyMode, |s| {
                tap(s, M, 9);
                // This key belongs to More, which has not appeared yet.
                tap(s, G, 11);
            });
            assert!(!server.call(|s| s.presenting()));
            frame(server, Idle, |s| {
                tap(s, G, 13);
                tap(s, B, 15);
                assert!(!s.presenting());
            });
            // Dispatch the deferred command after the clean frame and all ups.
            app.client.request_frame().unwrap();
            app.expect(Event::Frame(0));
            server.call(|s| {
                assert!(s.presenting());
                assert_eq!(mode(s), Idle);
                tap(s, G, 17);
            });
            keys(app, &[(G, true, 17), (G, false, 18)]);
            assert!(server.call(|s| s.presenting()));
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn profile_replacement_retires_the_list_and_its_prefix() {
    run(
        "modes::profile_replacement_retires_the_list_and_its_prefix",
        |server, app| {
            let replacement = Profile::desktop().prepare().unwrap();
            server.input(Key(G, true, 9));
            frame(server, Idle, move |s| s.install_keyboard(replacement));
            server.input(Key(G, false, 10));
            server.call(|s| prefix(s, 11));
            keys(
                app,
                &[
                    (SUPER, true, 11),
                    (D, true, 12),
                    (D, false, 13),
                    (SUPER, false, 14),
                ],
            );
            assert_eq!(server.call(|s| mode(s)), Idle);
        },
    );
}
