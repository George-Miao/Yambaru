//! The installed guest compares CRCs on the two actual VKMS CRTCs. The
//! client can wait for that observation but cannot complete a flip itself.

use std::fs::File;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::Path;
use std::{env, fs};

use rustix::fs::{fstat, major, minor};
use wayland_protocols::wp::pointer_constraints::zv1::client::zwp_pointer_constraints_v1::Lifetime;
use wayland_protocols::wp::presentation_time::client::wp_presentation_feedback::Kind;
use wayland_protocols::wp::tearing_control::v1::client::wp_tearing_control_v1::PresentationHint;
use yambaru_kms::{RenderFile, RenderNode};
use yambaru_wayland::DirectReason;

use super::host::Presented;
use super::{Client, Event, Flip, Host, Output, RED, View, Window, checkpoint, outputs};

const WHITE: [u8; 4] = [255; 4];
const BLACK: [u8; 4] = [0, 0, 0, 255];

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

fn configure(socket: &Path, host: &Host, first: &Output) -> (Client, u32, [u32; 2]) {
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
    (client, global, [first.width as u32, first.height as u32])
}

pub(super) fn lease_desktop(socket: &Path, host: &Host, desktop: &Output) -> (View, Flip) {
    let (client, global, size) = configure(socket, host, desktop);
    let mut view = View {
        buffer: client.shm_plane(1, size, RED),
        client,
        global,
    };
    let first = view.commit(host, desktop, 1, RED);
    (view, first)
}

