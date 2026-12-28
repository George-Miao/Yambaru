use std::path::Path;
use std::process::Command;

use wayland_client::protocol::wl_callback;
use wayland_client::protocol::wl_output::Transform;
use wayland_client::{Proxy, delegate_noop};
use yambaru::TestInput::Motion;
use yambaru_core::Subscription;
use yambaru_core::layout::Mode;
use yambaru_harness::{ClientEvent as Event, Surface, XdgClient};

use super::common::{Client, isolated};
use super::{RED, Server, head, pixel, server};

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn transform_without_reattach() {
    isolated(
        "transform::transform_without_reattach",
        |_, exe| Command::new(exe),
        |runtime| server::run(runtime, |server| exercise(runtime, server)),
    );
}

// The queue has exactly one object. Wait for its done event rather than a
// display sync, which can complete while the previous frame is still visible.
struct Frame;
delegate_noop!(Frame: ignore wl_callback::WlCallback);

fn commit_state(client: &XdgClient) {
    let mut queue = client.connection().new_event_queue::<Frame>();
    client.surface().frame(&queue.handle(), ());
    client.surface().commit();
    // A socket read can contain only events belonging to the app's queue.
    while queue.blocking_dispatch(&mut Frame).unwrap() == 0 {}
}

fn exercise(runtime: &Path, server: &Server) {
    let (_, other) = server.call(|s| head(s, 1));
    let mut app = Client::configured(runtime, "Rotated", 320, 480);
    assert!(app.client.surface().version() >= 3);
    assert!(app.client.ack_configure());
    let id = app.client.commit_acked(64, 32, RED).unwrap();
    app.expect(Event::Frame(id));
    let left = app.output();
    server.refresh(move |s| {
        let window = s
            .workspace_scene()
            .unwrap()
            .desktop()
            .windows()
            .next()
            .unwrap();
        s.workspace_layout(other, Mode::Master).unwrap();
        s.workspace_subscribe(other, "docs", Subscription::Saved)
            .unwrap();
        s.workspace_share(window, "docs").unwrap();
    });
    let right = app.output();
    assert_ne!(left, right);
    app.expect(Event::OutputScale(right, 2));
    // A: y=[160,320); 150% preview: y=[120,600) in physical pixels.
    // Keep the front-buffer probes clear of the software pointer below.
    let bar = server.call(|s| {
        let bar = pixel(s, 0, 120, 60);
        assert_ne!(bar, RED);
        assert_eq!(pixel(s, 0, 20, 200), RED);
        assert_eq!(pixel(s, 1, 480, 60), bar);
        assert_eq!(pixel(s, 1, 120, 360), RED);
        bar
    });
    server.input(Motion(160., 60., 1));
    app.sync();
    app.pending
        .retain(|event| matches!(event, Event::Released(_)));
    server.input(Motion(20., 240., 2));
    app.expect(Event::PointerEnter { x: 4., y: 16. });

    // Only the buffer metadata changes. The same pixels now represent a
    // 32×64 surface (x=[40,280) on A and x=[300,660) on B).
    app.client.surface().set_buffer_transform(Transform::_90);
    commit_state(&app.client);
    let rotated = || {
        server.call(move |s| {
            assert_eq!(pixel(s, 0, 120, 60), RED);
            assert_eq!(pixel(s, 0, 20, 200), bar);
            assert_eq!(pixel(s, 1, 480, 60), RED);
            assert_eq!(pixel(s, 1, 120, 360), bar);
        })
    };
    rotated();
    app.sync();
    app.pending
        .retain(|event| matches!(event, Event::Released(_)));
    server.input(Motion(160., 60., 3));
    app.expect(Event::PointerEnter { x: 16., y: 8. });
    server.input(Motion(20., 240., 4));
    app.expect(Event::PointerFocus(None));

    // The fit stays put, but the surface is 16×32 in client coordinates.
    app.client.surface().set_buffer_scale(2);
    commit_state(&app.client);
    rotated();
    server.input(Motion(160., 60., 5));
    app.expect(Event::PointerFocus(Some(Surface::Toplevel)));
    app.expect(Event::PointerEnter { x: 8., y: 4. });

    // A later damage-only commit uses the same transformed buffer and must
    // not introduce another release for the single attachment.
    app.client.surface().damage(0, 0, 16, 32);
    commit_state(&app.client);
    rotated();
    app.pending.extend(app.client.close().unwrap());
    let releases = app
        .pending
        .iter()
        .filter(|event| matches!(event, Event::Released(_)));
    assert!(releases.eq([&Event::Released(id)]), "{:?}", app.pending);
}
