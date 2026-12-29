use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use yambaru::TestInput::RemoveOutput;
use yambaru_wayland::Session;
use yambaru_wayland::keyboard::{Action, Binding, Key, Modifiers, Profile, Trigger};
use yambaru_wayland::native::Event;

use super::{
    Client, ClientEvent, Idle, Probe, RED, Resumed, Server, attach, isolated, pixel, server,
};

const DELAY: Duration = Duration::from_secs(120);
const SUPER: u32 = 125;
const I: u32 = 23;

fn run(name: &str, check: fn(&Path, &Server)) {
    isolated(
        name,
        |_, exe| Command::new(exe),
        |runtime| {
            server::run_with(runtime, Session::bind_desktop_headless, |server| {
                let mut profile = Profile::desktop();
                profile.bindings.as_mut().unwrap().push(Binding {
                    key: Key::Code(I),
                    modifiers: Modifiers {
                        logo: true,
                        ..Modifiers::default()
                    },
                    trigger: Trigger::Press,
                    action: Action::TogglePresentation,
                    cooldown_ms: 0,
                    label: None,
                });
                let profile = profile.prepare().unwrap();
                server.call(move |s| {
                    s.install_keyboard(profile);
                    s.set_idle_lock(Some(DELAY)).unwrap();
                });
                check(runtime, server);
            });
        },
    );
}

fn edge(s: &mut Session, code: u32, down: bool, time: u32) {
    s.workspace_input(Event::Key {
        device: 1,
        code,
        down,
        time,
        cancelled: false,
    });
}

fn toggle(s: &mut Session) {
    for (index, code) in [SUPER, I, I, SUPER].into_iter().enumerate() {
        edge(s, code, index < 2, index as u32 + 1);
    }
}

#[test]
#[ignore = "requires the private desktop fixture"]
fn seat_pause_and_visible_inhibitor_are_independent() {
    run(
        "presentation::seat_pause_and_visible_inhibitor_are_independent",
        |runtime, server| {
            let mut app = Client::configured(runtime, "Slides", 320, 480);
            assert!(app.client.ack_configure());
            attach(&mut app, 320, RED);
            let mut probe = Probe::bind(&mut app);
            let _watch = probe.watch(0);
            probe.expect(&mut app, &[Idle(0)]);
            let background = server.call(|s| pixel(s, 1, 12, 672));
            server.call(toggle);
            probe.expect(&mut app, &[Resumed(0)]);
            attach(&mut app, 320, RED);
            server.call(move |s| {
                assert!(s.presenting());
                assert!(s.idle_lock_deadline().is_none());
                assert_eq!(pixel(s, 0, 8, 448), RED);
                assert_eq!(pixel(s, 1, 12, 672), background);
            });
            let inhibitor = probe.inhibit(&app);
            probe.expect(&mut app, &[]);
            server.call(toggle);
            probe.expect(&mut app, &[]);
            attach(&mut app, 320, RED);
            server.call(move |s| {
                assert!(!s.presenting());
                assert!(s.idle_lock_deadline().is_none());
                assert_eq!(pixel(s, 0, 8, 448), RED);
                assert_eq!(pixel(s, 1, 12, 672), background);
            });
            let start = Instant::now();
            inhibitor.destroy();
            probe.expect(&mut app, &[Idle(0)]);
            assert!(
                !app.pending
                    .iter()
                    .any(|event| matches!(event, ClientEvent::Key { key: I, .. }))
            );
            server.call(move |s| assert!(s.idle_lock_deadline().unwrap() >= start + DELAY));
            server.call(toggle);
            server.call(|s| {
                assert!(s.request_lock());
                assert!(s.locked());
                assert!(!s.presenting());
            });
        },
    );
}

#[test]
#[ignore = "requires the private desktop fixture"]
fn removing_the_last_display_or_shortcut_cannot_strand_a_pause() {
    run(
        "presentation::removing_the_last_display_or_shortcut_cannot_strand_a_pause",
        |runtime, server| {
            let mut app = Client::configured(runtime, "Slides", 320, 480);
            app.present(320, 480);
            server.call(toggle);
            server.input(RemoveOutput(1));
            server.call(|s| assert!(s.presenting()));
            server.input(RemoveOutput(0));
            server.call(|s| assert!(!s.presenting()));
            server.refresh(|s| {
                s.workspace_replug(0).unwrap();
            });
            server.call(|s| assert!(s.idle_lock_deadline().is_some()));
            server.call(toggle);
            let replacement = Profile {
                layouts: vec!["de".into()],
                ..Profile::desktop()
            }
            .prepare()
            .unwrap();
            server.call(move |s| {
                assert!(s.presenting());
                edge(s, SUPER, true, 10);
                s.install_keyboard(replacement);
                assert!(!s.presenting());
                // The old map remains installed until Super is released. It
                // must not start a new pause with a binding that no longer
                // exists.
                edge(s, I, true, 11);
                edge(s, I, false, 12);
                edge(s, SUPER, false, 13);
            });
            server.call(|s| {
                assert!(!s.presenting());
                assert!(s.idle_lock_deadline().is_some());
            });
        },
    );
}