fn fullscreen(socket: &Path, host: &Host) -> (Client, Output, u32, [u32; 2]) {
    let [first, _] = outputs(host);
    let (mut client, global, size) = configure(socket, host, &first);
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

fn pending_flip(client: &mut Client) {
    client.drain_available();
    assert!(
        client
            .events()
            .iter()
            .all(|e| matches!(e, Event::Window(_)))
    );
}

fn calibration(client: &mut Client, host: &Host, first: &Output, global: u32, size: [u32; 2]) {
    let gray = [128, 128, 128, 255];
    let reference = client.shm_plane(28, size, gray);
    client.commit(&reference, 28);
    let neutral = presented(client, host, first, global, 28, false)
        .sent
        .unwrap();
    assert!(neutral[..3].iter().all(|v| v.abs_diff(128) <= 1));
    checkpoint("gray-composed");

    let plane = client.plane(29, size, gray);
    plane.commit(client, 29);
    assert!(!presented(client, host, first, global, 29, true).allow_tearing);
    checkpoint("gray-primary");

    // No new attach or export. Pause after each replacement submission,
    // before dispatching its flip, to check ownership of the old plane.
    let calibrated = host.calibrate(first, true, || pending_flip(client));
    assert_eq!(calibrated.reason, Some(DirectReason::Color));
    let [b, g, r, a] = calibrated.sent.unwrap();
    // Linear device curves expose sRGB code 128 as 0.216 of SDR white.
    assert!([b, g, r].into_iter().all(|v| v.abs_diff(55) <= 1));
    assert_eq!(a, 255);
    client.expect(Event::Release(29));
    checkpoint("gray-calibrated");

    let restored = host.calibrate(first, false, || pending_flip(client));
    assert_ne!(restored.reason, Some(DirectReason::Color));
    assert_eq!(restored.sent, Some(neutral));
    checkpoint("gray-restored");

    // Reattach the same released buffer without touching its contents.
    plane.commit(client, 30);
    presented(client, host, first, global, 30, true);
    assert!(!client.events().contains(&Event::Release(29)));
    checkpoint("gray-eligible");

    // A simultaneous still forces a handoff of the confirmed plane. Inspect
    // that first real flip, not a later repaint from the deferred workspace.
    let (replacement, pixels) = host.calibrate_and_capture(first, || pending_flip(client));
    assert_eq!(replacement.reason, Some(DirectReason::Capture));
    assert_eq!(replacement.sent, calibrated.sent);
    client.expect(Event::Release(29));
    // Capture reserves 10% headroom: encode 0.216 / 1.1 as sRGB, without ICC.
    let [b, g, r, a] = pixels.as_chunks::<4>().0[first.width as usize * 100 + 88];
    assert!([b, g, r].into_iter().all(|v| (122..=123).contains(&v)));
    assert_eq!(a, 255);
    checkpoint("gray-handoff");

    let restored = host.calibrate(first, false, || pending_flip(client));
    assert_eq!(restored.sent, Some(neutral));
    plane.commit(client, 31);
    presented(client, host, first, global, 31, true);

    let frame = client.plane(13, size, WHITE);
    frame.commit(client, 13);
    presented(client, host, first, global, 13, true);
    client.expect(Event::Release(29));
    host.point(96.);
    client.expect(Event::Release(13));
}

// Only the guest resolves the udev alias. VGEM supplies the sync_file, not
// a Vulkan device; the compositor uses the pinned Lavapipe renderer.
fn producer(output: &Output) -> RenderFile {
    let alias = env::var_os("YAMBARU_RENDER_VGEM").expect("guest VGEM render node");
    let metadata = fs::metadata(&alias).unwrap();
    assert!(metadata.file_type().is_char_device());
    let dev = metadata.rdev();
    let path = fs::canonicalize(alias).unwrap();
    let node: RenderNode = path.to_str().unwrap().parse().unwrap();
    let file = node.open().unwrap();
    assert_eq!(fstat(&file).unwrap().st_rdev, dev);
    assert_eq!(file.device(), (major(dev), minor(dev)));
    assert_ne!(file.device(), output.drm_primary);
    file.verify().unwrap();
    file
}

fn delayed_copy(client: &mut Client, host: &Host, first: &Output, global: u32, size: [u32; 2]) {
    let black = client.plane(32, size, BLACK);
    black.commit(client, 32);
    let previous = presented(client, host, first, global, 32, true);
    // Change only the modifier of a known scannable allocation. Failed
    // creation must not expose a wl_buffer or disturb its live primary.
    black.reject_modifier(client);

    // This LINEAR suballocation is valid for composition, not scanout. Its
    // implicit reservation stays readable throughout the explicit wait.
    let shifted = client.linear(24, size, 4096);
    shifted.image.paint(RED);
    let signal = shifted.commit_explicit_on(client, 24, producer(first));
    checkpoint("copy-before-acquire");
    let [held, _] = outputs(host);
    assert!(held.direct);
    assert_eq!(held.presented_frame, Some(previous.target.frame));
    assert_no_late_events(client);

    shifted.image.paint(WHITE);
    shifted.image.mark_corners();
    signal();
    client.expect(Event::Immediate(24));
    // Reuse the released storage. Neither this red image nor the zeroed
    // prefix may replace the acquired white image on the display.
    shifted.image.paint(RED);
    let composed = presented(client, host, first, global, 24, false);
    assert!(composed.allow_tearing);
    assert_eq!(composed.reason, Some(DirectReason::Layout));
    assert_eq!(composed.sent, Some(WHITE));
    client.expect(Event::Release(32));
    assert_no_late_events(client);
    checkpoint("offset-composed");
    println!("VKMS copy: VGEM acquire, modifier refusal, Lavapipe copy and release verified");
}

pub(super) fn exercise(socket: &Path, host: &Host) {
    let (mut client, first, global, size) = fullscreen(socket, host);
    let away = f64::from(first.width) + 96.;
    checkpoint("white-composed");
    host.allow_tearing(&first, true);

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
    assert!(presented(&mut client, host, &first, global, 11, true).allow_tearing);
    checkpoint("white-primary");

    // Replace a confirmed, unhinted primary. VKMS must keep direct scanout
    // without treating the new hint as evidence of an asynchronous flip.
    let control = client.tearing_control();
    let black = client.plane(12, size, BLACK);
    host.hold_primary(&first);
    control.set_presentation_hint(PresentationHint::Async);
    black.commit(&mut client, 12);
    let pending = host.observe_primary(&first, || pending_flip(&mut client));
    let flip = presented(&mut client, host, &first, global, 12, true);
    assert_eq!(flip.target, pending);
    assert!(flip.allow_tearing);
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
    control.set_presentation_hint(PresentationHint::Vsync);
    bright.commit(&mut client, 21);
    assert!(presented(&mut client, host, &first, global, 21, true).allow_tearing);
    let pixels = host.capture(&first);
    let pixel = &pixels.as_chunks::<4>().0[first.width as usize * 100 + 88];
    assert!(pixel[..3].iter().all(|value| (244..=245).contains(value)) && pixel[3] == 255);
    client.expect(Event::Release(21));
    checkpoint("white-captured");

    control.set_presentation_hint(PresentationHint::Async);
    delayed_copy(&mut client, host, &first, global, size);
    control.destroy();
    host.allow_tearing(&first, false);
    println!(
        "VKMS primary: async hint preserved synchronized direct scanout and composition fallback"
    );
    calibration(&mut client, host, &first, global, size);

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
