use wayland_client::protocol::{wl_keyboard, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum, delegate_noop};
use yambaru_core::control::Target;

use super::{Fixture, HEAD, Session, ms};
use crate::native::Event;

#[cfg(feature = "test-input")]
mod recent;
const CONNECTOR: &str = "Virtual-1";

// Establish an actual synchronous software presentation first. Exercise only
// admission and failure on the native path; positive flips require guest KMS.
fn displayed() -> (Fixture, Target) {
    let mut fixture = Fixture::with_session(|listener| {
        let mut session = Session::new(
            listener,
            super::Target::Virtual {
                width: 96,
                height: 64,
            },
            || {},
        )
        .unwrap();
        let state = &mut session.state;
        state.pointer_inside = false;
        state.enable_workspaces().unwrap();
        state
            .connect_workspace(HEAD, &session.outputs[0].head, CONNECTOR)
            .unwrap();
        session
    });
    let session = &mut fixture.session;
    session.present_workspaces().unwrap();
    let output = session.workspace_output(HEAD).unwrap();
    let scene = session.workspace_scene().unwrap();
    let target = scene.views(output).next().unwrap().target;
    assert_eq!(scene.control().owner(target.placement.window), Some(target));
    (fixture, target)
}

#[derive(Debug, PartialEq)]
enum Report {
    Enter,
    Leave,
    Key(u32, wl_keyboard::KeyState),
}

#[derive(Default)]
struct Focus(Vec<Report>);

impl Dispatch<wl_registry::WlRegistry, ()> for Focus {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
            && interface == "wl_seat"
        {
            let seat: wl_seat::WlSeat = registry.bind(name, 1, qh, ());
            seat.get_keyboard(qh, ());
        }
    }
}

delegate_noop!(Focus: ignore wl_seat::WlSeat);

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Focus {
    fn event(
        focus: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Enter { .. } => focus.0.push(Report::Enter),
            wl_keyboard::Event::Leave { .. } => focus.0.push(Report::Leave),
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(state),
                ..
            } => {
                focus.0.push(Report::Key(key, state));
            }
            _ => {}
        }
    }
}

#[test]
fn native_release_precedes_dependent_press_but_not_forwarded_up() {
    use wl_keyboard::KeyState::{Pressed, Released};

    use self::Report::{Enter, Key};
    use crate::session::keyboard::{Action, Binding, Key as Shortcut, Profile, Trigger};

    let (mut f, _) = displayed();
    let binding = |key, trigger| Binding {
        key,
        trigger,
        modifiers: Default::default(),
        action: Action::NextLayout,
        cooldown_ms: 0,
        label: None,
    };
    let profile = Profile {
        layouts: vec!["us".into(), "de".into()],
        bindings: Some(vec![
            binding(Shortcut::Code(33), Trigger::Release),
            binding(Shortcut::Symbol("z".into()), Trigger::Press),
        ]),
        ..Default::default()
    };
    f.session.install_keyboard(profile.prepare().unwrap());
    let mut keys = f.conn.new_event_queue();
    f.conn.display().get_registry(&keys.handle(), ());
    let mut focus = Focus::default();
    for _ in 0..2 {
        assert_eq!(f.done(), []);
        keys.dispatch_pending(&mut focus).unwrap();
    }
    let key = |code, down| Event::Key {
        device: 1,
        code,
        down,
        time: if down { 1 } else { 2 },
        cancelled: false,
    };
    crate::native::with_release(|sources, _peer| {
        let state = &mut f.session.state;
        for event in [key(32, true), key(33, true), key(33, false), key(32, false)] {
            state.source_event(event, Some(sources));
        }
        assert_eq!(state.keys.status().group, 0);
        assert!(state.release_deadline().is_some());
        assert_eq!(f.done(), []);
        keys.dispatch_pending(&mut focus).unwrap();
        assert_eq!(focus.0, [Enter, Key(32, Pressed), Key(32, Released)]);

        // Physical Y resolves to Z only after the release switched to German.
        // Its press then switches back; neither shortcut reaches the client.
        let state = &mut f.session.state;
        state.source_event(key(21, true), Some(sources));
        state.source_event(key(21, false), Some(sources));
        assert_eq!(state.keys.status().group, 0);
        assert_eq!(state.release_deadline(), None);
        assert_eq!(f.done(), []);
        keys.dispatch_pending(&mut focus).unwrap();
        assert_eq!(focus.0, [Enter, Key(32, Pressed), Key(32, Released)]);
    });

    // The virtual path has no restricted source or deferred transaction.
    let state = &mut f.session.state;
    state.native_event(key(33, true));
    state.native_event(key(33, false));
    assert_eq!(state.keys.status().group, 1);
    assert_eq!(state.release_deadline(), None);
}

