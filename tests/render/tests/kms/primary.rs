//! The installed guest compares CRCs on the two actual VKMS CRTCs. The
//! client can wait for that observation but cannot complete a flip itself.

use std::env;
use std::fs::{self, File};
use std::path::Path;

use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_pointer_constraints_v1::Lifetime;
use wayland_protocols::wp::presentation_time::client::wp_presentation_feedback::Kind;
use yambaru_wayland::DirectReason;

use super::host::Presented;
use super::{Client, Event, Host, Output, RED, View, Window, outputs};

const WHITE: [u8; 4] = [255; 4];
const BLACK: [u8; 4] = [0, 0, 0, 255];

fn checkpoint(name: &str) {
    File::create_new(Path::new(&env::var_os("XDG_RUNTIME_DIR").unwrap()).join(name)).unwrap();
    // The VM driver bounds each rendezvous and checks the test exit marker.
    assert_eq!(fs::read("/run/primary-observed").unwrap(), b"1\n");
}

fn presented(
    client: &mut Client,
    host: &Host,
    output: &Output,
    global: u32,
    expected: u32,
    direct: bool,
) -> Presented {
    let event = client.take(|e| {
        matches!(
            e,
            Event::Displayed { .. } | Event::Discarded(_) | Event::ImportFailed
        )
    });
    let Event::Displayed {
        id,
        time,
        sequence,
        flags,
        ..
    } = event
    else {
        panic!("expected a display receipt for {expected}, got {event:?}");
    };
    assert_eq!(id, expected);
    client.expect(Event::Output(id, global));
    client.expect(Event::Frame(id, time.as_millis() as u32));
    let receipt = host.presented(output.id, time, sequence);
    assert_eq!(receipt.sent.is_none(), direct, "commit {id}: {receipt:?}");
    assert_eq!(flags, if direct { Kind::ZeroCopy.bits() } else { 0 });
    client.sync();
    if direct {
        assert!(!client.events().contains(&Event::Release(id)));
        assert!(!client.events().contains(&Event::Immediate(id)));
    } else {
        client.expect(Event::Release(id));
    }
    receipt
}

fn fullscreen(socket: &Path, host: &Host) -> (Client, Output, u32, [u32; 2]) {
    let [first, _] = outputs(host);
    let mut client = Client::connect_app(socket, "primary", "plane-test");
    client.check_software_globals();
    let Event::Window(Window::EnteredOutput(global)) =
        client.take(|e| matches!(e, Event::Window(Window::EnteredOutput(_))))
    else {
        unreachable!()
    };
    let away = f64::from(first.width) + 96.;
    host.point(away);
    client.window.fullscreen(Some(global)).unwrap();
    client.take(|e| matches!(e, Event::Window(Window::Configure { width, height, .. }) if width == first.width && height == first.height));
    client.sync();
    assert!(client.window.fullscreen_configured());
    assert!(client.window.ack_configure());
    let size = [first.width as u32, first.height as u32];
    // Confirm a full-size owner first. A fullscreen configure alone is
    // never enough evidence for the primary, even on the right output.
    let initial = client.shm_plane(9, size, RED);
    client.commit(&initial, 9);
    presented(&mut client, host, &first, global, 9, false);
    let white = client.shm_plane(10, size, WHITE);
    white.mark_corners();
    client.commit(&white, 10);
    assert_eq!(
        presented(&mut client, host, &first, global, 10, false).reason,
        Some(DirectReason::NoBuffer)
    );
    (client, first, global, size)
}

fn expect_black(host: &Host, output: &Output) {
    let pixels = host.capture(output);
    assert!(
        pixels
            .as_chunks::<4>()
            .0
            .iter()
            .all(|pixel| *pixel == BLACK),
        "expected opaque black on the entire output"
    );
}

