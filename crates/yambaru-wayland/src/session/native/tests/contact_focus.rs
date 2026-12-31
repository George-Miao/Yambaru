use wayland_client::protocol::{wl_compositor, wl_registry, wl_seat, wl_surface, wl_touch};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::xdg::shell::client::{xdg_popup, xdg_positioner, xdg_wm_base};
use yambaru_core::layout::Mode;

use super::{Event, Fixture, HEAD, TestInput, density, ms};
use crate::native::Touch;
use crate::session::tests::attach_window;

fn fixture() -> Fixture {
    let mut f = Fixture::new();
    f.session.state.touch_capability(true);
    f.client
        .seat
        .as_ref()
        .unwrap()
        .get_keyboard(&f.queue.handle(), ());
    // The next 64px window opens at the left edge. Each has an exposed side.
    f.session.input(TestInput::Position {
        client: 1,
        surface: f.surface.id().protocol_id(),
        x: 48,
        y: 0,
    });
    f
}

fn sync(f: &mut Fixture) {
    f.done();
    f.queue.dispatch_pending(&mut f.client).unwrap();
}

fn present(f: &mut Fixture, frame: u32) {
    f.dispatch();
    f.submit(1, frame.into());
    assert!(f.session.state.flipped(1, frame.into(), ms(frame)));
    sync(f);
}

fn send(f: &mut Fixture, phase: Touch) {
    for phase in [phase, Touch::Frame] {
        f.session
            .state
            .native_event(Event::Touch { device: 1, phase });
    }
    sync(f);
}

fn down(slot: u32, x: f64, time: u32) -> Touch {
    Touch::Down {
        slot,
        position: (x, 0.5),
        time,
    }
}

#[test]
fn first_contact_keeps_keyboard_focus_without_a_touch_binding() {
    let mut f = fixture();
    let file = tempfile::tempfile().unwrap();
    file.set_len(16384).unwrap();
    let left = attach_window(&mut f.session, &file, &f.conn, &mut f.queue, &mut f.client);
    present(&mut f, 1);
    assert_eq!(f.client.focused.as_ref(), Some(&left));

    send(&mut f, down(0, 0.75, 1));
    assert_eq!(f.client.focused.as_ref(), Some(&f.surface));
    let edges = f.client.focus_edges;
    send(&mut f, down(1, 0.25, 2));
    send(&mut f, Touch::Up { slot: 0, time: 3 });
    send(&mut f, Touch::Up { slot: 1, time: 4 });
    assert_eq!(f.client.focus_edges, edges);

    send(&mut f, down(0, 0.25, 5));
    assert_eq!(f.client.focused.as_ref(), Some(&left));
}

#[test]
fn a_contact_before_scanout_recovers_still_starts_the_keyboard_sequence() {
    let mut f = density::panel(0);
    f.session.present_workspaces().unwrap();
    f.session.state.enter_scanout();
    f.session.state.touch_capability(true);
    f.client
        .seat
        .as_ref()
        .unwrap()
        .get_keyboard(&f.queue.handle(), ());
    let workspace = f
        .session
        .state
        .focused_target()
        .unwrap()
        .placement
        .workspace;
    f.session.workspace_layout(workspace, Mode::Master).unwrap();
    let file = tempfile::tempfile().unwrap();
    file.set_len(16384).unwrap();
    let right = attach_window(&mut f.session, &file, &f.conn, &mut f.queue, &mut f.client);
    f.session.state.update_workspaces().unwrap();
    f.session.present_workspaces().unwrap();
    sync(&mut f);
    assert_eq!(f.client.focused.as_ref(), Some(&right));

    f.session.state.withdraw_scanout(HEAD);
    send(&mut f, down(0, 0.25, 1));
    assert!(f.client.focused.is_none());
    f.session.present_workspaces().unwrap();
    sync(&mut f);
    assert_eq!(f.client.focused.as_ref(), Some(&right));

    // The second finger can hit the left window, but only the first
    // contact of a new sequence can transfer the keyboard there.
    let edges = f.client.focus_edges;
    send(&mut f, down(1, 0.25, 2));
    send(&mut f, Touch::Up { slot: 0, time: 3 });
    send(&mut f, Touch::Up { slot: 1, time: 4 });
    assert_eq!(f.client.focus_edges, edges);
    send(&mut f, down(0, 0.25, 5));
    assert_eq!(f.client.focused.as_ref(), Some(&f.surface));
}