#[cfg(feature = "test-input")]
#[test]
fn native_motion_uses_the_flip_instead_of_waiting_another_sample_interval() {
    use std::time::Instant;

    use yambaru_core::geometry::{Point, Rect, Size};

    use crate::{SceneProfile, Timing};

    let (mut f, target) = displayed();
    let output = &f.session.outputs[HEAD].head;
    let mut mode = output.current_mode().unwrap();
    mode.refresh = 120_000;
    output.change_current_state(Some(mode), None, None, None);
    f.session
        .set_workspace_scene(SceneProfile {
            timing: Timing::new(0, 200, 200, 0, 0).unwrap(),
            ..Default::default()
        })
        .unwrap();
    f.session.present_workspaces().unwrap();
    f.session
        .workspace_float(
            target.placement,
            Some(Rect {
                origin: Point { x: 48, y: 0 },
                size: Size::new(48, 64).unwrap(),
            }),
        )
        .unwrap();
    request(&mut f, 31);
    let sample = Instant::now();
    f.submit(1, 1);
    f.session.state.workspace_admitted();
    assert!(!f.session.state.flipped(1, 2, ms(7)));
    assert_eq!(f.done(), []);
    assert!(f.session.state.flipped(1, 1, ms(8)));
    assert_eq!(f.done(), [31]);

    // The sample started only 2 ms before vblank. A virtual output
    // displaying the same pose still needs its software interval.
    let flip = sample + ms(2);
    let state = &mut f.session.state;
    assert!(state.scene_due(HEAD, flip));
    state.native = false;
    assert!(!state.scene_due(HEAD, flip));
    assert!(state.scene_deadline(HEAD).is_some());
}