pub(super) fn exercise(socket: &Path, host: &Host) {
    let (mut client, first, global, size) = fullscreen(socket, host);
    let away = f64::from(first.width) + 96.;
    checkpoint("white-composed");

    // An explicit producer dependency must protect both the fallback copy
    // and the original scanout plane, even with an idle compositor.
    let delayed = client.plane(11, size, RED);
    let signal = delayed.commit_explicit(&mut client, 11);
    checkpoint("before-acquire");
    client.sync();
    assert!(!client.events().iter().any(|e| matches!(
        e,
        Event::Displayed { id: 11, .. }
            | Event::Frame(11, _)
            | Event::Immediate(11)
            | Event::Release(11)
    )));
    delayed.image.paint(WHITE);
    delayed.image.mark_corners();
    signal();
    presented(&mut client, host, &first, global, 11, true);
    checkpoint("white-primary");

    let black = client.plane(12, size, BLACK);
    host.hold_primary(&first);
    black.commit(&mut client, 12);
    let pending = host.observe_primary(&first, || {
        client.drain_available();
        assert!(
            client
                .events()
                .iter()
                .all(|e| matches!(e, Event::Window(_)))
        );
    });
    assert_eq!(
        presented(&mut client, host, &first, global, 12, true).target,
        pending
    );
    client.expect(Event::Release(11));
    client.expect(Event::Immediate(11));
    checkpoint("black-primary");
    // A one-shot export must first arrange a confirmed composited return,
    // without another commit from this client.
    expect_black(host, &first);
    client.expect(Event::Release(12));
    checkpoint("black-composed");

    let bright = client.plane(21, size, WHITE);
    bright.image.mark_corners();
    bright.commit(&mut client, 21);
    presented(&mut client, host, &first, global, 21, true);
    let pixels = host.capture(&first);
    let pixel = &pixels.as_chunks::<4>().0[first.width as usize * 100 + 88];
    assert!(pixel[..3].iter().all(|value| (244..=245).contains(value)) && pixel[3] == 255);
    client.expect(Event::Release(21));
    checkpoint("white-captured");

    // A valid suballocation is usable for composition. A zero-origin
    // plane would expose its blank prefix instead of the marked corners.
    let shifted = client.linear(24, size, 4096);
    shifted.image.paint(WHITE);
    shifted.image.mark_corners();
    shifted.commit(&mut client, 24);
    assert_eq!(
        presented(&mut client, host, &first, global, 24, false).reason,
        Some(DirectReason::Layout)
    );
    checkpoint("offset-composed");

    let frame = client.plane(13, size, WHITE);
    frame.commit(&mut client, 13);
    presented(&mut client, host, &first, global, 13, true);
    host.point(96.);
    client.expect(Event::Release(13));
    let fallback = |client: &mut Client, id, dimensions, reason| {
        let frame = client.plane(id, dimensions, WHITE);
        frame.commit(client, id);
        let receipt = presented(client, host, &first, global, id, false);
        assert_eq!(receipt.reason, Some(reason));
        receipt.sent.unwrap()
    };
    fallback(&mut client, 14, size, DirectReason::Cursor);
    host.zoom(true);
    // A locked pointer hides the cursor. Even without that compositing
    // requirement the fullscreen image still needs the display transform.
    let lock = client
        .window
        .lock_pointer_with(Lifetime::Oneshot, None)
        .unwrap();
    client.sync();
    client.expect(Event::Window(Window::Locked(true)));
    // At 2× around (96, 96), the scanout sample at (88, 100) must
    // read (92, 98). An unzoomed copy sees black; SDR resolve dims white.
    let zoomed = client.plane(27, size, BLACK);
    zoomed.image.mark([92, 98], WHITE);
    zoomed.commit(&mut client, 27);
    let receipt = presented(&mut client, host, &first, global, 27, false);
    assert_eq!(receipt.reason, Some(DirectReason::Geometry));
    assert_eq!(receipt.sent, Some(WHITE));
    lock.destroy();
    client.sync();
    host.zoom(false);
    host.point(away);
    host.counter(true);
    fallback(&mut client, 22, size, DirectReason::Layers);
    host.counter(false);
    fallback(
        &mut client,
        19,
        [size[0] - 16, size[1]],
        DirectReason::Geometry,
    );
    host.configure(true, false, 3000);
    let [b, g, r, a] = fallback(&mut client, 15, size, DirectReason::Color);
    assert!(b < g && g < r && a == 255);
    host.configure(true, false, 6500);
    let private = client.plane(16, size, WHITE);
    private.image.mark_corners();
    private.commit(&mut client, 16);
    presented(&mut client, host, &first, global, 16, true);
    checkpoint("neutral-primary");
    // The rule alone must vacate the active plane, without another commit
    // or an export request that would force the change on its own.
    host.configure(true, true, 6500);
    client.expect(Event::Release(16));
    let [protected, _] = outputs(host);
    assert!(!protected.direct);
    assert_eq!(protected.reason, Some(DirectReason::Private));
    checkpoint("private-composed");
    expect_black(host, &first);

    // A newly public commit can qualify again. Changing only its live
    // identity to a protected one must replace the plane before export.
    client.set_app_id("public-test");
    let renamed = client.plane(25, size, WHITE);
    renamed.image.mark_corners();
    renamed.commit(&mut client, 25);
    presented(&mut client, host, &first, global, 25, true);
    client.set_app_id("plane-test");
    client.sync();
    client.expect(Event::Release(25));
    let [protected, _] = outputs(host);
    assert!(!protected.direct);
    assert_eq!(protected.reason, Some(DirectReason::Private));
    checkpoint("renamed-composed");
    expect_black(host, &first);
    host.configure(true, false, 6500);

    let reenabled = client.plane(17, size, WHITE);
    reenabled.image.mark_corners();
    reenabled.commit(&mut client, 17);
    presented(&mut client, host, &first, global, 17, true);
    host.configure(false, false, 6500);
    client.expect(Event::Release(17));
    checkpoint("disabled-composed");
    host.configure(true, false, 6500);
    // Reconfigure with an accepted direct flip outstanding. No subsequent
    // client commit or capture may be needed to vacate that plane.
    let switching = client.plane(26, size, WHITE);
    switching.image.mark_corners();
    host.hold_primary(&first);
    switching.commit(&mut client, 26);
    host.retune_pending(&first, |time, msc| {
        let displayed = client.take(|e| matches!(e, Event::Displayed { .. } | Event::Discarded(_)));
        assert!(
            matches!(displayed, Event::Displayed { id: 26, time: stamp, sequence, flags, .. }
        if (stamp, sequence, flags) == (time, msc, Kind::ZeroCopy.bits()))
        );
        client.expect(Event::Output(26, global));
        client.expect(Event::Frame(26, time.as_millis() as u32));
        client.drain_available();
        assert!(!client.events().contains(&Event::Release(26)));
    });
    client.expect(Event::Release(26));
    checkpoint("signal-composed");
    println!("VKMS signal: pending primary retired before verified SDR fallback");
    let protected = client.plane(20, size, WHITE);
    protected.commit(&mut client, 20);
    presented(&mut client, host, &first, global, 20, true);
    host.lock();
    client.expect(Event::Release(20));
    checkpoint("primary-covered");
    assert_no_late_events(&mut client);
    client.close();
    println!(
        "VKMS primary: acquire, replacement, capture, cursor, fit, color, privacy, disable and \
         lock verified"
    );
}

