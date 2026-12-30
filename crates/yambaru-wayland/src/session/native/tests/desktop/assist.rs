//! Two real desktop toplevels on one connection plus a separate, inherited
//! Wayland connection. Observe the recipient, not just internal acceptance.

use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::time::Duration;

use compio::runtime::Runtime;
use rustix::process::{Pid, PidfdFlags, getpid, pidfd_open};
use wayland_client::protocol::wl_keyboard::KeyState::{self, Pressed, Released};
use wayland_client::protocol::{wl_callback, wl_keyboard, wl_pointer, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1 as Keys;
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1 as Keyboard;
use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1 as Pointers;
use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1 as Pointer;

use super::{
    Action, Binding, Event, Fixture, GraphicsConfig, Key, Profile, Request, Session, TestInput,
    Trigger, two_tiles,
};
use crate::keyboard::Modifiers;
use crate::native::{Sources, with_release};
use crate::session::tests::configure_window;

const LOGO: u32 = 125;
const START: u32 = 21;
const RIGHT: u32 = 106;

fn profile(app: &str) -> Profile {
    let binding = Binding {
        key: Key::Code(START),
        modifiers: Modifiers {
            logo: true,
            ..Default::default()
        },
        action: Action::AssistWindow {
            app_id: app.into(),
            command: [String::from("/example/reader")].into(),
        },
        trigger: Trigger::Press,
        cooldown_ms: 0,
        label: None,
    };
    // If a device is mistakenly routed through desktop policy the Right
    // arrow would request logout instead of reaching the client.
    let quit = Binding {
        key: Key::Code(RIGHT),
        modifiers: Default::default(),
        action: Action::Quit,
        ..binding.clone()
    };
    Profile {
        layouts: vec!["us".into()],
        bindings: Some(vec![binding, quit]),
        ..Default::default()
    }
}

fn desktop() -> Fixture {
    let mut f = two_tiles();
    f.session
        .install_keyboard(profile("Right").prepare().unwrap());
    f.session.input(TestInput::Motion(72., 32., 1));
    f
}

fn edge(s: &mut Session, sources: Option<Sources<'_>>, code: u32, down: bool) {
    s.state.source_event(
        Event::Key {
            device: 1,
            code,
            down,
            time: 1,
            cancelled: false,
        },
        sources,
    );
}

fn chord(s: &mut Session) {
    with_release(|sources, _peer| {
        for (code, down) in [(LOGO, true), (START, true), (LOGO, false), (START, false)] {
            edge(s, Some(sources), code, down);
        }
        if let Some(due) = s.state.release_deadline() {
            s.state.settle_releases(due, false, |r| sources.live(r));
        }
    });
    s.state.dispatch_assistance(true);
}

fn request(s: &mut Session) -> u64 {
    let Request::Assist { id, command } = s.take_desktop_request().expect("physical approval")
    else {
        panic!("unexpected launcher request")
    };
    assert_eq!(&*command, ["/example/reader"]);
    assert_eq!(s.assistance_recipient(id), Some(std::process::id()));
    id
}

#[derive(Default)]
struct Devices {
    seat: Option<wl_seat::WlSeat>,
    keys: Option<Keys>,
    pointer: Option<Pointers>,
    map: Option<(OwnedFd, u32)>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Devices {
    fn event(
        d: &mut Self,
        reg: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        q: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match (interface.as_str(), version) {
                ("wl_seat", 7) => {
                    let seat: wl_seat::WlSeat = reg.bind(name, 7, q, ());
                    seat.get_keyboard(q, ());
                    d.seat = Some(seat);
                }
                ("zwp_virtual_keyboard_manager_v1", 1) => d.keys = Some(reg.bind(name, 1, q, ())),
                ("zwlr_virtual_pointer_manager_v1", 1) => {
                    d.pointer = Some(reg.bind(name, 1, q, ()))
                }
                _ => panic!("unexpected private global: {interface} v{version}"),
            }
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Devices {
    fn event(
        d: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                fd,
                size,
            } => d.map = Some((fd, size)),
            wl_keyboard::Event::RepeatInfo { rate: 0, .. } => (),
            _ => panic!("the helper has no keyboard focus or desktop event stream"),
        }
    }
}

delegate_noop!(Devices: ignore wl_callback::WlCallback);
delegate_noop!(Devices: ignore wl_seat::WlSeat);
delegate_noop!(Devices: ignore Keys);
delegate_noop!(Devices: ignore Pointers);
delegate_noop!(Devices: ignore Keyboard);
delegate_noop!(Devices: ignore Pointer);

struct Helper {
    id: u64,
    conn: Connection,
    keyboard: Keyboard,
    pointer: Pointer,
    map_size: u32,
}

impl Helper {
    fn open(s: &mut Session) -> Self {
        Self::connect(s, pidfd_open(getpid(), PidfdFlags::empty()).unwrap(), true)
    }

    fn connect(s: &mut Session, process: OwnedFd, mapped: bool) -> Self {
        chord(s);
        let id = request(s);
        Self::admit(s, id, process, mapped)
    }

    fn admit(s: &mut Session, id: u64, process: OwnedFd, mapped: bool) -> Self {
        let (socket, peer) = UnixStream::pair().unwrap();
        s.admit_assistance(id, socket, process).unwrap();
        let conn = Connection::from_socket(peer).unwrap();
        let mut queue = conn.new_event_queue();
        let q = queue.handle();
        let mut d = Devices::default();
        conn.display().get_registry(&q, ());
        for _ in 0..2 {
            conn.display().sync(&q, ());
            conn.flush().unwrap();
            s.state.dispatch_assistance(true);
            assert!(s.assistance_current(id));
            queue.prepare_read().unwrap().read().unwrap();
            queue.dispatch_pending(&mut d).unwrap();
        }
        let seat = d.seat.unwrap();
        let keyboard = d.keys.unwrap().create_virtual_keyboard(&seat, &q, ());
        let pointer = d
            .pointer
            .unwrap()
            .create_virtual_pointer(Some(&seat), &q, ());
        let (fd, size) = d.map.unwrap();
        if mapped {
            keyboard.keymap(1, fd.as_fd(), size);
        }
        let helper = Self {
            id,
            conn,
            keyboard,
            pointer,
            map_size: size,
        };
        helper.send(s);
        assert!(s.assistance_current(id));
        helper
    }

    fn send(&self, s: &mut Session) {
        self.conn.flush().unwrap();
        s.state.dispatch_assistance(true);
    }

    fn press(&self, s: &mut Session) {
        self.keyboard.key(9, RIGHT, 1);
        self.send(s);
        assert!(s.assistance_current(self.id));
    }
}

#[derive(Debug, PartialEq)]
enum Edge {
    Key(u8, u32, KeyState),
    Enter(u8, u32),
    Leave(u8),
    Motion,
    Scroll(f64),
    Click,
}

#[derive(Default)]
struct Events(Vec<Edge>);

impl Dispatch<wl_keyboard::WlKeyboard, u8> for Events {
    fn event(
        d: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        id: &u8,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(state),
                ..
            } => d.0.push(Edge::Key(*id, key, state)),
            wl_keyboard::Event::Enter { surface, keys, .. } => {
                let (down, tail) = keys.as_chunks::<4>();
                assert!(tail.is_empty());
                assert!(!down.contains(&RIGHT.to_ne_bytes()));
                d.0.push(Edge::Enter(*id, surface.id().protocol_id()));
            }
            wl_keyboard::Event::Leave { .. } => d.0.push(Edge::Leave(*id)),
            _ => (),
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for Events {
    fn event(
        d: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Motion { .. } => d.0.push(Edge::Motion),
            wl_pointer::Event::Axis { value, .. } => d.0.push(Edge::Scroll(value)),
            wl_pointer::Event::Button { .. } => d.0.push(Edge::Click),
            _ => (),
        }
    }
}

struct Receiver(EventQueue<Events>);

impl Receiver {
    fn new(f: &mut Fixture) -> Self {
        let queue = f.conn.new_event_queue();
        let q = queue.handle();
        let seat = f.client.seat.as_ref().unwrap();
        seat.get_keyboard(&q, 1);
        seat.get_pointer(&q, ());
        let mut receiver = Self(queue);
        let initial = receiver.read(f);
        assert!(initial.iter().any(|event| matches!(event, Edge::Enter(1, surface) if *surface != f.surface.id().protocol_id())));
        receiver
    }

    fn read(&mut self, f: &mut Fixture) -> Vec<Edge> {
        f.done();
        let mut events = Events::default();
        self.0.dispatch_pending(&mut events).unwrap();
        events.0
    }
}

#[test]
fn approval_requires_every_physical_edge_and_a_drained_seat() {
    for missing in 0..4 {
        let mut f = desktop();
        let s = &mut f.session;
        with_release(|sources, _peer| {
            for (n, (code, down)) in [(LOGO, true), (START, true), (START, false), (LOGO, false)]
                .into_iter()
                .enumerate()
            {
                edge(s, (n != missing).then_some(sources), code, down);
                s.state.dispatch_assistance(true);
                assert_eq!(s.take_desktop_request(), None);
            }
        });
    }
    let mut f = desktop();
    let s = &mut f.session;
    with_release(|sources, _peer| {
        for (code, down) in [(LOGO, true), (START, true), (START, false)] {
            edge(s, Some(sources), code, down);
            s.state.dispatch_assistance(true);
            assert_eq!(s.take_desktop_request(), None);
        }
        edge(s, Some(sources), LOGO, false);
        s.state.dispatch_assistance(false);
        assert_eq!(s.take_desktop_request(), None);
        let due = s.state.release_deadline().unwrap();
        s.state
            .settle_releases(due - Duration::from_nanos(1), false, |r| sources.live(r));
        s.state.dispatch_assistance(true);
        assert_eq!(s.take_desktop_request(), None);
        s.state.settle_releases(due, false, |r| sources.live(r));
        assert_eq!(s.state.release_deadline(), None);
        let id = request(s);
        assert!(s.assistance_current(id));
        s.state.dispatch_assistance(true);
        assert_eq!(s.take_desktop_request(), None);
    });
}

#[test]
fn losing_a_source_after_the_final_up_or_forcing_a_new_down_cannot_approve() {
    for unplug in [false, true] {
        let mut f = desktop();
        let s = &mut f.session;
        with_release(|sources, peer| {
            for (code, down) in [(LOGO, true), (START, true), (START, false), (LOGO, false)] {
                edge(s, Some(sources), code, down);
            }
            let due = s.state.release_deadline().unwrap();
            if unplug {
                drop(peer);
            } else {
                // This down forces the previous release batch before routing.
                edge(s, Some(sources), 30, true);
            }
            s.state.settle_releases(due, false, |r| sources.live(r));
            s.state.dispatch_assistance(true);
            assert!(!s.state.assistance.armed());
            assert_eq!(s.take_desktop_request(), None);
        });
    }
}

#[test]
fn wrong_focus_private_targets_and_a_lost_source_never_launch() {
    let mut f = desktop();
    let s = &mut f.session;
    s.install_keyboard(profile("Left").prepare().unwrap());
    chord(s);
    assert_eq!(s.take_desktop_request(), None);
    s.install_keyboard(profile("Right").prepare().unwrap());
    with_release(|sources, peer| {
        edge(s, Some(sources), LOGO, true);
        edge(s, Some(sources), START, true);
        drop(peer);
        edge(s, Some(sources), START, false);
        edge(s, Some(sources), LOGO, false);
        s.state.dispatch_assistance(true);
        assert_eq!(s.take_desktop_request(), None);
    });
    s.configure_scene(
        GraphicsConfig {
            private_apps: vec!["Right".into()],
            ..Default::default()
        },
        None,
    )
    .unwrap();
    chord(s);
    assert_eq!(s.take_desktop_request(), None);
}

#[test]
fn delayed_exec_duplicate_admission_and_old_exit_cannot_take_a_new_grant() {
    let mut f = desktop();
    let s = &mut f.session;
    chord(s);
    let old = request(s);
    s.install_keyboard(profile("Right").prepare().unwrap());
    let h = Helper::open(s);
    assert_ne!(h.id, old);
    for id in [old, h.id] {
        let (socket, _peer) = UnixStream::pair().unwrap();
        assert_eq!(
            s.admit_assistance(
                id,
                socket,
                pidfd_open(getpid(), PidfdFlags::empty()).unwrap()
            )
            .unwrap_err()
            .kind(),
            std::io::ErrorKind::PermissionDenied
        );
    }
    s.end_assistance(old);
    assert!(s.assistance_current(h.id));
    s.state.native_event(Event::DeviceLost { device: 1 });
    assert!(!s.assistance_current(h.id));
}

#[test]
fn one_navigation_pair_bypasses_quit_and_uses_only_the_original_resources() {
    let mut f = desktop();
    let h = Helper::open(&mut f.session);
    let mut receiver = Receiver::new(&mut f);
    h.press(&mut f.session);
    assert_eq!(receiver.read(&mut f), [Edge::Key(1, RIGHT, Pressed)]);
    assert!(f.session.state.keyboard.pressed_keys().is_empty());
    assert!(f.session.state.trigger.is_none());
    assert_eq!(f.session.take_desktop_request(), None);
    f.client
        .seat
        .as_ref()
        .unwrap()
        .get_keyboard(&receiver.0.handle(), 2);
    assert!(matches!(&receiver.read(&mut f)[..], [Edge::Enter(2, _)]));
    h.keyboard.key(11, RIGHT, 0);
    h.send(&mut f.session);
    assert_eq!(receiver.read(&mut f), [Edge::Key(1, RIGHT, Released)]);
    assert!(f.session.assistance_current(h.id));
}

#[test]
fn held_navigation_is_balanced_before_focus_leaves_even_within_one_client() {
    let mut f = desktop();
    let h = Helper::open(&mut f.session);
    let mut receiver = Receiver::new(&mut f);
    h.press(&mut f.session);
    f.session.state.shortcut(Action::FocusLeft, None);
    f.session.state.update_workspaces().unwrap();
    f.session.present_workspaces().unwrap();
    let events = receiver.read(&mut f);
    assert_eq!(
        events,
        [
            Edge::Key(1, RIGHT, Pressed),
            Edge::Key(1, RIGHT, Released),
            Edge::Leave(1),
            Edge::Enter(1, f.surface.id().protocol_id())
        ]
    );
    assert!(!f.session.assistance_current(h.id));
}

fn map_without_presenting(f: &mut Fixture) -> wayland_client::protocol::wl_surface::WlSurface {
    let pending = configure_window(&mut f.session, &f.conn, &mut f.queue, &mut f.client);
    let file = tempfile::tempfile().unwrap();
    file.set_len(16384).unwrap();
    f.client.attach_buffer(&f.queue.handle(), &pending, &file);
    f.dispatch();
    assert!(f.session.state.window_focus_pending());
    pending
}

fn dismiss_proposal(f: &mut Fixture, pending: &wayland_client::protocol::wl_surface::WlSurface) {
    f.client.toplevel.as_ref().unwrap().destroy();
    f.client.xdg.as_ref().unwrap().destroy();
    pending.destroy();
    f.dispatch();
}

#[test]
fn an_approved_launch_waits_for_the_proposed_map_without_admitting_early() {
    let mut f = desktop();
    chord(&mut f.session);
    let id = request(&mut f.session);
    let pending = map_without_presenting(&mut f);
    f.session.state.dispatch_assistance(true);
    assert!(f.session.assistance_current(id));
    assert!(f.session.assistance_deferred(id));
    let (socket, _peer) = UnixStream::pair().unwrap();
    assert_eq!(
        f.session
            .admit_assistance(
                id,
                socket,
                pidfd_open(getpid(), PidfdFlags::empty()).unwrap()
            )
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::PermissionDenied
    );
    dismiss_proposal(&mut f, &pending);
    f.session.state.update_workspaces().unwrap();
    f.session.present_workspaces().unwrap();
    assert!(!f.session.assistance_deferred(id));
    let h = Helper::admit(
        &mut f.session,
        id,
        pidfd_open(getpid(), PidfdFlags::empty()).unwrap(),
        true,
    );
    let mut receiver = Receiver::new(&mut f);
    h.press(&mut f.session);
    assert_eq!(receiver.read(&mut f), [Edge::Key(1, RIGHT, Pressed)]);
}

#[test]
fn an_unpresented_window_pauses_delivery_until_it_withdraws_or_wins_the_keyboard() {
    for withdraw in [false, true] {
        let mut f = desktop();
        let h = Helper::open(&mut f.session);
        let mut receiver = Receiver::new(&mut f);
        h.press(&mut f.session);
        assert_eq!(receiver.read(&mut f), [Edge::Key(1, RIGHT, Pressed)]);
        let pending = map_without_presenting(&mut f);
        h.keyboard.key(12, RIGHT, 0);
        h.keyboard.key(13, 105, 1);
        h.keyboard.key(14, 105, 0);
        h.send(&mut f.session);
        assert!(f.session.assistance_current(h.id));
        assert_eq!(receiver.read(&mut f), []);
        if withdraw {
            dismiss_proposal(&mut f, &pending);
        }
        f.session.state.update_workspaces().unwrap();
        f.session.present_workspaces().unwrap();
        f.session.state.dispatch_assistance(true);
        let events = receiver.read(&mut f);
        if withdraw {
            assert_eq!(
                events,
                [
                    Edge::Key(1, RIGHT, Released),
                    Edge::Key(1, 105, Pressed),
                    Edge::Key(1, 105, Released)
                ]
            );
            assert!(f.session.assistance_current(h.id));
        } else {
            assert_eq!(
                events,
                [
                    Edge::Key(1, RIGHT, Released),
                    Edge::Leave(1),
                    Edge::Enter(1, pending.id().protocol_id())
                ]
            );
            assert!(!f.session.assistance_current(h.id));
        }
    }
}

#[test]
fn software_shutdown_flushes_the_final_up_without_another_dispatch() {
    let mut f = desktop();
    let h = Helper::open(&mut f.session);
    let mut receiver = Receiver::new(&mut f);
    h.press(&mut f.session);
    assert_eq!(receiver.read(&mut f), [Edge::Key(1, RIGHT, Pressed)]);
    f.session.end_assistance(h.id);
    Runtime::new().unwrap().block_on(f.session.drain()).unwrap();
    // A fixture roundtrip would flush the server and hide a missing up.
    receiver.0.prepare_read().unwrap().read().unwrap();
    let mut events = Events::default();
    receiver.0.dispatch_pending(&mut events).unwrap();
    assert_eq!(events.0, [Edge::Key(1, RIGHT, Released)]);
}

#[test]
fn withdrawal_balances_once_and_discards_already_buffered_requests() {
    for cause in [
        "lock",
        "reload",
        "rename",
        "disconnect",
        "keyboard",
        "pointer",
        "seat",
        "clear",
        "physical",
        "role",
    ] {
        let mut f = desktop();
        let h = Helper::open(&mut f.session);
        let id = h.id;
        let mut receiver = Receiver::new(&mut f);
        h.press(&mut f.session);
        assert_eq!(receiver.read(&mut f), [Edge::Key(1, RIGHT, Pressed)]);
        h.keyboard.key(11, RIGHT, 0);
        h.keyboard.key(12, 105, 1);
        h.conn.flush().unwrap();
        match cause {
            "lock" => {
                f.session.request_lock();
            }
            "reload" => f
                .session
                .install_keyboard(profile("Right").prepare().unwrap()),
            "rename" => {
                let top = f.client.toplevel.as_ref().unwrap();
                top.set_app_id("Other".into());
                top.set_app_id("Right".into());
                f.dispatch();
            }
            "disconnect" => drop(h),
            "keyboard" => {
                h.keyboard.destroy();
                h.conn.flush().unwrap();
            }
            "pointer" => {
                h.pointer.destroy();
                h.conn.flush().unwrap();
            }
            "seat" => f.session.state.cancel_input(),
            "clear" => f.session.state.withdraw_window_focus(),
            "physical" => edge(&mut f.session, None, 30, true),
            "role" => f.client.toplevel.as_ref().unwrap().destroy(),
            _ => unreachable!(),
        }
        f.conn.flush().unwrap();
        f.session.server.dispatch(&mut f.session.state).unwrap();
        f.session.state.dispatch_assistance(true);
        assert!(!f.session.assistance_current(id), "{cause}");
        f.session.end_assistance(id);
        let events = receiver.read(&mut f);
        let keys: Vec<_> = events
            .into_iter()
            .filter(|e| matches!(e, Edge::Key(..)))
            .collect();
        let mut expected = vec![Edge::Key(1, RIGHT, Released)];
        if cause == "physical" {
            expected.push(Edge::Key(1, 30, Pressed));
        }
        assert_eq!(keys, expected, "{cause}");
    }
}

#[test]
fn the_child_pidfd_wins_over_an_open_socket_and_queued_input() {
    let mut f = desktop();
    let mut child = Command::new("cat")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let pidfd = pidfd_open(Pid::from_child(&child), PidfdFlags::empty()).unwrap();
    let h = Helper::connect(&mut f.session, pidfd, true);
    let mut receiver = Receiver::new(&mut f);
    h.press(&mut f.session);
    h.keyboard.key(12, RIGHT, 0);
    h.keyboard.key(13, 105, 1);
    h.conn.flush().unwrap();
    assert!(child.wait().unwrap().success());
    f.session.state.dispatch_assistance(true);
    assert!(!f.session.assistance_current(h.id));
    assert_eq!(
        receiver.read(&mut f),
        [Edge::Key(1, RIGHT, Pressed), Edge::Key(1, RIGHT, Released)]
    );
}

#[test]
fn forbidden_commands_invalid_keymap_and_unbounded_frames_end_the_grant() {
    for case in [
        "no-map",
        "foreign",
        "registry",
        "other-sealed",
        "text",
        "super",
        "escape",
        "modifiers",
        "button",
        "absolute",
        "motion",
        "batch",
        "release",
    ] {
        let mut f = desktop();
        let h = Helper::connect(
            &mut f.session,
            pidfd_open(getpid(), PidfdFlags::empty()).unwrap(),
            !matches!(case, "no-map" | "foreign" | "other-sealed"),
        );
        let mut receiver = Receiver::new(&mut f);
        match case {
            "no-map" => h.keyboard.key(1, RIGHT, 1),
            "foreign" => {
                let file = tempfile::tempfile().unwrap();
                file.set_len(h.map_size.into()).unwrap();
                h.keyboard.keymap(1, file.as_fd(), h.map_size);
            }
            "other-sealed" => {
                let file = smithay::utils::SealedFile::with_content(c"other", c"data").unwrap();
                h.keyboard.keymap(1, file.as_fd(), h.map_size);
            }
            "registry" => {
                let queue = h.conn.new_event_queue::<Devices>();
                for _ in 0..40 {
                    h.conn.display().get_registry(&queue.handle(), ());
                }
                h.keyboard.key(1, RIGHT, 1);
            }
            "text" => h.keyboard.key(1, 30, 1),
            "super" => h.keyboard.key(1, LOGO, 1),
            "escape" => h.keyboard.key(1, 1, 1),
            "modifiers" => h.keyboard.modifiers(1, 0, 0, 0),
            "button" => h.pointer.button(2, 0x110, wl_pointer::ButtonState::Pressed),
            "absolute" => h.pointer.motion_absolute(2, 1, 1, 0, 0),
            "motion" => h.pointer.motion(2, 65., 0.),
            "batch" => {
                for n in 0..33 {
                    h.keyboard.key(n, RIGHT, 1 - n % 2);
                }
            }
            "release" => h.keyboard.key(2, RIGHT, 0),
            _ => unreachable!(),
        }
        h.send(&mut f.session);
        assert!(!f.session.assistance_current(h.id), "{case}");
        assert_eq!(receiver.read(&mut f), [], "{case}");
        assert_eq!(f.session.take_desktop_request(), None, "{case}");
    }
}

#[test]
fn excessive_recipient_bindings_cannot_amplify_a_device_frame() {
    for pointer in [false, true] {
        let mut f = desktop();
        let h = Helper::open(&mut f.session);
        let mut receiver = Receiver::new(&mut f);
        let seat = f.client.seat.as_ref().unwrap();
        for i in 2..=17 {
            if pointer {
                seat.get_pointer(&receiver.0.handle(), ());
            } else {
                seat.get_keyboard(&receiver.0.handle(), i);
            }
        }
        receiver.read(&mut f);
        if pointer {
            h.pointer.axis(9, wl_pointer::Axis::VerticalScroll, 1.);
            h.pointer.frame();
        } else {
            h.keyboard.key(9, RIGHT, 1);
        }
        h.send(&mut f.session);
        assert_eq!(receiver.read(&mut f), []);
        assert!(!f.session.assistance_current(h.id));
    }
}

#[test]
fn pointer_frames_must_stay_on_the_same_owner_not_another_tile_of_that_connection() {
    let mut f = desktop();
    assert_eq!(
        f.session.state.pointer.current_focus(),
        f.session.state.keyboard.current_focus()
    );
    let h = Helper::open(&mut f.session);
    let mut receiver = Receiver::new(&mut f);
    let start = f.session.state.pointer.current_location();
    h.pointer.motion(7, 1.5, 0.5);
    h.send(&mut f.session);
    assert!(receiver.read(&mut f).is_empty());
    h.pointer.frame();
    h.pointer.axis_source(wl_pointer::AxisSource::Wheel);
    h.pointer
        .axis_discrete(8, wl_pointer::Axis::VerticalScroll, 15., 1);
    h.pointer.frame();
    h.send(&mut f.session);
    assert_eq!(receiver.read(&mut f), [Edge::Motion, Edge::Scroll(15.)]);
    let end = f.session.state.pointer.current_location();
    assert_eq!((end.x - start.x, end.y - start.y), (1.5, 0.5));
    h.pointer.motion(9, -48., 0.);
    h.pointer.frame();
    h.send(&mut f.session);
    assert_eq!(f.session.state.pointer.current_location(), end);
    assert!(receiver.read(&mut f).is_empty());
    assert!(!f.session.assistance_current(h.id));
}