#[cfg(feature = "test-input")]
#[test]
fn only_confirmed_motion_can_retarget_input_or_release_a_callback() {
    use std::time::Duration;

    use yambaru_core::geometry::{Point, Rect, Size};

    use crate::{SceneProfile, Style, Timing};

    let (mut f, target) = displayed();
    let set_time =
        |f: &mut Fixture, ms| f.session.workspace_time(Duration::from_millis(ms)).unwrap();
    let profile = SceneProfile {
        timing: Timing::new(0, 200, 200, 100, 0).unwrap(),
        style: Style {
            radius: 10,
            shadow: 3,
            ..Style::default()
        },
    };
    set_time(&mut f, 0);
    f.session.set_workspace_scene(profile).unwrap();
    f.session.present_workspaces().unwrap();
    let hit = |f: &Fixture, x: f64, y: f64| f.session.state.workspace_target_at((x, y).into());
    let displayed = |f: &Fixture| {
        f.session
            .workspace_surface(target.placement.window)
            .unwrap()
            .displayed(target.output)
            .unwrap()
            .fit()
    };
    let start = displayed(&f);
    let [left, top, right, bottom] = start.clip();
    let middle = (top + bottom) / 2.;
    assert_eq!(hit(&f, left + 1., top + 1.), None);
    assert_eq!(hit(&f, left + 1., middle), Some(target));
    assert_eq!(f.session.workspace_scene_active(HEAD), Some(false));
    let mut invalid = profile;
    invalid.style.opacity = 0;
    assert!(f.session.set_workspace_scene(invalid).is_err());
    assert_eq!(f.session.state.scene_profile(), Some(profile));

    f.session
        .workspace_float(
            target.placement,
            Some(Rect {
                origin: Point { x: 48, y: 0 },
                size: Size::new(48, 64).unwrap(),
            }),
        )
        .unwrap();
    f.session.state.update_workspaces().unwrap();
    f.session.present_workspaces().unwrap();
    assert_eq!(f.session.workspace_scene_active(HEAD), Some(true));
    set_time(&mut f, 100);
    request(&mut f, 17);
    f.submit(2, 1);
    assert!(!f.session.state.flipped(1, 1, ms(1)));
    assert_eq!(displayed(&f), start);
    assert_eq!(hit(&f, right + 8., middle), None);
    assert!(f.session.state.discard_scanout(2, 1));
    assert_eq!(f.done(), []);
    f.submit(2, 2);
    assert!(f.session.state.flipped(2, 2, ms(2)));
    assert_eq!(f.done(), [17]);
    assert_eq!(hit(&f, left + 1., middle), None);
    assert_eq!(hit(&f, right + 8., middle), Some(target));
    let [moving, ..] = displayed(&f).clip();
    assert!(left < moving && moving < left + 48.);
    let damage = f.session.workspace_damage(HEAD).unwrap();
    assert!(damage.iter().any(|r| r.left == 0 && r.right >= 48));
    assert!(damage.iter().any(|r| r.right > 56 && r.right < 96));
    assert!(f.session.workspace_time(Duration::from_millis(99)).is_err());

    // A newer reduced-motion request must snap to the final pose and stop
    // the clock instead of leaving the pending transition or a fading copy.
    f.session
        .set_workspace_scene(SceneProfile {
            timing: Timing::REDUCED,
            ..profile
        })
        .unwrap();
    f.session.present_workspaces().unwrap();
    assert_eq!(displayed(&f).clip()[0], left + 48.);
    assert_eq!(f.session.workspace_scene_active(HEAD), Some(false));
    assert!(f.session.state.virtual_deadline(HEAD).is_none());
    f.session.state.retire_scanout(HEAD);
    assert!(f.session.workspace_damage(HEAD).is_none());
    assert!(f.session.state.shown_visuals(HEAD).is_empty());
}

#[cfg(feature = "test-input")]
#[test]
fn silent_right_configure_cannot_starve_left_motion_receipt() {
    use std::time::{Duration, Instant};

    use yambaru_core::geometry::{Point, Rect, Size};
    use yambaru_core::layout::Mode;

    use crate::{SceneProfile, Timing};

    let (mut f, left) = displayed();
    let state = &mut f.session.state;
    let extra = state.virtual_output(1, 96, 1.5, 144, 96).unwrap();
    state
        .connect_workspace(1, &extra.head, "Second-Scale")
        .unwrap();
    f.session.outputs.push(extra);
    f.session.workspace_open_on(1).unwrap();
    let file = tempfile::tempfile().unwrap();
    file.set_len(16384).unwrap();
    let mut right = super::attach(&mut f.session, &file);
    let output = f.session.workspace_output(1).unwrap();
    let other = f
        .session
        .workspace_scene()
        .unwrap()
        .views(output)
        .next()
        .unwrap()
        .target;
    let shown = |f: &Fixture, target: Target| {
        *f.session
            .workspace_surface(target.placement.window)
            .unwrap()
            .displayed(target.output)
            .unwrap()
    };
    f.session.workspace_time(Duration::ZERO).unwrap();
    f.session
        .set_workspace_scene(SceneProfile {
            timing: Timing::new(0, 200, 200, 0, 0).unwrap(),
            ..Default::default()
        })
        .unwrap();
    f.session.present_workspaces().unwrap();
    let origin = shown(&f, left).fit();
    f.session
        .workspace_float(
            left.placement,
            Some(Rect {
                origin: Point { x: 48, y: 0 },
                size: Size::new(48, 64).unwrap(),
            }),
        )
        .unwrap();
    f.session.dispatch().unwrap();
    assert_eq!(shown(&f, left).fit(), origin);
    f.session
        .workspace_time(Duration::from_millis(100))
        .unwrap();

    // Only the right XDG client needs to answer this size request.
    let before = shown(&f, other);
    f.session
        .workspace_layout(other.placement.workspace, Mode::Master)
        .unwrap();
    request(&mut f, 731);
    f.session.dispatch().unwrap();
    let cap = f.session.state.workspace_barrier_for(1).unwrap();
    assert_ne!(shown(&f, left).fit(), origin);
    assert_eq!(f.done(), [731]);
    assert_eq!(shown(&f, other), before);
    assert_eq!(f.session.paint_deadline(), Some(cap));

    // Acknowledge the actual configure and commit a fresh buffer. The
    // original cap must still be pending, not renewed by the left flip.
    right.1.dispatch_pending(&mut right.2).unwrap();
    right.1.prepare_read().unwrap().read().unwrap();
    right.1.dispatch_pending(&mut right.2).unwrap();
    right.2.attach_buffer(&right.1.handle(), &right.3, &file);
    right.0.flush().unwrap();
    f.session.dispatch().unwrap();
    assert!(Instant::now() < cap);
    let after = shown(&f, other);
    assert_ne!(after.commit(), before.commit());
    assert_ne!(after.commit().serial, before.commit().serial);
    assert_eq!(after.target(), other);
    let requested = f
        .session
        .workspace_surface(other.placement.window)
        .unwrap()
        .requested()
        .unwrap();
    assert_eq!(requested.feedback.target, other);
    assert_eq!(requested.feedback.size, Size::new(96, 64).unwrap());
    assert!(f.session.workspace_scene_active(1).unwrap());
    assert_eq!(f.session.state.workspace_barrier(), None);
}

