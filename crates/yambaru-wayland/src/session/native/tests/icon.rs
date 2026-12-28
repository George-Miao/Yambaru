use std::io::Write;
use std::os::fd::AsFd;

use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_data_device, wl_data_device_manager, wl_pointer, wl_registry,
    wl_seat, wl_shm, wl_shm_pool, wl_subcompositor, wl_subsurface, wl_surface,
};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};

use super::{Fixture, TestInput};

#[derive(Default)]
struct Client {
    compositor: Option<wl_compositor::WlCompositor>,
    subsurfaces: Option<wl_subcompositor::WlSubcompositor>,
    shm: Option<wl_shm::WlShm>,
    seat: Option<wl_seat::WlSeat>,
    manager: Option<wl_data_device_manager::WlDataDeviceManager>,
    press: Option<u32>,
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
                "wl_seat" => state.seat = Some(registry.bind(name, 1, qh, ())),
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
        if let wl_pointer::Event::Button { serial, .. } = event {
            state.press = Some(serial);
        }
    }
}

delegate_noop!(Client: ignore wl_buffer::WlBuffer);
delegate_noop!(Client: ignore wl_compositor::WlCompositor);
delegate_noop!(Client: ignore wl_data_device::WlDataDevice);
delegate_noop!(Client: ignore wl_data_device_manager::WlDataDeviceManager);
delegate_noop!(Client: ignore wl_seat::WlSeat);
delegate_noop!(Client: ignore wl_shm::WlShm);
delegate_noop!(Client: ignore wl_shm_pool::WlShmPool);
delegate_noop!(Client: ignore wl_subcompositor::WlSubcompositor);
delegate_noop!(Client: ignore wl_subsurface::WlSubsurface);
delegate_noop!(Client: ignore wl_surface::WlSurface);

#[test]
fn drag_icon_is_painted_at_its_offset_but_never_receives_pointer_focus() {
    let mut f = Fixture::new();
    let mut queue = f.conn.new_event_queue::<Client>();
    let mut client = Client::default();
    let qh = queue.handle();
    f.conn.display().get_registry(&qh, ());
    f.dispatch();
    queue.prepare_read().unwrap().read().unwrap();
    queue.dispatch_pending(&mut client).unwrap();
    let seat = client.seat.as_ref().unwrap();
    seat.get_pointer(&qh, ());
    let device = client
        .manager
        .as_ref()
        .unwrap()
        .get_data_device(seat, &qh, ());
    f.dispatch();
    f.session.input(TestInput::Button(0x110, true, 2));
    f.dispatch();
    queue.prepare_read().unwrap().read().unwrap();
    queue.dispatch_pending(&mut client).unwrap();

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
    assert!(f.session.state.flipped(1, 1, 1));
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
    assert!(f.session.state.flipped(1, 2, 2));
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
    assert!(f.session.state.flipped(1, 3, 3));
    assert_eq!(f.done(), [3]);

    f.session.input(TestInput::CancelButton(0x110, 3));
    f.submit(1, 4);
    assert_eq!(f.slot.0[edge..edge + 4], background);
}
