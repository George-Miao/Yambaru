use std::io::Write;
use std::os::fd::AsFd;

use smithay::backend::input::{Axis, AxisSource};
use smithay::input::pointer::AxisFrame;
use wayland_client::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_data_device, wl_data_device_manager, wl_pointer,
    wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_subcompositor, wl_subsurface, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop};

use super::{Event, Fixture, TestInput, ms};

#[derive(Debug, PartialEq)]
enum Pointer {
    Delta(u32, f64),
    Stop(u32),
    Release(u32),
    Leave,
}

#[derive(Default)]
struct Client {
    compositor: Option<wl_compositor::WlCompositor>,
    subsurfaces: Option<wl_subcompositor::WlSubcompositor>,
    shm: Option<wl_shm::WlShm>,
    seat: Option<wl_seat::WlSeat>,
    manager: Option<wl_data_device_manager::WlDataDeviceManager>,
    press: Option<u32>,
    pointer: Vec<Pointer>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Client {
    fn event(
        state: &mut Self,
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
                "wl_compositor" => state.compositor = Some(registry.bind(name, 1, qh, ())),
                "wl_subcompositor" => state.subsurfaces = Some(registry.bind(name, 1, qh, ())),
                "wl_shm" => state.shm = Some(registry.bind(name, 1, qh, ())),
                "wl_seat" => state.seat = Some(registry.bind(name, 5, qh, ())),
                "wl_data_device_manager" => state.manager = Some(registry.bind(name, 1, qh, ())),
                _ => (),
            }
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for Client {
    fn event(
        state: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Button {
                serial,
                state: WEnum::Value(wl_pointer::ButtonState::Pressed),
                ..
            } => state.press = Some(serial),
            wl_pointer::Event::Button { time, .. } => state.pointer.push(Pointer::Release(time)),
            wl_pointer::Event::Axis { time, value, .. } => {
                state.pointer.push(Pointer::Delta(time, value))
            }
            wl_pointer::Event::AxisStop { time, .. } => state.pointer.push(Pointer::Stop(time)),
            wl_pointer::Event::Leave { .. } => state.pointer.push(Pointer::Leave),
            _ => {}
        }
    }
}

delegate_noop!(Client: ignore wl_buffer::WlBuffer);
delegate_noop!(Client: ignore wl_callback::WlCallback);
delegate_noop!(Client: ignore wl_compositor::WlCompositor);
delegate_noop!(Client: ignore wl_data_device::WlDataDevice);
delegate_noop!(Client: ignore wl_data_device_manager::WlDataDeviceManager);
delegate_noop!(Client: ignore wl_seat::WlSeat);
delegate_noop!(Client: ignore wl_shm::WlShm);
delegate_noop!(Client: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Client: ignore wl_subcompositor::WlSubcompositor);
delegate_noop!(Client: ignore wl_subsurface::WlSubsurface);
delegate_noop!(Client: ignore wl_surface::WlSurface);

impl Client {
    fn bind(f: &mut Fixture) -> (Self, EventQueue<Self>) {
        let mut queue = f.conn.new_event_queue();
        let mut client = Self::default();
        let qh = queue.handle();
        f.conn.display().get_registry(&qh, ());
        client.sync(f, &mut queue);
        client.seat.as_ref().unwrap().get_pointer(&qh, ());
        f.dispatch();
        (client, queue)
    }