#[cfg(feature = "test-input")]
#[test]
fn returning_to_an_animated_workspace_waits_for_visible_input_layers() {
    use std::time::Duration;

    use self::Report::{Enter, Leave};
    use crate::{SceneProfile, Timing};

    let (mut f, target) = displayed();
    let mut keys = f.conn.new_event_queue();
    f.conn.display().get_registry(&keys.handle(), ());
    let mut focus = Focus::default();
    let mut sync = |f: &mut Fixture| {
        assert_eq!(f.done(), []);
        keys.dispatch_pending(&mut focus).unwrap();
        std::mem::take(&mut focus.0)
    };
    assert_eq!(sync(&mut f), []);
    assert_eq!(sync(&mut f), [Enter]);
    let home = target.placement.workspace;
    let pages = f
        .session
        .workspace_scene()
        .unwrap()
        .desktop()
        .list(target.output)
        .unwrap();
    let away = *pages.last().unwrap();
    let activate = |f: &mut Fixture, page| {
        f.session.workspace_activate(page).unwrap();
        f.session.state.update_workspaces().unwrap();
        f.session.present_workspaces().unwrap();
    };
    f.session.workspace_time(Duration::ZERO).unwrap();
    f.session
        .set_workspace_scene(SceneProfile {
            timing: Timing::new(0, 200, 0, 0, 0).unwrap(),
            ..SceneProfile::default()
        })
        .unwrap();
    activate(&mut f, away);
    assert_eq!(sync(&mut f), [Leave]);
    f.session.workspace_time(ms(200)).unwrap();
    f.session.present_workspaces().unwrap();
    activate(&mut f, home);
    assert_eq!(sync(&mut f), []);
    assert!(f.session.workspace_scene_active(HEAD).unwrap());
    f.session.workspace_time(ms(250)).unwrap();
    f.submit(1, 1);
    assert!(f.session.state.discard_scanout(1, 1));
    assert_eq!(sync(&mut f), []);
    f.session.present_workspaces().unwrap();
    assert_eq!(sync(&mut f), [Enter]);

    // Reversing while this client is still visible grants focus on that
    // receipt. The outgoing image alone never keeps the keyboard.
    activate(&mut f, away);
    assert_eq!(sync(&mut f), [Leave]);
    activate(&mut f, home);
    assert_eq!(sync(&mut f), [Enter]);
    activate(&mut f, away);
    assert_eq!(sync(&mut f), [Leave]);
    f.session.workspace_time(ms(450)).unwrap();
    f.session.present_workspaces().unwrap();

    // A fresh activation supersedes the unfulfilled request, even if
    // the clock advances far enough for the previous switch to finish.
    activate(&mut f, home);
    assert_eq!(sync(&mut f), []);
    activate(&mut f, away);
    f.session.workspace_time(ms(700)).unwrap();
    f.session.present_workspaces().unwrap();
    assert_eq!(sync(&mut f), []);
    assert_eq!(f.session.state.focus_id(), None);
}

