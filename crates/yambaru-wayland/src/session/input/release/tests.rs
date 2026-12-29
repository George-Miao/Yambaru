use std::time::{Duration, Instant};

use smithay::reexports::wayland_server::ListeningSocket;

use crate::native::with_release;
use crate::session::keyboard::{Action, Binding, Key, Profile, Trigger};
use crate::session::{REFRESH, Session, State, Target};

const F: u32 = 33;
const G: u32 = 34;

fn with_keyboard(test: impl FnOnce(&mut State)) {
    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("release")).unwrap();
    let mut session = Session::new(listener, Target::Headless, || {}).unwrap();
    let bindings = [F, G]
        .map(|code| Binding {
            key: Key::Code(code),
            modifiers: Default::default(),
            action: Action::NextLayout,
            trigger: Trigger::Release,
            cooldown_ms: 60_000,
            label: None,
        })
        .into();
    let profile = Profile {
        layouts: vec!["us".into(), "de".into(), "fr".into()],
        bindings: Some(bindings),
        ..Profile::default()
    };
    session.state.install_keyboard(profile.prepare().unwrap());
    test(&mut session.state);
}

#[test]
fn idle_release_uses_the_original_command_at_the_boundary() {
    with_keyboard(|state| {
        with_release(|sources, _peer| {
            state.native_key(1, F, true, 1, false, None);
            let before = Instant::now();
            state.native_key(1, F, false, 2, false, sources.release());
            let due = state.release_deadline().unwrap();
            assert!((before + REFRESH..=Instant::now() + REFRESH).contains(&due));
            let next = Profile {
                layouts: vec!["us".into(), "de".into(), "fr".into()],
                repeat_rate_hz: 37,
                bindings: Some(Vec::new()),
                ..Profile::default()
            };
            state.install_keyboard(next.prepare().unwrap());
            state.settle_releases(due - Duration::from_nanos(1), false, |r| sources.live(r));
            assert_eq!(state.keys.status().group, 0);
            assert_ne!(state.keys.status().repeat_rate_hz, 37);
            state.settle_releases(due, false, |r| sources.live(r));
            assert_eq!(
                state.keyboard.modifier_state().serialized.layout_effective,
                1
            );
            assert_eq!(state.keys.status().repeat_rate_hz, 37);
            assert_eq!(state.release_deadline(), None);
        });
    });
}

#[test]
fn a_lost_batch_spends_neither_cooldown() {
    with_keyboard(|state| {
        for lost in [true, false] {
            with_release(|sources, peer| {
                state.native_key(1, F, true, 1, false, None);
                state.native_key(1, G, true, 2, false, None);
                state.native_key(1, F, false, 3, false, sources.release());
                let first = state.release_deadline().unwrap();
                state.native_key(1, G, false, 4, false, sources.release());
                assert_eq!(state.release_deadline(), Some(first));
                if lost {
                    drop(peer);
                }
                state.settle_releases(Instant::now() + REFRESH, false, |r| sources.live(r));
                assert_eq!(state.keys.status().group, if lost { 0 } else { 2 });
                assert_eq!(state.release_deadline(), None);
            });
        }
    });
}

#[test]
fn revoke_and_seat_loss_disarm_only_pending_commands() {
    with_keyboard(|state| {
        with_release(|sources, _peer| {
            state.native_key(1, F, true, 1, false, None);
            state.native_key(1, F, false, 2, false, sources.release());
            let old = state.release_deadline().unwrap();
            state.revoke_key(2, F);
            assert_eq!(state.release_deadline(), Some(old));
            state.revoke_key(1, F);
            assert_eq!(state.release_deadline(), None);
            state.native_key(1, F, true, 3, false, None);
            state.native_key(1, F, false, 4, false, sources.release());
            let due = state.release_deadline().unwrap();
            for layout in ["fr", "de"] {
                let next = Profile {
                    layouts: vec![layout.into()],
                    ..Profile::default()
                };
                state.install_keyboard(next.prepare().unwrap());
            }
            assert_eq!(state.keys.status().name, "English (US)");
            state.cancel_input();
            assert_eq!(state.release_deadline(), None);
            assert_eq!(state.keys.status().name, "German");
            state.settle_releases(due, false, |r| sources.live(r));
            assert_eq!(state.keys.status().group, 0);
        });
    });
}
