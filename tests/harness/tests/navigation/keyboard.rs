use std::path::Path;

use smithay::input::keyboard::xkb;
use yambaru::TestInput::{Button, Key, Motion};
use yambaru_core::Subscription;
use yambaru_harness::ClientEvent as Event;
use yambaru_wayland::keyboard::{
    Action, Binding, Key as Match, Memory, Modifiers, Profile, Trigger,
};
use yambaru_wayland::native::Event as Input;
use yambaru_wayland::{InitialPlacement, PlacementRules};

use super::{BTN_LEFT, Client, GREEN, RED, Server, head, map, pixel, run, send, window};

pub(super) mod actions;
mod inhibitor;
mod reload;

const A: u32 = 30;
const Y: u32 = 21;
const Z: u32 = 44;
const CAPS: u32 = 58;
const SHIFT: u32 = 42;
const SUPER: u32 = 125;
pub(super) const ZOOM_IN: u32 = 63;
const ZOOM_OUT: u32 = 64;
const RESET_ZOOM: u32 = 65;

fn next_layout(key: Match, trigger: Trigger) -> Binding {
    Binding {
        key,
        trigger,
        modifiers: Modifiers::default(),
        action: Action::NextLayout,
        cooldown_ms: 0,
        label: None,
    }
}

fn profile(bindings: Vec<Binding>) -> Profile {
    Profile {
        layouts: vec!["us".into(), "de".into()],
        bindings: Some(bindings),
        ..Profile::default()
    }
}

fn install(server: &Server, profile: Profile) {
    let compiled = profile.prepare().unwrap();
    server.call(move |s| s.install_keyboard(compiled));
}

// The desktop chooses a new app's display by keyboard focus, not the
// workspace lab's open-on hint. Place both clients through a desktop rule.
pub(super) fn secondary_pair(runtime: &Path, server: &Server, colors: [[u8; 3]; 2]) -> [Client; 2] {
    let mut rules = PlacementRules::default();
    rules
        .try_insert(
            "test.zoom".into(),
            InitialPlacement {
                output: Some("Yambaru-1".into()),
                new_workspace: false,
                floating: false,
            },
        )
        .unwrap();
    server.call(move |s| s.install_placement_rules(rules));
    let pair = [0, 1].map(|index| {
        let name = ["Left", "Right"][index];
        let app = Client::configured(runtime, name, 320, 480);
        app.client.set_app_id("test.zoom");
        map(app, 1, colors[index])
    });
    // A placement rule on another monitor does not steal the keyboard.
    click(server, 1120., 0);
    pair
}