#[test]
fn partial_disconnect_revokes_only_the_shown_keyboard_owner() {
    use wl_keyboard::KeyState::{Pressed, Released};

    use self::Report::{Enter, Key, Leave};

    for removed in [2, HEAD] {
        let (mut f, _) = displayed();
        let owner = f.session.state.focus_id().expect("presented XDG owner");
        let state = &mut f.session.state;
        let output = state.virtual_output(2, 96, 1.0, 96, 64).unwrap();
        state
            .connect_workspace(2, &output.head, "Virtual-2")
            .unwrap();
        f.session.outputs.push(output);
        f.session.present_workspaces().unwrap();

        let mut keys = f.conn.new_event_queue();
        f.conn.display().get_registry(&keys.handle(), ());
        let mut focus = Focus::default();
        // First sync observes globals, second the keyboard's initial focus.
        for _ in 0..2 {
            assert_eq!(f.done(), []);
            keys.dispatch_pending(&mut focus).unwrap();
        }
        assert_eq!(focus.0, [Enter]);
        f.session.outputs.retain(|output| output.id != removed);
        let state = &mut f.session.state;
        state.native = true;
        if removed != HEAD {
            state.native_event(Event::Key {
                device: 1,
                cancelled: false,
                code: 30,
                down: true,
                time: 1,
            });
        }
        // Native::remove uses remove_output when a confirmed head survives.
        // Input can arrive in this very dispatch, before another layout solve.
        state.remove_output(removed);
        if removed != HEAD {
            state.native_event(Event::Key {
                device: 1,
                cancelled: false,
                code: 30,
                down: false,
                time: 2,
            });
        }
        for (time, down) in [(3, true), (4, false)] {
            state.native_event(Event::Key {
                device: 1,
                cancelled: false,
                code: 31,
                down,
                time,
            });
        }
        assert_eq!(f.done(), []);
        keys.dispatch_pending(&mut focus).unwrap();
        if removed == HEAD {
            assert_eq!(focus.0, [Enter, Leave]);
            assert_eq!(f.session.state.focus_id(), None);
        } else {
            assert_eq!(
                focus.0,
                [
                    Enter,
                    Key(30, Pressed),
                    Key(30, Released),
                    Key(31, Pressed),
                    Key(31, Released)
                ]
            );
            assert_eq!(f.session.state.focus_id(), Some(owner));
        }
    }
}

fn request(f: &mut Fixture, id: u32) {
    f.surface.frame(&f.frames.handle(), id);
    f.surface.commit();
    f.dispatch();
    f.session.state.update_workspaces().unwrap();
}

#[test]
fn only_a_frame_drawn_after_modal_change_can_transfer_the_seat() {
    let (mut f, _) = displayed();
    let parent = f.session.state.focused().unwrap().clone();
    let qh = f.queue.handle();
    let (child, hint) = f.client.dialog(&qh);
    f.dispatch();
    f.session.state.update_workspaces().unwrap();
    f.done();
    f.queue.dispatch_pending(&mut f.client).unwrap();
    let file = tempfile::tempfile().unwrap();
    file.set_len(16384).unwrap();
    f.client.attach_buffer(&qh, &child, &file);
    f.dispatch();
    f.session.state.update_workspaces().unwrap();
    f.session.present_workspaces().unwrap();
    let dialog = f.session.state.focused().unwrap().clone();
    assert_ne!(dialog, parent);
    f.session.state.focus(Some(&parent));
    f.session.state.update_workspaces().unwrap();
    f.submit(1, 1);

    // The queued image has a real layer for the child, but the seat has
    // not seen the new modal stacking order. A flip cannot promote it yet.
    hint.set_modal();
    f.dispatch();
    f.session.state.update_workspaces().unwrap();
    assert!(f.session.state.flipped(1, 1, ms(1)));
    assert_eq!(f.session.state.focused(), Some(&parent));
    f.submit(1, 2);
    assert!(f.session.state.flipped(1, 2, ms(2)));
    assert_eq!(f.session.state.focused(), Some(&dialog));
}