fn assert_no_late_events(client: &mut Client) {
    client.sync();
    assert!(
        client
            .events()
            .iter()
            .all(|e| matches!(e, Event::Window(_)))
    );
}

pub(super) fn unplug(socket: &Path, host: &Host) {
    let (mut client, first, global, size) = fullscreen(socket, host);
    let [_, peer] = outputs(host);
    let final_plane = client.plane(18, size, BLACK);
    final_plane.commit(&mut client, 18);
    presented(&mut client, host, &first, global, 18, true);
    File::create_new(Path::new(&env::var_os("XDG_RUNTIME_DIR").unwrap()).join("primary-unplug"))
        .unwrap();
    client.expect(Event::Window(Window::GlobalRemoved(global)));
    client.expect(Event::Release(18));
    let [survivor] = outputs(host);
    assert_eq!(peer.id, survivor.id);
    assert_eq!(peer.connector, survivor.connector);
    assert_no_late_events(&mut client);
    client.close();
    let mut fresh = View::open(socket, "survivor");
    let buffer = fresh
        .client
        .shm_plane(23, [peer.width as u32, peer.height as u32], RED);
    fresh.client.commit(&buffer, 23);
    let receipt = presented(&mut fresh.client, host, &peer, fresh.global, 23, false);
    assert_eq!(receipt.target.output, peer.id);
    fresh.close();
    println!("VKMS primary: unplug released the active plane and preserved its peer");
}
