use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_subcompositor::WlSubcompositor;
use wayland_client::protocol::{wl_pointer, wl_region, wl_registry, wl_subsurface, wl_surface};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_confined_pointer_v1::{
    self, ZwpConfinedPointerV1,
};
use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_pointer_constraints_v1::{
    Lifetime, ZwpPointerConstraintsV1,
};
use yambaru::TestInput::{Button, Motion};
use yambaru_harness::Surface;

use super::{BTN_LEFT, Event, RED, reset, run, window};

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn child_move_unconfines_before_local_motion() {
    run(
        "constraints::child_move_unconfines_before_local_motion",
        |runtime, server| {
            let mut app = window(runtime, server, 0, "Parent", RED);
            let connection = app.client.connection();
            let mut queue = connection.new_event_queue::<Wire>();
            let qh = queue.handle();
            connection.display().get_registry(&qh, ());
            app.sync();
            let mut wire = Wire::default();
            queue.dispatch_pending(&mut wire).unwrap();
            // Observe both protocols on one queue so dispatch order cannot
            // conceal a motion delivered before unconfined.
            let pointer = app.client.seat().unwrap().get_pointer(&qh, ());
            let compositor = wire.compositor.take().unwrap();
            let child = compositor.create_surface(&qh, Surface::ChildA);
            let role = wire.subcompositor.as_ref().unwrap().get_subsurface(
                &child,
                app.client.surface(),
                &qh,
                (),
            );
            role.set_position(60, 80);
            let buffer = app.client.shm_buffer(80, 80).unwrap();
            child.attach(Some(&buffer), 0, 0);
            child.damage(0, 0, 80, 80);
            child.commit();
            app.client.request_frame().unwrap();
            app.expect(Event::Frame(0));
            server.input(Motion(80., 100., 1));
            app.expect(Event::PointerFocus(Some(Surface::ChildA)));
            app.expect(Event::PointerEnter { x: 20., y: 20. });
            reset(&mut app);
            queue.dispatch_pending(&mut wire).unwrap();
            wire.events.clear();

            let region = compositor.create_region(&qh, ());
            region.add(0, 0, 40, 40);
            wire.constraints.as_ref().unwrap().confine_pointer(
                &child,
                &pointer,
                Some(&region),
                Lifetime::Oneshot,
                &qh,
                (),
            );
            region.destroy();
            app.sync();
            queue.dispatch_pending(&mut wire).unwrap();
            assert_eq!(wire.events, [Notice::Confined]);

            // Only the parent commit moves the child. The stationary pointer
            // stays over its buffer, but crosses the region's right edge.
            role.set_position(24, 80);
            app.client.request_frame().unwrap();
            app.expect(Event::Frame(0));
            app.sync();
            queue.dispatch_pending(&mut wire).unwrap();
            assert_eq!(
                wire.events,
                [
                    Notice::Confined,
                    Notice::Unconfined,
                    Notice::Motion(56., 20.)
                ]
            );
            assert!(!app.pending.contains(&Event::PointerFocus(None)));

            // At this 4/3 fit the child's exact top edge inverses to a
            // slightly negative local coordinate. It must be row zero for
            // both hit testing and the next confined movement.
            role.set_position(24, 1);
            app.present(240, 330);
            server.input(Motion(480., 240., 2));
            reset(&mut app);
            server.input(Motion(80., 20. + 4. / 3., 3));
            app.expect(Event::PointerFocus(Some(Surface::ChildA)));
            app.expect(Event::PointerEnter { x: 36., y: 0. });
            queue.dispatch_pending(&mut wire).unwrap();
            wire.events.clear();
            wire.constraints.as_ref().unwrap().confine_pointer(
                &child,
                &pointer,
                None,
                Lifetime::Oneshot,
                &qh,
                (),
            );
            app.sync();
            queue.dispatch_pending(&mut wire).unwrap();
            assert_eq!(wire.events, [Notice::Confined]);
            server.input(Motion(80., 36., 4));
            app.sync();
            queue.dispatch_pending(&mut wire).unwrap();
            assert_eq!(wire.events, [Notice::Confined, Notice::Motion(36., 11.)]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn popup_over_grabbed_parent_respects_pointer_lock() {
    run(
        "constraints::popup_over_grabbed_parent_respects_pointer_lock",
        |runtime, server| {
            let mut app = window(runtime, server, 0, "Parent", RED);
            server.input(Motion(80., 80., 1));
            app.expect(Event::PointerFocus(Some(Surface::Toplevel)));
            reset(&mut app);
            app.client.lock_pointer().unwrap();
            app.expect(Event::Locked(true));
            server.input(Button(BTN_LEFT, true, 2));
            app.left_button(true, 2);

            // The popup maps independently. The implicit grab still routes
            // pointer motion to the parent until the button is released.
            let (_, _, popup) = app.client.show_children().unwrap();
            app.expect(Event::Frame(popup));
            app.sync();
            assert!(!app.pending.contains(&Event::PointerFocus(None)));
            server.input(Button(BTN_LEFT, false, 3));
            app.left_button(false, 3);
            app.expect(Event::PointerFocus(Some(Surface::Popup)));
            assert_eq!(
                app.take("unlock or absolute motion", |e| matches!(
                    e,
                    Event::Locked(false) | Event::Motion { .. }
                )),
                Event::Locked(false)
            );
        },
    );
}

#[derive(Debug, PartialEq)]
enum Notice {
    Confined,
    Unconfined,
    Motion(f64, f64),
}

#[derive(Default)]
struct Wire {
    compositor: Option<WlCompositor>,
    subcompositor: Option<WlSubcompositor>,
    constraints: Option<ZwpPointerConstraintsV1>,
    events: Vec<Notice>,
}

delegate_noop!(Wire: WlCompositor);
delegate_noop!(Wire: WlSubcompositor);
delegate_noop!(Wire: wl_subsurface::WlSubsurface);
delegate_noop!(Wire: wl_region::WlRegion);
delegate_noop!(Wire: ZwpPointerConstraintsV1);

impl Dispatch<wl_registry::WlRegistry, ()> for Wire {
    fn event(
        wire: &mut Self,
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
                "wl_compositor" => wire.compositor = Some(registry.bind(name, 1, qh, ())),
                "wl_subcompositor" => wire.subcompositor = Some(registry.bind(name, 1, qh, ())),
                "zwp_pointer_constraints_v1" => {
                    wire.constraints = Some(registry.bind(name, 1, qh, ()))
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_surface::WlSurface, Surface> for Wire {
    fn event(
        _: &mut Self,
        _: &wl_surface::WlSurface,
        _: wl_surface::Event,
        _: &Surface,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for Wire {
    fn event(
        wire: &mut Self,
        _: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_pointer::Event::Motion {
            surface_x,
            surface_y,
            ..
        } = event
        {
            wire.events.push(Notice::Motion(surface_x, surface_y));
        }
    }
}

impl Dispatch<ZwpConfinedPointerV1, ()> for Wire {
    fn event(
        wire: &mut Self,
        _: &ZwpConfinedPointerV1,
        event: zwp_confined_pointer_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        wire.events.push(match event {
            zwp_confined_pointer_v1::Event::Confined => Notice::Confined,
            zwp_confined_pointer_v1::Event::Unconfined => Notice::Unconfined,
            _ => return,
        });
    }
}