#[cfg(feature = "test-input")]
#[test]
fn background_callbacks_keep_the_native_flip_clock() {
    use std::time::Duration;

    use compio::runtime::Runtime;
    use compio::time::sleep_until;
    use rustix::time::{ClockId, clock_gettime};

    use crate::{Background, SceneProfile, Timing, WindowConfig};

    let monotonic = || {
        Duration::try_from(clock_gettime(ClockId::Monotonic))
            .unwrap()
            .as_millis() as u32
    };
    let (mut f, target) = displayed();
    let app = "org.example.Game";
    f.client.toplevel.as_ref().unwrap().set_app_id(app.into());
    request(&mut f, 1);
    f.submit(1, 1);
    let first = monotonic();
    assert!(f.session.state.flipped(1, 1, ms(first)));
    assert_eq!(f.timestamps(), [(1, first)]);

    f.session
        .configure_scene(
            Default::default(),
            Some(WindowConfig {
                profile: SceneProfile {
                    timing: Timing::REDUCED,
                    ..Default::default()
                },
                background: Background::new([(app.into(), 30)].into()).unwrap(),
                ..WindowConfig::default()
            }),
        )
        .unwrap();
    f.session.workspace_hide(target.placement).unwrap();
    f.session.state.update_workspaces().unwrap();
    f.submit(1, 2);
    assert!(f.session.state.flipped(1, 2, ms(monotonic())));
    request(&mut f, 2);
    f.session.state.pace_background();
    assert!(f.timestamps().is_empty());
    let due = f.session.state.background_deadline().unwrap();
    Runtime::new()
        .unwrap()
        .block_on(async { sleep_until(due).await });
    let before = monotonic();
    f.session.state.pace_background();
    let after = monotonic();
    let got = f.timestamps();
    let [(2, hidden)] = got.as_slice() else {
        panic!("unexpected callbacks: {got:?}")
    };
    assert!(hidden.wrapping_sub(before) <= after.wrapping_sub(before));

    f.session.configure_scene(Default::default(), None).unwrap();
    f.session.workspace_unhide(target.placement).unwrap();
    f.session.state.update_workspaces().unwrap();
    request(&mut f, 3);
    f.submit(1, 3);
    let last = monotonic();
    assert!(f.session.state.flipped(1, 3, ms(last)));
    assert_eq!(f.timestamps(), [(3, last)]);
    assert!(hidden.wrapping_sub(first) <= last.wrapping_sub(first));
}