    fn sync(&mut self, f: &mut Fixture, queue: &mut EventQueue<Self>) {
        f.conn.display().sync(&queue.handle(), ());
        f.dispatch();
        queue.prepare_read().unwrap().read().unwrap();
        queue.dispatch_pending(self).unwrap();
    }
}

#[test]
fn finger_scroll_follows_the_held_click_until_pointer_leave() {
    use Pointer::{Delta, Leave, Release, Stop};

    let mut f = Fixture::new();
    let (mut client, mut queue) = Client::bind(&mut f);
    let finger = |time, value| {
        let frame = AxisFrame::new(time).source(AxisSource::Finger);
        Event::Axis {
            device: 1,
            frame: if value == 0. {
                frame.stop(Axis::Vertical)
            } else {
                frame.value(Axis::Vertical, value)
            },
        }
    };
    f.session.input(TestInput::Button(0x110, true, 2));
    f.session.state.native_event(finger(3, 8.));
    // The surface is 64 pixels wide. The pointer crosses its edge, but
    // the implicit grab still owns the scroll until the button is up.
    f.session.input(TestInput::Motion(80., 20., 4));
    f.session.state.native_event(finger(5, 4.));
    f.session.state.native_event(finger(6, 0.));
    client.sync(&mut f, &mut queue);
    assert_eq!(client.pointer, [Delta(3, 8.), Delta(5, 4.), Stop(6)]);

    // A second stream is still active at release. Its physical tail
    // must not be grafted onto the same surface after re-entry.
    client.pointer.clear();
    f.session.state.native_event(finger(7, 2.));
    f.session.input(TestInput::Button(0x110, false, 8));
    f.session.input(TestInput::Motion(20., 20., 9));
    f.session.state.native_event(finger(10, 1.));
    f.session.state.native_event(finger(11, 0.));
    f.session.state.native_event(finger(12, 5.));
    f.session.state.native_event(finger(13, 0.));
    client.sync(&mut f, &mut queue);
    assert!(
        matches!(
            client.pointer.as_slice(),
            [
                Delta(7, 2.),
                Release(8),
                Stop(_),
                Leave,
                Delta(12, 5.),
                Stop(13)
            ]
        ),
        "{:?}",
        client.pointer
    );
}

#[test]
fn drag_icon_is_painted_at_its_offset_but_never_receives_pointer_focus() {
    let mut f = Fixture::new();
    let (mut client, mut queue) = Client::bind(&mut f);
    let qh = queue.handle();
    let seat = client.seat.as_ref().unwrap();
    let device = client
        .manager
        .as_ref()
        .unwrap()
        .get_data_device(seat, &qh, ());
    f.dispatch();
    f.session.input(TestInput::Button(0x110, true, 2));
    client.sync(&mut f, &mut queue);

    let compositor = client.compositor.unwrap();
    let icon = compositor.create_surface(&qh, ());
    device.start_drag(None, &f.surface, Some(&icon), client.press.unwrap());
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&[0x42; 256]).unwrap();
    let pool = client.shm.unwrap().create_pool(file.as_fd(), 256, &qh, ());
    let buffer = pool.create_buffer(0, 8, 8, 32, wl_shm::Format::Xrgb8888, &qh, ());
    icon.attach(Some(&buffer), 112, 8);
    icon.damage(0, 0, 8, 8);
    icon.frame(&f.frames.handle(), 1);
    icon.commit();
    f.dispatch();
    f.submit(1, 1);
    assert!(
        !f.slot
            .0
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[..3] == [0x42; 3])
    );

    // This commit races the prior flip. Visibility is a property of the
    // submitted elements, not the live tree at completion.
    icon.attach(Some(&buffer), -100, 0);
    icon.damage(0, 0, 8, 8);
    icon.frame(&f.frames.handle(), 2);
    icon.commit();
    f.dispatch();
    assert!(f.session.state.flipped(1, 1, ms(1)));
    assert_eq!(f.done(), []);
    let target = f
        .session
        .state
        .layer_at((32.0, 28.0).into())
        .unwrap()
        .surface
        .clone();
    f.submit(1, 2);
    let pixel = 28 * 400 + 32 * 4;
    assert_eq!(f.slot.0[pixel..pixel + 3], [0x42; 3]);
    assert_eq!(f.slot.0[pixel - 4..pixel - 1], [0; 3]);
    assert_eq!(f.done(), []);
    assert!(f.session.state.flipped(1, 2, ms(2)));
    assert_eq!(
        f.session
            .state
            .layer_at((32.0, 28.0).into())
            .unwrap()
            .surface,
        target
    );
    assert_eq!(f.done(), [1, 2]);
    // The root moves offscreen again, but the synchronized child crosses
    // the right edge by a pixel. Only the child's callback is eligible.
    let child = compositor.create_surface(&qh, ());
    let sub = client
        .subsurfaces
        .unwrap()
        .get_subsurface(&child, &icon, &qh, ());
    sub.set_position(-37, 0);
    child.attach(Some(&buffer), 0, 0);
    child.damage(0, 0, 8, 8);
    child.frame(&f.frames.handle(), 3);
    child.commit();
    icon.attach(Some(&buffer), 100, 0);
    icon.frame(&f.frames.handle(), 4);
    icon.commit();
    f.dispatch();
    let edge = 28 * 400 + 95 * 4;
    let background = f.slot.0.as_chunks::<4>().0[edge / 4];
    f.submit(1, 3);
    assert_eq!(f.slot.0[edge..edge + 3], [0x42; 3]);
    assert_eq!(f.slot.0[pixel..pixel + 3], [0; 3]);
    assert!(f.session.state.flipped(1, 3, ms(3)));
    assert_eq!(f.done(), [3]);

    f.session.input(TestInput::CancelButton(0x110, 3));
    f.submit(1, 4);
    assert_eq!(f.slot.0[edge..edge + 4], background);
}
