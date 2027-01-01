use std::collections::BTreeSet;
use std::io::{ErrorKind, Write};
use std::os::unix::net::UnixStream;

use compio::runtime::Runtime;
use compio::time::sleep_until;
use wayland_client::protocol::wl_keyboard::KeyState;
use wayland_client::protocol::{wl_keyboard, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
    zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1,
    zwp_keyboard_shortcuts_inhibitor_v1::{self, ZwpKeyboardShortcutsInhibitorV1},
};
use yambaru_core::Subscription;
use yambaru_core::control::Transfer;
use yambaru_core::geometry::{Point, Rect, Size};
use yambaru_core::layout::Mode;
use yambaru_render::effects::Program;

use super::{Event, Fixture, HEAD, Session, Target, TestInput, attach, ms};
use crate::keyboard::{Action, Binding, Key, Profile, Request, Trigger};
use crate::native::replay_keys;
use crate::session::cast::tests::Portal;
use crate::session::tests::attach_window;
use crate::{GrabOwner, GraphicsConfig, OutputConfig, SceneProfile, SignalPolicy, WindowConfig};

mod assist;
mod capture;
mod corners;
mod direct;
mod feedback;
mod help;
mod layout;
mod modes;
mod occlusion;
mod pick;
mod picker;
mod rejected;
mod scratchpad;
mod shortcuts;
mod switch;
mod terminal;

// Use the desktop policy and a real XDG client on a local software output.
// Only the guest binds a native seat and provides actual DRM flips.
fn desktop() -> Fixture {
    desktop_at(96, 64)
}

// Only 96x64 fits Fixture's pitched scanout slot. At other sizes use
// Session::present_workspaces to present the virtual output directly.
fn desktop_at(width: i32, height: i32) -> Fixture {
    let mut f = Fixture::with_session(|listener| {
        let mut session = Session::new(listener, Target::Virtual { width, height }, || {
            panic!("desktop intercepted the client's F12")
        })
        .unwrap();
        let state = &mut session.state;
        state.pointer_inside = false;
        state.keyboard_active = false;
        state.enable_desktop().unwrap();
        state
            .connect_workspace(HEAD, &session.outputs[0].head, "Virtual-1")
            .unwrap();
        session
    });
    f.session.present_workspaces().unwrap();
    assert!(f.session.state.focus_id().is_none());
    f.session.state.enter_scanout();
    assert!(f.session.state.focus_id().is_some());
    f
}

fn press(session: &mut Session, code: u32) {
    for (time, down) in [(1, true), (2, false)] {
        session.state.native_event(Event::Key {
            device: 1,
            code,
            down,
            time,
            cancelled: false,
        });
    }
}