#[cfg(feature = "test-input")]
#[test]
fn manual_callbacks_follow_the_accepted_virtual_flip_epoch() {
    use std::time::Duration;

    use crate::{Background, SceneProfile, Timing, WindowConfig};

    let (mut f, target) = displayed();
    f.session.state.native = false;
    let app = "org.example.Game";
    f.client.toplevel.as_ref().unwrap().set_app_id(app.into());
    f.session
        .workspace_time(Duration::from_millis(500))
        .unwrap();
    request(&mut f, 1);
    f.submit(1, 1);
    let visible = u32::MAX - 175;
    assert!(f.session.state.flipped(1, 1, ms(visible)));
    assert_eq!(f.timestamps(), [(1, visible)]);

    f.session.workspace_hide(target.placement).unwrap();
    f.session.state.update_workspaces().unwrap();
    f.session
        .workspace_time(Duration::from_millis(525))
        .unwrap();
    f.submit(1, 2);
    let hidden = visible + 25;
    assert!(f.session.state.flipped(1, 2, ms(hidden)));
    // Enable the budget after the last receipt. Neither the new policy nor
    // a rejected stale receipt may rebase the two subsequent idle grants.
    f.session
        .configure_scene(
            Default::default(),
            Some(WindowConfig {
                profile: SceneProfile {
                    timing: Timing::REDUCED,
                    ..Default::default()
                },
                background: Background::new([(app.into(), 10)].into()).unwrap(),
                ..WindowConfig::default()
            }),
        )
        .unwrap();
    assert!(!f.session.state.flipped(1, 1, ms(40_000)));
    for (id, delta) in [(2, 100_u32), (3, 200)] {
        request(&mut f, id);
        f.session.state.pace_background();
        assert!(f.timestamps().is_empty());
        f.session
            .workspace_time(Duration::from_millis(525 + u64::from(delta)))
            .unwrap();
        f.session.state.pace_background();
        assert_eq!(f.timestamps(), [(id, hidden.wrapping_add(delta))]);
    }
    f.session.configure_scene(Default::default(), None).unwrap();
    f.session.workspace_unhide(target.placement).unwrap();
    f.session.state.update_workspaces().unwrap();
    request(&mut f, 4);
    f.submit(1, 3);
    assert!(f.session.state.flipped(1, 3, ms(79)));
    assert_eq!(f.timestamps(), [(4, 79)]);
}

#[cfg(feature = "test-input")]
#[test]
fn background_waits_for_the_flip_that_retires_the_last_visible_layer() {
    use std::time::Duration;

    use crate::{Background, GraphicsConfig, SceneProfile, Timing, WindowConfig};

    let (mut f, target) = displayed();
    let app = "org.example.Game";
    f.client.toplevel.as_ref().unwrap().set_app_id(app.into());
    f.session.workspace_time(Duration::ZERO).unwrap();
    f.session
        .configure_scene(
            GraphicsConfig::default(),
            Some(WindowConfig {
                profile: SceneProfile {
                    timing: Timing::REDUCED,
                    ..Default::default()
                },
                background: Background::new([(app.into(), 3)].into()).unwrap(),
                ..WindowConfig::default()
            }),
        )
        .unwrap();
    f.session.state.native = false;
    request(&mut f, 90);
    f.session.present_workspaces().unwrap();
    assert_eq!(f.timestamps(), [(90, 0)]);
    request(&mut f, 91);
    f.draw();
    f.session.state.submit_workspace(HEAD);
    // A new committed callback behind the accepted prefix must not be
    // completed by that flip or by the pending removal of its last view.
    request(&mut f, 92);
    f.session.workspace_hide(target.placement).unwrap();
    f.session.state.update_workspaces().unwrap();
    let tick = |f: &mut Fixture, at| {
        f.session.workspace_time(Duration::from_nanos(at)).unwrap();
        f.session.state.pace_background();
        f.timestamps()
    };
    assert_eq!(tick(&mut f, 0), []);
    assert_eq!(tick(&mut f, 500_000_000), []);
    f.session.state.confirm_workspace(HEAD, None);
    // The now-withdrawn layer lost its placement before the receipt, so
    // neither callback can be claimed as visible by the stale ticket.
    assert_eq!(f.done(), []);
    f.draw();
    f.session.state.submit_workspace(HEAD);
    assert_eq!(tick(&mut f, 1_000_000_000), []);
    f.session.state.confirm_workspace(HEAD, None);
    assert_eq!(tick(&mut f, 1_000_000_000), []);
    assert_eq!(tick(&mut f, 1_333_333_333), []);
    assert_eq!(tick(&mut f, 1_333_333_334), [(91, 1_333), (92, 1_333)]);
    assert_eq!(tick(&mut f, 2_000_000_000), []);
    assert!(f.session.state.background_deadline().is_none());
}