pub(super) fn zoom_bindings(server: &Server) {
    let mut profile = Profile::desktop();
    let bindings = profile.bindings.as_mut().unwrap();
    for (code, action) in [
        (ZOOM_IN, Action::ZoomIn),
        (ZOOM_OUT, Action::ZoomOut),
        (RESET_ZOOM, Action::ResetZoom),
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
}

pub(super) fn magnify(server: &Server, time: u32) {
    zoom_bindings(server);
    actions::change(server, ZOOM_IN, time);
}

fn tap(server: &Server, code: u32, time: u32) {
    server.input(Key(code, true, time));
    server.input(Key(code, false, time + 1));
}

fn click(server: &Server, x: f64, time: u32) {
    server.input(Motion(x, 240., time));
    server.input(Button(BTN_LEFT, true, time + 1));
    server.input(Button(BTN_LEFT, false, time + 2));
}

// Check the entire key stream through the sync barrier, including unexpected
// repeat, orphan release, and out-of-order edges. Keep all other evidence.
fn keys(app: &mut Client, expected: &[(u32, bool, u32)]) {
    app.sync();
    let received = app.pending.iter().filter_map(|event| match event {
        Event::Key {
            key, pressed, time, ..
        } => Some((*key, *pressed, *time)),
        _ => None,
    });
    assert!(
        received.eq(expected.iter().copied()),
        "{} expected {expected:?}: {:?}",
        app.name,
        app.pending
    );
    app.pending.retain(|e| !matches!(e, Event::Key { .. }));
}

fn pair(app: &mut Client, code: u32, time: u32) {
    keys(app, &[(code, true, time), (code, false, time + 1)]);
}

// Interpret the physical key exactly as an application would. A group number
// alone cannot establish which layouts the seat sent in wl_keyboard.keymap.
fn text(app: &Client, code: u32, expected: &str) {
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let keymap = xkb::Keymap::new_from_string(
        &context,
        app.client.keymap().unwrap().to_owned(),
        xkb::KEYMAP_FORMAT_TEXT_V1,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .unwrap();
    let mut state = xkb::State::new(&keymap);
    let (depressed, latched, locked, group) = app
        .pending
        .iter()
        .rev()
        .find_map(|e| match e {
            Event::Modifiers {
                depressed,
                latched,
                locked,
                group,
                ..
            } => Some((*depressed, *latched, *locked, *group)),
            _ => None,
        })
        .expect("focused client must receive XKB modifiers");
    state.update_mask(depressed, latched, locked, 0, 0, group);
    assert_eq!(
        state.key_get_utf8(xkb::Keycode::new(code + 8)),
        expected,
        "{}: {:?}",
        app.name,
        app.pending
    );
}

fn editor(runtime: &Path, server: &Server, color: [u8; 3]) -> Client {
    server.call(|s| s.workspace_open_on(0).unwrap());
    let app = Client::configured(runtime, "Editor", 320, 480);
    app.client.shell().1.set_app_id("test.editor".into());
    let mut app = map(app, 0, color);
    app.expect(Event::Keymap);
    app.expect(Event::KeyboardFocus(true));
    app.sync();
    app
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn layout_follows_root_across_focus_and_transfer() {
    run(
        "keyboard::layout_follows_root_across_focus_and_transfer",
        per_window,
    );
}

fn per_window(runtime: &Path, server: &Server) {
    let configure = || Profile {
        memory: Memory::PerWindow,
        caps_lock: Some(true),
        repeat_delay_ms: 310,
        repeat_rate_hz: 27,
        ..profile(vec![next_layout(
            Match::Symbol("z".into()),
            Trigger::Release,
        )])
    };
    install(server, configure());
    let mut red = editor(runtime, server, RED);
    red.expect(Event::RepeatInfo {
        rate: 27,
        delay: 310,
    });
    text(&red, Y, "Y");
    tap(server, CAPS, 1);
    pair(&mut red, CAPS, 1);
    text(&red, Y, "y");
    // Reinstalling the same startup profile must not reassert Caps Lock.
    install(server, configure());
    server.input(Key(Z, true, 3));
    keys(&mut red, &[]);
    text(&red, Y, "y");
    server.input(Key(Z, false, 4));
    keys(&mut red, &[]);
    text(&red, Y, "z");

    server.refresh(|s| {
        let (_, destination) = head(s, 1);
        let desktop = s.workspace_scene().unwrap().desktop();
        let id = desktop.windows().next().unwrap();
        s.workspace_subscribe(destination, "docs", Subscription::Saved)
            .unwrap();
        s.workspace_share(id, "docs").unwrap();
    });
    red.output();
    let mut green = editor(runtime, server, GREEN);
    red.expect(Event::KeyboardFocus(false));
    text(&green, Y, "y");
    tap(server, Y, 5);
    pair(&mut green, Y, 5);
    click(server, 150., 7);
    green.expect(Event::KeyboardFocus(false));
    red.expect(Event::KeyboardFocus(true));
    tap(server, Z, 10);
    pair(&mut red, Z, 10);
    text(&red, Z, "y");

    // A click into the passive copy changes output and feedback, not group.
    click(server, 800., 12);
    red.expect(Event::PreferredScale(180));
    server.call(|s| assert_eq!(pixel(s, 1, 160, 250), RED));
    tap(server, Y, 15);
    keys(&mut red, &[]);
    text(&red, Y, "y");
    tap(server, Y, 17);
    pair(&mut red, Y, 17);
    keys(&mut green, &[]);
    for app in [red, green] {
        assert!(
            !app.pending
                .iter()
                .any(|e| matches!(e, Event::Keymap | Event::KeyboardFocus(_))),
            "{:?}",
            app.pending
        );
    }
}

fn idle_editor(runtime: &Path, server: &Server) -> Client {
    let mut app = editor(runtime, server, GREEN);
    // Initial focus can schedule an activation repaint after the mapping
    // frame. Wait for a post-focus client frame before measuring seat timers.
    super::attach(&mut app, 320, GREEN);
    assert_eq!(server.call(|s| s.deadline()), None);
    app
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn repeat_uses_the_seat_deadline() {
    run(
        "keyboard::repeat_uses_the_seat_deadline",
        |runtime, server| {
            let setup = |rate| Profile {
                repeat_delay_ms: 80,
                repeat_rate_hz: rate,
                ..profile(vec![next_layout(Match::Code(Z), Trigger::Repeat)])
            };
            install(server, setup(1));
            let mut app = idle_editor(runtime, server);
            app.expect(Event::RepeatInfo { rate: 1, delay: 80 });
            text(&app, Y, "y");
            app.pending.clear();
            // Observe the initial action and its repeat on the client socket.
            // A render deadline or other wake is not evidence of a repeat.
            server.input(Key(A, true, 1));
            server.input(Key(Z, true, 2));
            for expected in [1, 0] {
                let update = app.take("layout change", |e| matches!(e, Event::Modifiers { .. }));
                assert!(
                    matches!(update, Event::Modifiers { group, .. } if group == expected),
                    "{update:?}"
                );
            }
            server.input(Key(Z, false, 3));
            server.input(Key(A, false, 4));
            keys(&mut app, &[(A, true, 1), (A, false, 4)]);
            assert_eq!(server.call(|s| s.deadline()), None);
            install(server, setup(0));
            app.expect(Event::RepeatInfo { rate: 0, delay: 80 });
            server.input(Key(Z, true, 5));
            keys(&mut app, &[]);
            text(&app, Y, "z");
            assert_eq!(server.call(|s| s.deadline()), None);
            server.input(Key(Z, false, 6));
            keys(&mut app, &[]);
        },
    );
}