#[derive(Default)]
struct Client {
    globals: BTreeSet<String>,
    keys: Vec<(u32, KeyState)>,
    shortcuts: Option<ZwpKeyboardShortcutsInhibitManagerV1>,
    inhibited: bool,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Client {
    fn event(
        client: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
        {
            if interface == "wl_seat" {
                let seat: wl_seat::WlSeat = registry.bind(name, 1, qh, ());
                seat.get_keyboard(qh, ());
            } else if interface == "zwp_keyboard_shortcuts_inhibit_manager_v1" {
                client.shortcuts = Some(registry.bind(name, 1, qh, ()));
            }
            client.globals.insert(interface);
        }
    }
}

delegate_noop!(Client: ignore wl_seat::WlSeat);
delegate_noop!(Client: ZwpKeyboardShortcutsInhibitManagerV1);

impl Dispatch<ZwpKeyboardShortcutsInhibitorV1, ()> for Client {
    fn event(
        client: &mut Self,
        _: &ZwpKeyboardShortcutsInhibitorV1,
        event: zwp_keyboard_shortcuts_inhibitor_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        client.inhibited = matches!(event, zwp_keyboard_shortcuts_inhibitor_v1::Event::Active);
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Client {
    fn event(
        client: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_keyboard::Event::Key {
            key,
            state: WEnum::Value(state),
            ..
        } = event
        {
            client.keys.push((key, state));
        }
    }
}

#[test]
fn desktop_exposes_activation_and_forwards_f12_without_ime_admission() {
    let mut f = desktop();
    let mut queue = f.conn.new_event_queue();
    f.conn.display().get_registry(&queue.handle(), ());
    let mut client = Client::default();
    for _ in 0..2 {
        assert_eq!(f.done(), []);
        queue.dispatch_pending(&mut client).unwrap();
    }
    assert!(client.globals.contains("xdg_activation_v1"));
    assert!(!client.globals.contains("zwp_virtual_keyboard_manager_v1"));
    assert!(!client.globals.contains("zwlr_virtual_pointer_manager_v1"));
    assert!(client.globals.contains("xdg_wm_dialog_v1"));
    assert!(
        client
            .globals
            .contains("zwp_keyboard_shortcuts_inhibit_manager_v1")
    );
    assert!(!client.globals.contains("zwp_text_input_manager_v3"));
    assert!(!client.globals.contains("zwp_input_method_manager_v2"));
    let (provider, _peer) = UnixStream::pair().unwrap();
    let error = f.session.admit_input_method(provider).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Unsupported);

    press(&mut f.session, 88);
    assert_eq!(f.done(), []);
    queue.dispatch_pending(&mut client).unwrap();
    assert_eq!(
        client.keys,
        [(88, KeyState::Pressed), (88, KeyState::Released)]
    );
}

#[test]
fn vt_denial_and_same_console_balance_input_even_with_shortcuts_inhibited() {
    use KeyState::{Pressed, Released};

    let mut f = desktop();
    let mut queue = f.conn.new_event_queue();
    f.conn.display().get_registry(&queue.handle(), ());
    let mut client = Client::default();
    assert_eq!(f.done(), []);
    queue.dispatch_pending(&mut client).unwrap();
    let _inhibitor = client.shortcuts.as_ref().unwrap().inhibit_shortcuts(
        &f.surface,
        f.client.seat.as_ref().unwrap(),
        &queue.handle(),
        (),
    );
    assert_eq!(f.done(), []);
    queue.dispatch_pending(&mut client).unwrap();
    assert!(client.inhibited);

    let mut switches = Vec::new();
    let edges = [
        (29, true),
        (56, true),
        (65, true),
        (65, true),
        (65, false),
        (88, true),
        (56, false),
        (29, false),
        (88, false),
        (65, true),
        (65, false),
        (88, true),
        (88, false),
    ];
    replay_keys(&edges, |event, sources| {
        f.session.state.device_event(event, sources, |vt| {
            switches.push(vt);
            if vt == 7 {
                Err(ErrorKind::PermissionDenied.into())
            } else {
                Ok(())
            }
        });
    });
    assert_eq!(switches, [7, 12]);

    // Synthetic modifiers reach XKB, but cannot turn a real F key into
    // a console request.
    let s = &mut f.session;
    s.input(TestInput::Key(29, true, 20));
    s.input(TestInput::Key(56, true, 21));
    replay_keys(&[(65, true), (65, false)], |event, sources| {
        s.state
            .device_event(event, sources, |_| panic!("synthetic modifiers"));
    });
    s.input(TestInput::Key(56, false, 22));
    s.input(TestInput::Key(29, false, 23));
    assert_eq!(f.done(), []);
    queue.dispatch_pending(&mut client).unwrap();
    assert_eq!(
        client.keys,
        [
            (29, Pressed),
            (56, Pressed),
            (56, Released),
            (29, Released),
            (65, Pressed),
            (65, Released),
            (88, Pressed),
            (88, Released),
            (29, Pressed),
            (56, Pressed),
            (65, Pressed),
            (65, Released),
            (56, Released),
            (29, Released),
        ]
    );
    assert!(f.session.state.keyboard.pressed_keys().is_empty());
    assert!(client.inhibited);
}

#[test]
fn vt_chord_works_without_lock_focus_but_not_across_a_pending_reset() {
    let mut f = desktop();
    let state = &mut f.session.state;
    assert!(state.request_lock());
    let edges = [
        (97, true),
        (100, true),
        (87, true),
        (87, false),
        (100, false),
        (97, false),
    ];
    replay_keys(&edges, |event, sources| {
        state.device_event(event, sources, |_| panic!("old lock generation"));
    });
    assert!(state.take_lock_reset());
    let mut requested = None;
    replay_keys(&edges, |event, sources| {
        state.device_event(event, sources, |vt| {
            requested = Some(vt);
            Ok(())
        });
    });
    assert_eq!(requested, Some(11));
    assert!(state.locked());
    assert!(state.keyboard.current_focus().is_none());
    assert!(state.keyboard.pressed_keys().is_empty());
}

#[test]
fn modifier_drag_owns_the_pointer_without_an_implicit_client_grab() {
    let mut f = desktop();
    let session = &mut f.session;
    session.input(TestInput::Motion(32., 32., 1));
    session.input(TestInput::Key(125, true, 2));
    session.input(TestInput::Button(0x110, true, 3));
    assert_eq!(session.state.grab_owner(), Some(GrabOwner::Workspace));
    assert!(!session.state.grabbed());
    session.input(TestInput::Key(125, false, 4));
    assert_eq!(session.state.grab_owner(), Some(GrabOwner::Workspace));
    session.input(TestInput::CancelButton(0x110, 5));
    assert_eq!(session.state.grab_owner(), None);
    session.input(TestInput::Button(0x110, true, 6));
    assert_eq!(session.state.grab_owner(), Some(GrabOwner::Implicit));
    session.input(TestInput::Button(0x110, false, 7));
    assert_eq!(session.state.grab_owner(), None);
}

#[test]
fn lock_retires_a_submitted_desktop_without_granting_its_callbacks() {
    let mut f = desktop();
    f.commit(1, 0);
    f.submit(1, 10);
    assert!(f.session.state.request_lock());
    assert!(
        f.session
            .state
            .workspace_target_at((48., 32.).into())
            .is_none()
    );

    // The first paint turn may consume dirty while this head is still busy.
    f.session.state.dirty = false;
    assert!(!f.session.state.flipped(1, 10, ms(20)));
    assert!(f.session.state.dirty);
    assert!(f.session.workspace_status(HEAD).is_none());
    assert_eq!(f.done(), []);

    // A reused, pitched slot must lose every old pixel, even at the cursor.
    // Fixture::draw checks that row padding remains untouched.
    f.slot.0.fill(0x5a);
    f.draw();
    assert!(!f.session.state.submitted(HEAD, 1, 11, Ok(false)).unwrap());
    assert!(!f.session.state.flipped(1, 11, ms(21)));
    f.slot.0.fill(0x5a);
    f.submit(1, 12);
    for row in f.slot.0.as_chunks::<400>().0 {
        for pixel in row[..384].as_chunks::<4>().0 {
            assert_eq!(u32::from_ne_bytes(*pixel) & 0x00ff_ffff, 0);
        }
    }
    assert!(f.session.state.discard_scanout(1, 12));
    assert_eq!(f.done(), []);
}

fn two_tiles() -> Fixture {
    add_tile(desktop())
}

fn left_tile(f: &mut Fixture) {
    let workspace = f
        .session
        .state
        .focused_target()
        .unwrap()
        .placement
        .workspace;
    f.session.workspace_layout(workspace, Mode::Master).unwrap();
    let mut left = tempfile::tempfile().unwrap();
    left.write_all(&[73; 16384]).unwrap();
    f.client
        .toplevel
        .as_ref()
        .unwrap()
        .set_app_id("Left".into());
    f.client.attach_buffer(&f.queue.handle(), &f.surface, &left);
    f.dispatch();
}

fn add_tile(mut f: Fixture) -> Fixture {
    left_tile(&mut f);
    let mut right = tempfile::tempfile().unwrap();
    right.write_all(&[185; 16384]).unwrap();
    let surface = attach_window(&mut f.session, &right, &f.conn, &mut f.queue, &mut f.client);
    f.client
        .toplevel
        .as_ref()
        .unwrap()
        .set_app_id("Right".into());
    surface.commit();
    f.dispatch();
    f.session.state.update_workspaces().unwrap();
    f.session.present_workspaces().unwrap();
    f
}

fn screenshot(f: &mut Fixture, frame: u64) -> (crate::Screenshot, crate::Export) {
    shortcut(&mut f.session, Action::ScreenshotOutput);
    render_screenshot(f, frame)
}

pub(super) fn render_screenshot(f: &mut Fixture, frame: u64) -> (crate::Screenshot, crate::Export) {
    f.session.state.paint_cast();
    f.submit(1, frame);
    f.session.state.paint_cast();
    assert!(f.session.take_screenshot().is_none());
    assert!(
        f.session
            .state
            .flipped(1, frame, std::time::Duration::from_millis(frame * 10))
    );
    f.session.state.paint_cast();
    let shot = f.session.take_screenshot().unwrap();
    assert!(f.session.take_screenshot().is_none());
    assert!(f.session.take_export().is_none());
    shot
}

#[test]
fn screenshot_requires_a_flip_and_rechecks_public_surfaces_until_publication() {
    let mut f = two_tiles();
    f.session.input(TestInput::Motion(24., 40., 1));
    let (old, public) = screenshot(&mut f, 1);
    assert_eq!((public.width, public.height), (96, 64));
    let sample = |image: &crate::Export, x: usize| image.bgra.as_chunks::<4>().0[40 * 96 + x];
    assert_eq!(sample(&public, 24), [73, 73, 73, 255]);
    assert_eq!(sample(&public, 72), [185, 185, 185, 255]);

    let protect = || GraphicsConfig {
        private_apps: vec!["Right".into()],
        ..Default::default()
    };
    f.session.configure_scene(protect(), None).unwrap();
    f.session
        .configure_scene(GraphicsConfig::default(), None)
        .unwrap();
    let (new, _) = screenshot(&mut f, 2);
    assert!(!f.session.finish_screenshot(old));
    assert!(f.session.finish_screenshot(new));

    f.session.configure_scene(protect(), None).unwrap();
    let (receipt, hidden) = screenshot(&mut f, 3);
    assert_eq!(sample(&hidden, 24), [73, 73, 73, 255]);
    assert_eq!(sample(&hidden, 72), [23, 18, 13, 255]);
    assert!(f.session.request_lock());
    assert!(!f.session.finish_screenshot(receipt));
}

#[test]
fn window_screenshot_tracks_the_focused_body_not_the_pointer_or_its_slot() {
    let mut f = two_tiles();
    f.session.input(TestInput::Motion(24., 40., 1));
    let focused = f.session.state.focused_target().unwrap();
    assert_eq!(
        f.session.state.workspace_target_at((72., 40.).into()),
        Some(focused)
    );
    shortcut(&mut f.session, Action::ScreenshotWindow);
    let (receipt, image) = render_screenshot(&mut f, 1);
    // The square client is fitted into a taller tile. No matte bars, UI or
    // samples from the other visible client belong in the result.
    assert_eq!((image.width, image.height), (48, 48));
    assert_eq!(image.bgra.len(), 48 * 48 * 4);
    assert!(
        image
            .bgra
            .as_chunks::<4>()
            .0
            .iter()
            .all(|p| *p == [185, 185, 185, 255])
    );
    f.session
        .workspace_float(
            focused.placement,
            Some(Rect {
                origin: Point { x: 24, y: 8 },
                size: Size::new(40, 40).unwrap(),
            }),
        )
        .unwrap();
    f.session.state.update_workspaces().unwrap();
    f.session.present_workspaces().unwrap();
    assert!(!f.session.finish_screenshot(receipt));

    f.session
        .configure_scene(
            GraphicsConfig {
                private_apps: vec!["Right".into()],
                ..Default::default()
            },
            None,
        )
        .unwrap();
    shortcut(&mut f.session, Action::ScreenshotWindow);
    f.session.state.paint_cast();
    f.submit(1, 2);
    assert!(f.session.state.flipped(1, 2, ms(20)));
    f.session.state.paint_cast();
    // A private selection is a refusal, not permission to capture the head.
    assert!(f.session.take_screenshot().is_none());
    let (public, image) = screenshot(&mut f, 3);
    assert_eq!((image.width, image.height), (96, 64));
    assert!(f.session.finish_screenshot(public));
}

#[test]
fn translucent_window_screenshot_cannot_sample_its_public_neighbor() {
    let mut f = two_tiles();
    let focused = f.session.state.focused_target().unwrap();
    f.session
        .workspace_float(
            focused.placement,
            Some(Rect {
                origin: Point { x: 24, y: 8 },
                size: Size::new(40, 40).unwrap(),
            }),
        )
        .unwrap();
    f.session.state.update_workspaces().unwrap();
    f.session.present_workspaces().unwrap();
    f.session
        .set_workspace_scene(SceneProfile {
            timing: crate::Timing::REDUCED,
            style: crate::Style {
                opacity: 128,
                radius: 12,
                shadow: 0,
                ..Default::default()
            },
        })
        .unwrap();
    f.session.present_workspaces().unwrap();
    let (all, scene) = screenshot(&mut f, 1);
    assert!(f.session.finish_screenshot(all));
    shortcut(&mut f.session, Action::ScreenshotWindow);
    let (only, window) = render_screenshot(&mut f, 2);
    assert!(f.session.finish_screenshot(only));
    assert_eq!((window.width, window.height), (40, 40));
    let corner = window.bgra.as_chunks::<4>().0[0];
    let center = window.bgra.as_chunks::<4>().0[20 * 40 + 20];
    assert_ne!(corner, scene.bgra.as_chunks::<4>().0[8 * 96 + 24]);
    assert_ne!(center, scene.bgra.as_chunks::<4>().0[28 * 96 + 44]);
    assert!(center[0] > 100 && corner[0] < 30);
}

#[test]
fn replacing_the_screenshot_output_during_encoding_invalidates_its_receipt() {
    let mut f = two_tiles();
    let (receipt, _) = screenshot(&mut f, 1);
    let session = &mut f.session;
    session.input(TestInput::RemoveOutput(HEAD));
    let replacement = session.state.virtual_output(HEAD, 0, 1.0, 96, 64).unwrap();
    session
        .state
        .connect_workspace(HEAD, &replacement.head, "Virtual-1")
        .unwrap();
    session.outputs.push(replacement);
    session.state.update_workspaces().unwrap();
    session.present_workspaces().unwrap();
    assert!(!session.finish_screenshot(receipt));
}

#[test]
fn refresh_recovery_keeps_a_verified_peers_stream_through_stale_shell_replacement() {
    use super::super::Receipt;
    let mut f = two_tiles();
    add_right(&mut f.session);
    let mut portal = Portal::new(&mut f.session);
    portal.start(&mut f.session, HEAD, false);
    portal.capture(&mut f.session);
    f.submit(1, 1);
    assert!(f.session.state.flipped(1, 1, ms(10)));
    f.session.state.paint_cast();
    let epoch = f.session.portal_epoch();
    f.session.state.discard_capture(1, true);
    f.session.state.withdraw_scanout(1);
    let replacement = Receipt::RecoveringRefresh.rejected(true);
    f.session.state.withdraw_scanout(1);
    f.session.state.sync_cast();
    assert!(replacement.preserves_grant(&f.session.state, 1));
    assert!(!replacement.preserves_grant(&f.session.state, HEAD));
    assert!(
        !replacement
            .rejected(false)
            .preserves_grant(&f.session.state, 1)
    );
    assert_eq!(f.session.portal_epoch(), epoch);
    assert!(f.session.workspace_status(1).is_none());
    f.submit(1, 2);
    assert!(f.session.state.flipped(1, 2, ms(20)));
    f.session.state.paint_cast();
    assert!(portal.read(&mut f.session));
    assert_eq!(portal.pixel(72, 40), [185, 185, 185, 255]);
}

#[test]
fn a_retired_indicator_does_not_disconnect_a_switch_or_an_idle_broker() {
    for switching in [false, true] {
        let mut f = two_tiles();
        let mut portal = Portal::new(&mut f.session);
        portal.start(&mut f.session, HEAD, false);
        f.submit(1, 1);
        assert!(f.session.state.flipped(1, 1, ms(10)));
        portal.capture(&mut f.session);
        let epoch = f.session.portal_epoch();
        f.submit(1, 2);
        if switching {
            f.session.state.switch_sharing();
            assert!(f.session.take_sharing_switch().is_some());
        }
        portal.close(&mut f.session);
        assert!(portal.failed());
        assert!(f.session.state.flipped(1, 2, ms(20)));
        f.session.state.sync_cast();
        assert!(f.session.portal_attached());
        assert!(f.session.portal_ready());
        assert_eq!(f.session.portal_epoch(), epoch);
        assert_eq!(portal.pixel(72, 40), [0, 0, 0, 255]);
        portal.start(&mut f.session, HEAD, false);
        portal.capture(&mut f.session);
        assert!(f.session.state.next_cast().is_none());
        f.submit(1, 3);
        assert!(f.session.state.flipped(1, 3, ms(30)));
        f.session.state.paint_cast();
        assert!(!portal.read(&mut f.session));
        f.submit(1, 4);
        assert!(f.session.state.flipped(1, 4, ms(40)));
        f.session.state.paint_cast();
        assert!(portal.read(&mut f.session));
        assert_eq!(portal.presented(), Some(ms(40)));
        assert_eq!(portal.pixel(72, 40), [185, 185, 185, 255]);
    }
}

#[test]
fn an_explicit_stop_also_rejects_a_voluntarily_closed_inflight_marker() {
    let mut f = two_tiles();
    let mut portal = Portal::new(&mut f.session);
    portal.start(&mut f.session, HEAD, false);
    f.submit(1, 1);
    portal.close(&mut f.session);
    f.session.state.stop_sharing();
    assert!(!f.session.state.flipped(1, 1, ms(10)));
    assert!(!f.session.portal_attached());
}

#[test]
fn an_ordinary_flip_after_approval_neither_releases_pixels_nor_revokes_the_choice() {
    let mut f = two_tiles();
    let mut portal = Portal::new(&mut f.session);
    f.submit(1, 1);
    portal.start(&mut f.session, HEAD, false);
    portal.capture(&mut f.session);
    let epoch = f.session.portal_epoch();
    assert!(f.session.state.flipped(1, 1, ms(10)));
    f.session.state.sync_cast();
    f.session.state.paint_cast();
    assert!(f.session.workspace_status(HEAD).is_some());
    assert_eq!(f.session.portal_epoch(), epoch);
    assert!(f.session.portal_attached());
    assert!(!portal.read(&mut f.session));
    assert_eq!(portal.pixel(72, 40), [0; 4]);
    f.submit(1, 2);
    assert!(f.session.state.flipped(1, 2, ms(20)));
    f.session.state.paint_cast();
    assert!(!portal.read(&mut f.session));
    f.submit(1, 3);
    assert!(f.session.state.flipped(1, 3, ms(30)));
    f.session.state.paint_cast();
    assert!(portal.read(&mut f.session));
    assert_eq!(portal.presented(), Some(ms(30)));
    assert_eq!(portal.pixel(72, 40), [185, 185, 185, 255]);
}

#[test]
fn local_screenshot_cannot_consume_or_replace_a_portal_grant() {
    let mut f = two_tiles();
    let mut portal = Portal::new(&mut f.session);
    portal.start(&mut f.session, HEAD, false);
    portal.capture(&mut f.session);
    shortcut(&mut f.session, Action::Screenshot);
    shortcut(&mut f.session, Action::ScreenshotOutput);
    f.submit(1, 1);
    assert!(f.session.state.flipped(1, 1, ms(10)));
    f.session.state.paint_cast();
    f.submit(1, 2);
    assert!(f.session.state.flipped(1, 2, ms(20)));
    f.session.state.paint_cast();
    assert!(portal.read(&mut f.session));
    assert_eq!(portal.pixel(72, 40), [185, 185, 185, 255]);
    assert!(f.session.take_screenshot().is_none());
}

#[test]
fn changed_privacy_retires_a_submitted_cast_before_a_fresh_grant_can_present() {
    const MASK: [u8; 4] = [23, 18, 13, 255];
    const BLACK: [u8; 4] = [0, 0, 0, 255];
    let protect = |apps: &[&str]| GraphicsConfig {
        private_apps: apps.iter().map(|s| (*s).to_owned()).collect(),
        ..Default::default()
    };
    let mut f = two_tiles();
    let focus = f.session.state.focused_target().unwrap();
    f.session
        .configure_scene(protect(&["Right", "Other"]), None)
        .unwrap();
    let mut old = Portal::new(&mut f.session);
    old.start(&mut f.session, HEAD, false);
    old.capture(&mut f.session);
    f.submit(1, 1);
    assert!(f.session.state.flipped(1, 1, ms(10)));
    f.session.state.paint_cast();
    f.submit(1, 2);

    // Neither a rejected mixed update nor a different spelling of the same
    // set may cancel the pending copy or change what it will deliver.
    let mut invalid = protect(&["Left"]);
    invalid.outputs.insert(
        "Virtual-1".into(),
        OutputConfig {
            white_nits: 0,
            ..Default::default()
        },
    );
    assert_eq!(
        f.session.configure_scene(invalid, None).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    assert!(f.session.portal_attached());
    f.session
        .configure_scene(protect(&["Other", "Right", "Other"]), None)
        .unwrap();
    assert!(f.session.portal_attached());
    assert!(f.session.state.flipped(1, 2, ms(20)));
    f.session.state.paint_cast();
    assert!(old.read(&mut f.session));
    assert_eq!(old.presented(), Some(ms(20)));
    assert_eq!(old.pixel(24, 40), [73, 73, 73, 255]);
    assert_eq!(old.pixel(72, 40), MASK);

    // Observe the monitor's own rate deadline across both grants. Leave a
    // real painted, submitted copy outstanding, not just a frame request.
    let runtime = Runtime::new().unwrap();
    let paint_due = |session: &mut Session| {
        let due = session.state.cast_deadline().unwrap();
        runtime.block_on(async { sleep_until(due).await });
        session.state.paint_cast();
    };
    old.capture(&mut f.session);
    paint_due(&mut f.session);
    f.submit(1, 3);
    assert!(!old.read(&mut f.session));
    f.session.configure_scene(protect(&["Left"]), None).unwrap();
    assert!(!f.session.portal_attached());
    assert_eq!(old.pixel(24, 40), BLACK);
    assert_eq!(old.pixel(72, 40), BLACK);

    // The replacement peer submits its request before the old flip arrives.
    // It must see neither that copy nor a receipt for its own indicator.
    let mut fresh = Portal::new(&mut f.session);
    fresh.start(&mut f.session, HEAD, false);
    fresh.capture(&mut f.session);
    assert!(!f.session.state.flipped(1, 3, ms(30)));
    f.session.state.paint_cast();
    assert!(!fresh.read(&mut f.session));
    assert_eq!(fresh.pixel(24, 40), [0; 4]);
    assert_eq!(f.session.state.focused_target(), Some(focus));
    f.submit(1, 4);
    assert!(f.session.state.flipped(1, 4, ms(40)));
    paint_due(&mut f.session);
    f.submit(1, 5);
    assert!(!fresh.read(&mut f.session));
    assert_eq!(fresh.presented(), None);
    assert_eq!(fresh.pixel(24, 40), [0; 4]);
    assert!(f.session.state.flipped(1, 5, ms(50)));
    f.session.state.paint_cast();
    assert!(fresh.read(&mut f.session));
    assert_eq!(fresh.presented(), Some(ms(50)));
    assert_eq!(fresh.pixel(24, 40), MASK);
    assert_eq!(fresh.pixel(72, 40), [185, 185, 185, 255]);
    assert_eq!(old.pixel(24, 40), BLACK);

    // No new client buffer: both window interiors remain visible
    // on the pitched scanout, including the newly protected left tile.
    for (x, value) in [(24, 73), (72, 185)] {
        let offset = 40 * 400 + x * 4;
        assert_eq!(f.slot.0[offset..offset + 3], [value; 3]);
    }
    assert_eq!(f.session.state.focused_target(), Some(focus));
}

#[test]
fn rejected_desktop_graphics_preserve_the_active_scene() {
    let mut f = desktop();
    let profile = SceneProfile::default();
    let window = WindowConfig {
        profile,
        ..WindowConfig::default()
    };
    f.session
        .configure_scene(GraphicsConfig::default(), Some(window))
        .unwrap();
    for mode in [SignalPolicy::Auto, SignalPolicy::Hdr] {
        let mut graphics = GraphicsConfig::default();
        graphics.outputs.insert(
            "Disconnected".into(),
            OutputConfig {
                mode,
                white_nits: 9091,
                ..Default::default()
            },
        );
        let error = f.session.configure_scene(graphics, None).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert_eq!(f.session.state.scene_profile(), Some(profile));
    }
    let graphics = GraphicsConfig {
        effect: Some(Program::bundled().unwrap()),
        ..Default::default()
    };
    let error = f.session.configure_graphics(graphics).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Unsupported);
    assert!(!f.session.state.animating());
    f.session
        .configure_scene(GraphicsConfig::default(), None)
        .unwrap();
    assert_eq!(f.session.state.scene_profile(), None);
}

fn add_right(session: &mut Session) {
    let state = &mut session.state;
    let right = state.virtual_output(1, 96, 1.0, 96, 64).unwrap();
    state
        .connect_workspace(1, &right.head, "Virtual-2")
        .unwrap();
    session.outputs.push(right);
    session.state.update_workspaces().unwrap();
    session.present_workspaces().unwrap();
}

fn shortcut(session: &mut Session, action: Action) {
    let profile = Profile {
        bindings: Some(vec![Binding {
            key: Key::Code(104),
            action,
            modifiers: Default::default(),
            trigger: Trigger::Press,
            cooldown_ms: 0,
            label: None,
        }]),
        ..Default::default()
    };
    session.install_keyboard(profile.prepare().unwrap());
    press(session, 104);
}

#[test]
fn ordinary_window_follows_presented_focus_not_an_earlier_spawn() {
    let mut f = desktop();
    let session = &mut f.session;
    add_right(session);
    let left = session.state.focused_target().unwrap();
    assert_eq!(left.output, session.workspace_output(HEAD).unwrap());
    let right = session.workspace_output(1).unwrap();
    let workspace = session
        .workspace_scene()
        .unwrap()
        .desktop()
        .active(right)
        .unwrap();
    session
        .workspace_subscribe(workspace, "docs", Subscription::Saved)
        .unwrap();
    session
        .workspace_share(left.placement.window, "docs")
        .unwrap();
    session.state.update_workspaces().unwrap();
    session.present_workspaces().unwrap();
    assert_eq!(session.state.focused_target(), Some(left));

    // An accepted launch need not produce a window. Leave the pointer on
    // the left, but transfer keyboard control to the shown copy on the right.
    shortcut(session, Action::Spawn(["editor".to_owned()].into()));
    assert!(matches!(
        session.take_desktop_request(),
        Some(Request::Spawn(_))
    ));
    let copy = session
        .workspace_scene()
        .unwrap()
        .views(right)
        .next()
        .unwrap()
        .target;
    assert_eq!(session.workspace_focus(copy).unwrap(), Transfer::Applied);
    session.state.update_workspaces().unwrap();
    session.present_workspaces().unwrap();
    assert_eq!(session.state.focused_target(), Some(copy));

    let file = tempfile::tempfile().unwrap();
    file.set_len(16384).unwrap();
    let _other = attach(session, &file);
    session.present_workspaces().unwrap();
    let scene = session.workspace_scene().unwrap();
    let new = scene
        .desktop()
        .windows()
        .find(|&id| id != left.placement.window)
        .unwrap();
    assert_eq!(scene.desktop().home(new), Some(workspace));
    assert_eq!(scene.control().owner(new).unwrap().output, right);
}

#[test]
fn keyboard_returns_from_an_empty_tail_even_with_pointer_on_another_head() {
    let mut f = desktop();
    let session = &mut f.session;
    add_right(session);
    session.input(TestInput::Motion(144., 32., 0));
    let left = session.workspace_output(HEAD).unwrap();
    let scene = session.workspace_scene().unwrap();
    let first = scene.desktop().active(left).unwrap();
    let tail = *scene.desktop().list(left).unwrap().last().unwrap();
    session.workspace_activate(tail).unwrap();
    session.state.update_workspaces().unwrap();
    session.present_workspaces().unwrap();
    assert!(session.state.focus_id().is_none());
    shortcut(session, Action::PreviousWorkspace);
    session.state.update_workspaces().unwrap();
    session.present_workspaces().unwrap();
    assert_eq!(
        session.workspace_scene().unwrap().desktop().active(left),
        Some(first)
    );
    assert_eq!(session.workspace_status(HEAD).unwrap().switches, 2);
    assert!(session.state.focus_id().is_some());
}