#[test]
fn discard_after_supersession_keeps_old_fit_receipt_and_callback() {
    let (mut f, target) = displayed();
    let window = target.placement.window;
    let surface = f.session.workspace_surface(window).unwrap();
    let shown = *surface.displayed(target.output).unwrap();
    let status = f.session.workspace_status(HEAD).unwrap();
    let desktop = f.session.workspace_scene().unwrap().desktop();
    let tail = *desktop.list(target.output).unwrap().last().unwrap();
    request(&mut f, 1);
    f.draw();
    assert!(!f.session.state.submitted(HEAD, 1, 1, Ok(false)).unwrap());
    f.submit(1, 2);
    let surface = f.session.workspace_surface(window).unwrap();
    assert_ne!(surface.committed(), Some(shown.commit()));
    assert_eq!(surface.displayed(target.output), Some(&shown));
    assert_eq!(f.done(), []);

    f.session.workspace_activate(tail).unwrap();
    f.session.state.update_workspaces().unwrap();
    assert!(f.session.state.discard_scanout(1, 2));
    // A second accepted scene excludes the old workspace altogether. Its
    // cancellation must not publish the exclusion or count a switch either.
    f.submit(1, 3);
    assert!(!f.session.state.discard_scanout(1, 2));
    assert!(f.session.state.discard_scanout(1, 3));
    assert_eq!(f.session.workspace_status(HEAD), Some(status));
    let surface = f.session.workspace_surface(window).unwrap();
    assert_eq!(surface.displayed(target.output), Some(&shown));
    assert_eq!(f.done(), []);

    f.session
        .workspace_activate(target.placement.workspace)
        .unwrap();
    f.session.state.update_workspaces().unwrap();
    f.session.present_workspaces().unwrap();
    assert_eq!(f.done(), [1]);
    assert_eq!(f.session.workspace_status(HEAD), Some(status));
}

#[test]
fn unmap_does_not_resolve_accepted_work_against_a_new_membership() {
    let (mut f, target) = displayed();
    request(&mut f, 1);
    f.submit(1, 1);
    f.surface.attach(None, 0, 0);
    f.surface.commit();
    // The same XDG role starts a fresh initial configure before the old
    // scanout is retired. Its old WindowId is no longer valid.
    f.surface.commit();
    f.dispatch();
    f.session.state.update_workspaces().unwrap();
    let scene = f.session.workspace_scene().unwrap();
    let next = scene.desktop().windows().next().unwrap();
    assert_ne!(next, target.placement.window);
    assert!(f.session.state.discard_scanout(1, 1));
    assert!(f.session.state.focus_id().is_none());
    assert!(
        f.session
            .workspace_surface(next)
            .unwrap()
            .displayed(target.output)
            .is_none()
    );
    assert_eq!(f.done(), []);
}

#[test]
fn unplug_retires_queued_output_without_reusing_its_receipt_on_reconnect() {
    let (mut f, target) = displayed();
    request(&mut f, 1);
    f.submit(1, 1);
    f.session.outputs.clear();
    f.session.state.retire_scanout(HEAD);
    f.session.state.update_workspaces().unwrap();
    assert_eq!(f.session.workspace_status(HEAD), None);
    assert!(f.session.state.focus_id().is_none());
    let prior = f
        .session
        .workspace_surface(target.placement.window)
        .unwrap();
    assert!(prior.displayed(target.output).is_none());
    assert_eq!(f.done(), []);

    let state = &mut f.session.state;
    let output = state.virtual_output(2, 0, 1.0, 96, 64).unwrap();
    state.connect_workspace(2, &output.head, CONNECTOR).unwrap();
    f.session.outputs.push(output);
    state.update_workspaces().unwrap();
    let fresh = f.session.workspace_output(2).unwrap();
    assert_ne!(fresh, target.output);
    f.draw();
    assert!(f.session.state.submitted(2, 2, 2, Ok(true)).unwrap());
    assert!(!f.session.state.discard_scanout(1, 1));
    assert_eq!(f.session.workspace_status(2), None);
    assert!(f.session.state.discard_scanout(2, 2));
    assert_eq!(f.done(), []);
    f.session.present_workspaces().unwrap();
    assert_eq!(f.done(), [1]);
    assert_eq!(f.session.workspace_status(2).unwrap().switches, 0);
}
