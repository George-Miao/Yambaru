use std::os::unix::net::UnixStream;
use std::sync::Arc;

use wayland_server::ListeningSocket;

use crate::native::{Event, replay_keys, with_release};
use crate::session::keyboard::{Action, Binding, Key, Profile, Request, Trigger};
use crate::session::tests::attach;
use crate::session::{Session, Target, TestInput};

fn with_desktop(test: impl FnOnce(&mut Session)) {
    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("lock-input")).unwrap();
    let mut session = Session::new(
        listener,
        Target::Virtual {
            width: 96,
            height: 64,
        },
        || panic!("binding fired during lock"),
    )
    .unwrap();
    session.state.enable_desktop().unwrap();
    session
        .state
        .connect_workspace(0, &session.outputs[0].head, "Virtual-1")
        .unwrap();
    let file = tempfile::tempfile().unwrap();
    file.set_len(16384).unwrap();
    let _client = attach(&mut session, &file);
    session.present_workspaces().unwrap();
    session.state.enter_scanout();
    assert!(session.state.focus_id().is_some());
    test(&mut session);
}

fn key(code: u32, down: bool) -> Event {
    Event::Key {
        device: 1,
        code,
        down,
        time: 1,
        cancelled: false,
    }
}

#[test]
fn lock_retires_queued_commands_repeat_and_unsettled_source_release() {
    with_desktop(|session| {
        let binding = |code, trigger, action| Binding {
            key: Key::Code(code),
            action,
            trigger,
            modifiers: Default::default(),
            cooldown_ms: 0,
            label: None,
        };
        let profile = Profile {
            layouts: vec!["us".into(), "de".into()],
            bindings: Some(vec![
                binding(
                    32,
                    Trigger::Press,
                    Action::Spawn(Arc::from([String::from("foot")])),
                ),
                binding(16, Trigger::Press, Action::Quit),
                binding(33, Trigger::Release, Action::NextLayout),
                binding(34, Trigger::Repeat, Action::NextLayout),
            ]),
            ..Default::default()
        };
        session.install_keyboard(profile.prepare().unwrap());
        session.state.native_event(key(32, true));
        session.state.native_event(key(32, false));
        assert!(matches!(
            session.take_desktop_request(),
            Some(Request::Spawn(_))
        ));
        with_release(|sources, _peer| {
            let state = &mut session.state;
            for code in [32, 16, 34, 33, 29] {
                state.source_event(key(code, true), Some(sources));
            }
            state.source_event(key(33, false), Some(sources));
            let release = state.release_deadline().unwrap();
            let repeat = state.keyboard_deadline().unwrap();
            assert!(state.keyboard.modifier_state().ctrl);
            assert_eq!(state.keys.status().group, 1);
            assert!(state.request_lock());
            assert!(state.keyboard.pressed_keys().is_empty());
            assert!(!state.keyboard.modifier_state().ctrl);
            assert_eq!(state.release_deadline(), None);
            assert_eq!(state.keyboard_deadline(), None);
            state.settle_releases(release, true, |release| sources.live(release));
            state.tick_keyboard(repeat);
            assert_eq!(state.keys.status().group, 1);
            assert_eq!(session.take_desktop_request(), None);
        });
    });
}

#[test]
fn locker_loss_revokes_a_wake_chord_even_without_keyboard_focus() {
    with_desktop(|session| {
        let (socket, _peer) = UnixStream::pair().unwrap();
        session.admit_locker(socket).unwrap();
        assert!(session.state.take_lock_reset());

        // A black cover can sleep before the locker has a surface. Hold
        // both modifiers across its death; only the first F key may switch.
        let mut switches = Vec::new();
        let edges = [(29, true), (56, true), (60, true), (60, false), (61, true)];
        replay_keys(&edges, |event, sources| {
            if matches!(event, Event::Key { code: 29, .. }) {
                session.state.sync_key_wake(true);
                return;
            }
            session.state.device_event(event, sources, |vt| {
                switches.push(vt);
                Ok(())
            });
            if matches!(
                event,
                Event::Key {
                    code: 60,
                    down: false,
                    ..
                }
            ) {
                session.locker_exited();
            }
        });
        assert!(session.needs_locker());
        assert_eq!(switches, [2]);
    });
}

#[test]
fn lock_aborts_pointer_capture_and_orphan_input_cannot_reacquire_it() {
    with_desktop(|session| {
        let state = &mut session.state;
        // The seat starts at the output corner, outside the fitted 64×64
        // client. Press its presented center, not the letterbox.
        let position = state.layers[0].global((32., 32.).into());
        state.motion(position, 0);
        let owner = state.pointer.current_focus().unwrap();
        assert_eq!(state.keyboard.current_focus().as_ref(), Some(&owner));
        state.native_event(Event::Button {
            device: 2,
            code: 0x110,
            down: true,
            time: 1,
            cancelled: false,
        });
        assert!(state.grabbed());
        let shared = Event::ButtonShared { code: 0x110 };
        assert!(!super::activity(&shared));
        state.native_event(shared);
        assert_eq!(state.implicit_surface(), Some(owner));
        assert!(state.control().unwrap().grab().is_some());
        assert!(state.trigger.is_some());
        assert!(state.request_lock());
        assert!(!state.grabbed());
        assert!(state.control().unwrap().grab().is_none());
        assert!(state.pointer.current_focus().is_none());
        assert!(state.trigger.is_none());
        state.native_event(Event::Button {
            device: 2,
            code: 0x110,
            down: false,
            time: 2,
            cancelled: true,
        });
        state.native_event(Event::Motion {
            delta: (3., 2.),
            raw: (3., 2.),
            time_us: 3000,
        });
        state.native_event(key(29, true));
        state.native_event(Event::KeyRevoked {
            device: 1,
            code: 29,
        });
        state.native_event(Event::Key {
            device: 1,
            code: 29,
            down: false,
            time: 4,
            cancelled: true,
        });
        session.input(TestInput::Button(0x110, true, 5));
        session.input(TestInput::Key(88, true, 6));
        let state = &session.state;
        assert_eq!(state.pointer.current_location(), position);
        assert!(state.pointer.current_focus().is_none());
        assert!(!state.grabbed());
        assert!(!state.control().unwrap().has_consumed());
        assert!(state.keyboard.current_focus().is_none());
        assert!(state.keyboard.pressed_keys().is_empty());
    });
}