#[derive(Default)]
struct Events {
    compositor: Option<wl_compositor::WlCompositor>,
    shell: Option<xdg_wm_base::XdgWmBase>,
    seat: Option<wl_seat::WlSeat>,
    downs: [Option<(wl_surface::WlSurface, u32)>; 2],
    moved: Option<usize>,
    dismissed: bool,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Events {
    fn event(
        events: &mut Self,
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
            match interface.as_str() {
                "wl_compositor" => events.compositor = Some(registry.bind(name, 4, qh, ())),
                "xdg_wm_base" => events.shell = Some(registry.bind(name, 1, qh, ())),
                "wl_seat" => events.seat = Some(registry.bind(name, 7, qh, ())),
                _ => {}
            }
        }
    }
}

delegate_noop!(Events: ignore wl_compositor::WlCompositor);
delegate_noop!(Events: ignore xdg_wm_base::XdgWmBase);
delegate_noop!(Events: ignore wl_seat::WlSeat);
delegate_noop!(Events: xdg_positioner::XdgPositioner);

impl Dispatch<wl_touch::WlTouch, usize> for Events {
    fn event(
        events: &mut Self,
        _: &wl_touch::WlTouch,
        event: wl_touch::Event,
        binding: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_touch::Event::Down {
                surface, serial, ..
            } => events.downs[*binding] = Some((surface, serial)),
            wl_touch::Event::Motion { .. } => events.moved = Some(*binding),
            wl_touch::Event::Frame | wl_touch::Event::Up { .. } => {}
            other => panic!("unexpected touch event {other:?}"),
        }
    }
}

impl Dispatch<xdg_popup::XdgPopup, ()> for Events {
    fn event(
        events: &mut Self,
        _: &xdg_popup::XdgPopup,
        event: xdg_popup::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_popup::Event::PopupDone = event {
            events.dismissed = true;
        }
    }
}

#[test]
fn touch_grab_serial_survives_until_the_last_receiving_binding_is_released() {
    for (survives, same_batch) in [(true, false), (false, false), (true, true), (false, true)] {
        let mut f = fixture();
        let mut queue = f.conn.new_event_queue();
        let qh = queue.handle();
        let client = f.queue.handle();
        let mut events = Events::default();
        f.conn.display().get_registry(&qh, ());
        sync(&mut f);
        queue.dispatch_pending(&mut events).unwrap();
        let seat = events.seat.take().unwrap();
        let first = seat.get_touch(&qh, 0);
        let second = seat.get_touch(&qh, 1);
        let compositor = events.compositor.take().unwrap();
        let shell = events.shell.take().unwrap();
        let root = compositor.create_surface(&client, ());
        let parent = shell.get_xdg_surface(&root, &client, ());
        parent.get_toplevel(&client, ());
        root.commit();
        sync(&mut f);
        let file = tempfile::tempfile().unwrap();
        file.set_len(16384).unwrap();
        f.client.attach_buffer(&client, &root, &file);
        present(&mut f, 1);
        send(&mut f, down(0, 0.25, 1));
        queue.dispatch_pending(&mut events).unwrap();
        let (target, serial) = events.downs[1].take().unwrap();
        assert_eq!(target, root);
        assert_eq!(events.downs[0].take(), Some((target, serial)));

        first.release();
        if !survives {
            second.release();
        }
        // In a single request batch there is no intervening frame, input
        // event or display round trip to retire the old binding.
        if !same_batch {
            sync(&mut f);
            send(
                &mut f,
                Touch::Motion {
                    slot: 0,
                    position: (0.3, 0.5),
                    time: 2,
                },
            );
            queue.dispatch_pending(&mut events).unwrap();
            assert_eq!(events.moved, survives.then_some(1));
        }

        let surface = compositor.create_surface(&client, ());
        let xdg = shell.get_xdg_surface(&surface, &client, ());
        let positioner = shell.create_positioner(&qh, ());
        positioner.set_size(64, 64);
        positioner.set_anchor_rect(0, 0, 64, 64);
        let popup = xdg.get_popup(Some(&parent), &positioner, &qh, ());
        positioner.destroy();
        popup.grab(&seat, serial);
        surface.commit();
        sync(&mut f);
        queue.dispatch_pending(&mut events).unwrap();
        if !survives {
            assert!(events.dismissed);
            assert_eq!(f.client.focused.as_ref(), Some(&root));
            continue;
        }
        assert!(!events.dismissed);
        assert_eq!(f.client.focused.as_ref(), Some(&surface));
        f.client.attach_buffer(&client, &surface, &file);
        present(&mut f, 2);
        send(&mut f, Touch::Up { slot: 0, time: 3 });
        send(&mut f, down(0, 0.25, 4));
        queue.dispatch_pending(&mut events).unwrap();
        assert_eq!(events.downs[1].take().unwrap().0, surface);
    }
}
