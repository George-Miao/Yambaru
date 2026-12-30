use std::io::Write;
use std::os::fd::AsFd;
use std::time::Duration;

use compio::runtime::Runtime;
use compio::time::timeout;
use wayland_client::Proxy;
use wayland_client::protocol::wl_shm;
use wayland_server::ListeningSocket;
use yambaru_render::Renderer;

use super::super::{Client, sync};
use super::{Session, TestInput, assert_green, attach, green_window, ready, sample, workspace};
use crate::session::tests::configure_window;

#[test]
#[ignore = "requires isolated Lavapipe"]
fn raw_export_excludes_only_provably_covered_windows() {
    let icd = std::env::var("VK_DRIVER_FILES").unwrap();
    assert!(icd.contains("lvp_icd") && !icd.contains(':'));
    Runtime::new().unwrap().block_on(async {
        timeout(Duration::from_secs(5), exercise()).await.unwrap();
    });
}

async fn exercise() {
    let dir = tempfile::tempdir().unwrap();
    let socket = ListeningSocket::bind_absolute(dir.path().join("coverage")).unwrap();
    let mut session = Session::create(socket, "seat0", || {}).unwrap();
    let renderer = Renderer::new(None).unwrap();
    assert!(renderer.device_name().contains("llvmpipe"));
    session.enable_gpu(renderer, None).unwrap();
    let head = session.state.output(0, (0, 0).into(), 1., (64, 64));
    session.add_gpu_output(0, head).unwrap();
    let green = green_window(&mut session);
    let (conn, mut queue, mut client, rear) = attach(&mut session, &green);
    let lower = client.toplevel.take().unwrap();
    let front = configure_window(&mut session, &conn, &mut queue, &mut client);
    let upper = client.toplevel.as_ref().unwrap();
    let mut red = tempfile::tempfile().unwrap();
    red.write_all(&[0, 0, 255, 255].repeat(64 * 64)).unwrap();
    let opaque = client.buffer(&queue.handle(), &red);

    // A client may claim its entire ARGB surface is opaque even when the
    // compositor actually blends a transparent buffer over the lower window.
    let mut globals = Client::default();
    let mut events = conn.new_event_queue();
    let qh = events.handle();
    conn.display().get_registry(&qh, ());
    sync(&mut session, &conn, &mut events, &mut globals);
    let clear = tempfile::tempfile().unwrap();
    clear.set_len(16384).unwrap();
    let pool = globals
        .shm
        .unwrap()
        .create_pool(clear.as_fd(), 16384, &qh, ());
    let transparent = pool.create_buffer(0, 64, 64, 256, wl_shm::Format::Argb8888, &qh, ());
    let region = globals.compositor.unwrap().create_region(&qh, ());
    region.add(0, 0, 64, 64);
    // Keep the default crosshair away from both color probes.
    session.input(TestInput::Motion(54., 54., 1));
    workspace::settle(&mut session).await;

    for (buffer, x, private, covered) in [
        (&opaque, 0, false, true),
        (&opaque, 1, false, false),
        (&transparent, 0, false, false),
        (&transparent, 0, true, true),
    ] {
        lower.set_app_id("Public".into());
        rear.commit();
        session.input(TestInput::Position {
            client: 1,
            surface: front.id().protocol_id(),
            x,
            y: 0,
        });
        upper.set_app_id(if private { "Vault" } else { "Reader" }.into());
        front.set_opaque_region((buffer == &transparent).then_some(&region));
        front.attach(Some(buffer), 0, 0);
        front.damage(0, 0, 64, 64);
        front.commit();
        conn.flush().unwrap();
        workspace::settle(&mut session).await;

        let permit = session.fixture_export(0).unwrap();
        ready(&mut session).await;
        let image = session.take_export().unwrap().unwrap();
        let center = sample(&image, 32, 32);
        if private {
            assert_eq!(center, [0, 0, 0, 255]);
        } else if buffer == &opaque {
            let [b, g, r, a] = center;
            assert!(r > 220 && b < 30 && g < 30 && a == 255, "{center:?}");
        } else {
            assert_green(center);
        }
        if !covered {
            assert_green(sample(&image, 0, 32));
        }
        assert!(permit.current(&session));
        if private {
            lower.destroy();
        } else {
            lower.set_app_id("Vault".into());
        }
        conn.flush().unwrap();
        session.dispatch().unwrap();
        assert_eq!(
            permit.current(&session),
            covered,
            "x={x}, private={private}, center={center:?}"
        );
    }
    session.drain().await.unwrap();
}
