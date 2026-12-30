//! Simulated destinations, real Wayland metadata, Vulkan resolves and capture.
//! All codes below are independent neutral anchors, not the renderer's
//! transform.

use std::path::Path;
use std::time::Instant;

use yambaru_color::{Kind, Target as Display};
use yambaru_render::Target;
use yambaru_wayland::TestInput::{Position, RemoveOutput};

use super::Window;
use super::client::{Client, Event, TIMEOUT};
use super::host::Host;

const VIDEO: &str = "org.example.Video";
type Point = (usize, usize);
const EDITOR: Point = (304, 48);
const PATCHES: [Point; 3] = [(176, 96), (208, 96), (240, 96)];
const CHILD: Point = (352, 96);
const CODES: [u32; 4] = [520, 668, 769, 0];

pub(super) fn exercise(socket: &Path, host: &mut Host) {
    let mut editor = Client::connect_app(socket, "Editor", "org.example.Editor");
    editor.sync();
    // White behind both the private root and its overhanging child makes a
    // missing opaque placeholder distinguishable from simply omitting a draw.
    host.input(Position {
        client: 1,
        surface: editor.surface_id(),
        x: 232,
        y: 0,
    });
    let paper = editor.shm(1);
    paper.paint([255; 4]);
    // No color surface object: legacy clients rely on the sRGB default.
    editor.commit(&paper, 1);
    let first = find(host, 0, Kind::Hdr10, EDITOR, 594);
    let white = first.check(EDITOR, 594);
    host.flip(first.target);
    presented(&mut editor, 1);
    let Event::Output(_, primary) = editor.take(|e| matches!(e, Event::Output(1, _))) else {
        unreachable!()
    };

    let mut video = Client::connect_app(socket, "Player", VIDEO);
    let tags = video.tags();
    host.input(Position {
        client: 2,
        surface: video.surface_id(),
        x: 160,
        y: 64,
    });
    let image = video.patches(1, CODES);
    tags.pq();
    video.commit(&image, 1);
    let held = find(host, 0, Kind::Hdr10, PATCHES[2], 769);
    held.pq(white);

    // Hold a real submission while replacing an unpresented sRGB commit. A
    // pending, uncommitted description must not relabel either queued image.
    tags.srgb();
    let transient = video.patches(2, [1023; 4]);
    video.commit(&transient, 2);
    tags.pq();
    let swapped = video.patches(3, [520, 769, 668, 0]);
    video.commit(&swapped, 3);
    tags.srgb();
    video.sync();
    held.unchanged(host);
    host.fail(held.target);
    video.expect(Event::Discarded(1));
    video.expect(Event::Discarded(2));
    let pending = Frame::read(host, 0, Kind::Hdr10);
    pending.check(PATCHES[1], 769);
    pending.check(PATCHES[2], 668);
    host.flip(pending.target);
    presented(&mut video, 3);
    assert!(
        !video
            .events()
            .iter()
            .any(|e| matches!(e, Event::Displayed { id: 1 | 2, .. }))
    );

    tags.pq();
    tags.clear();
    let untagged = video.patches(4, [1023; 4]);
    video.commit(&untagged, 4);
    let default = Frame::read(host, 0, Kind::Hdr10);
    default.check(PATCHES[1], 594);
    host.flip(default.target);
    presented(&mut video, 4);

    let child = video.child(96, 0);
    let alpha = video.straight(&child);
    let glass = video.translucent(5);
    child.attach(&glass);
    tags.pq();
    video.expect(Event::Release(1));
    video.commit(&image, 5);
    let pq = Frame::read(host, 0, Kind::Hdr10);
    pq.pq(white);
    // Straight sRGB gray 188, alpha 128/255 over the fourth (black) patch.
    pq.check((272, 96), 453);
    host.mirror(1, Display::SDR);
    let sdr = Frame::read(host, 1, Kind::Sdr);
    sdr.sdr();
    host.flip(pq.target);
    host.flip(sdr.target);
    presented(&mut video, 5);
    let public = host.capture();
    check_capture(&public, EDITOR, 245);
    check_capture(&public, PATCHES[0], 179);
    check_capture(&public, PATCHES[2], 255);
    retune(host, &pq, &sdr, &public);

    video.expect(Event::Release(1));
    video.commit(&image, 6);
    redisplayed(host, &mut video, 6, [pq, sdr]);
    eprintln!(
        "simulated PQ10 editor={white:?} patches=520,668,769; mirrored SDR and independent \
         capture stable"
    );

    // Change every protected pixel, including the child's overhang. Both
    // displays must update, but the fixed-time panel may sample only permitted
    // pixels when rendered for capture.
    host.protect(VIDEO);
    let mut private = |id, code, byte: u8| {
        let root = video.patches(id, [code; 4]);
        let overhang = video.shm(id + 10);
        overhang.paint([byte; 4]);
        child.attach(&overhang);
        video.commit(&root, id);
        let left = find(host, 0, Kind::Hdr10, PATCHES[0], code);
        let right = find(host, 1, Kind::Sdr, PATCHES[0], byte.into());
        left.check(CHILD, if byte == 0 { 0 } else { 594 });
        right.check(CHILD, byte.into());
        left.check(EDITOR, 594);
        right.check(EDITOR, 255);
        host.flip(left.target);
        host.flip(right.target);
        presented(&mut video, id);
        let hidden = host.capture();
        check_capture(&hidden, EDITOR, 245);
        check_capture(&hidden, PATCHES[2], 0);
        check_capture(&hidden, CHILD, 0);
        // Inside the panel, outside both private surfaces and the editor.
        assert_ne!(pixel(&hidden, 408, 240), pixel(&public, 408, 240));
        let backdrop = pixel(&left.pixels, 208, 160);
        video.expect(Event::Release(id));
        video.commit(&root, id + 20);
        redisplayed(host, &mut video, id + 20, [left, right]);
        (hidden, backdrop)
    };
    let (dark, before) = private(7, 0, 0);
    let (bright, after) = private(8, 769, 255);
    assert_ne!(before, after, "display backdrop did not update");
    same(&dark, &bright);
    eprintln!(
        "fixed panel at 375 ms: private parent and child changed on both displays, identical \
         permitted capture and stable display bytes after export"
    );

    // This is an injected controller failure, not evidence of physical HDR.
    video.expect(Event::Release(1));
    video.commit(&image, 9);
    let failed = Frame::read(host, 0, Kind::Hdr10);
    failed.pq(white);
    let survivor = Frame::read(host, 1, Kind::Sdr);
    survivor.sdr();
    host.fallback(failed.target);
    host.flip(survivor.target);
    let fallback = Frame::read(host, 0, Kind::Sdr);
    fallback.sdr();
    host.flip(fallback.target);
    presented(&mut video, 9);
    host.input(RemoveOutput(0));
    editor.expect(Event::Window(Window::GlobalRemoved(primary)));
    host.mirror(0, Display::hdr10(203, 2000).unwrap());
    let restored = Frame::read(host, 0, Kind::Hdr10);
    assert_ne!(restored.target.generation, failed.target.generation);
    restored.pq(white);
    eprintln!(
        "simulated PQ10 {:?} rejected, SDR fallback {:?}, replug {:?}",
        failed.target, fallback.target, restored.target
    );
    host.stale(failed.target);
    host.flip(restored.target);
    clipped_parent(host, &mut video);
    alpha.destroy();
    drop(child);
    drop(tags);
    video.close();
    editor.close();
}

// Neither client commits during the round trip. The unchanged SDR head
// can export even while the HDR receipt is outstanding.
fn retune(host: &mut Host, pq: &Frame, sdr: &Frame, public: &[u8]) {
    let mut previous = pq.target;
    let peer = host.capture_on(1);
    check_capture(&peer, PATCHES[0], 179);
    for (white, paper, capture) in [(400, 668, [131, 245, 254]), (203, 594, [179, 254, 255])] {
        let display = Display::hdr10(white, 2000).unwrap();
        host.session(move |session| session.fixture_target(0, display))
            .unwrap();
        let left = Frame::read(host, 0, Kind::Hdr10);
        assert_eq!(left.target.epoch, previous.epoch);
        assert_eq!(left.target.output, previous.output);
        assert_eq!(left.target.generation, previous.generation);
        assert!(left.target.frame > previous.frame);
        previous = left.target;
        left.check(EDITOR, paper);
        left.patches();
        same(&peer, &host.capture_on(1));
        if white == 400 {
            let reset = Display::hdr10(203, 2000).unwrap();
            let error = host
                .session(move |session| session.fixture_target(0, reset))
                .unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock);
            left.unchanged(host);
        } else {
            same(&pq.pixels, &left.pixels);
        }
        host.flip(left.target);

        // Capture has 10% headroom: 100 nits maps against 440 or 223.3
        // nits, while the untagged editor stays at reference white.
        let bytes = host.capture();
        check_capture(&bytes, EDITOR, 245);
        for (point, expected) in PATCHES.into_iter().zip(capture) {
            check_capture(&bytes, point, expected);
        }
        if white == 203 {
            same(public, &bytes);
        }
        // Drain scheduled work instead of relying on a timeout to show
        // that the unchanged head retained its original presentation.
        host.drain();
        assert_eq!(host.session(|s| s.last_flip(1).unwrap().0), sdr.target);
    }
    eprintln!(
        "live white 203 -> 400 -> 203: PQ10 editor 594 -> 668 -> 594, absolute patches, stable \
         SDR mirror, 100-nit capture 179 -> 131 -> 179"
    );
}

// Re-submitting the same content after capture must reproduce every byte,
// including the dither phase and any animated panel, on fresh display targets.
fn redisplayed(host: &mut Host, video: &mut Client, id: u32, before: [Frame; 2]) {
    for (output, frame) in before.into_iter().enumerate() {
        let next = Frame::read(host, output, frame.kind);
        assert_ne!(next.target, frame.target);
        same(&frame.pixels, &next.pixels);
        host.flip(next.target);
    }
    presented(video, id);
}

fn clipped_parent(host: &mut Host, video: &mut Client) {
    host.input(RemoveOutput(1));
    let dialog = video.transient("org.example.Public");
    // The parent stays mapped but has no visible draw in the capture plan.
    for (surface, x) in [(video.surface_id(), -512), (dialog.surface_id(), 208)] {
        host.input(Position {
            client: 2,
            surface,
            x,
            y: 64,
        });
    }
    // Change the clipped root's live ID, but commit only its transient.
    // The applied parent must still protect the visible child.
    video.set_app_id("org.example.Public");
    video.sync();
    for id in [10, 11] {
        if id == 11 {
            dialog.set_parent(None);
        }
        let content = video.shm(id);
        content.paint([255; 4]);
        video.commit_transient(&dialog, &content, id);
        let frame = find(host, 0, Kind::Hdr10, (224, 96), 594);
        frame.check((304, 96), 594);
        host.flip(frame.target);
        presented(video, id);
        let capture = host.capture();
        check_capture(&capture, EDITOR, 245);
        // An independent app id cannot bypass inherited privacy. Once
        // explicitly detached, this same surface is public over the editor.
        for point in [(224, 96), (304, 96)] {
            check_capture(&capture, point, if id == 10 { 0 } else { 245 });
        }
    }
    eprintln!("clipped parent: transient redacted until explicit detach");

    // Reparent the public leaf through a second, visible toplevel. After a
    // null commit it must inherit the clipped grandparent, not become public.
    let middle = video.transient("org.example.Middle");
    host.input(Position {
        client: 2,
        surface: middle.surface_id(),
        x: 32,
        y: 64,
    });
    let pixels = video.shm(12);
    pixels.paint([255; 4]);
    video.commit_transient(&middle, &pixels, 12);
    let visible = find(host, 0, Kind::Hdr10, (80, 96), 594);
    host.flip(visible.target);
    presented(video, 12);
    dialog.set_parent(Some(&middle));
    video.sync();
    check_capture(&host.capture(), (224, 96), 0);

    middle.unmap();
    video.sync();
    let promoted = find(host, 0, Kind::Hdr10, (80, 96), 0);
    promoted.check((224, 96), 594);
    host.flip(promoted.target);
    check_capture(&host.capture(), (224, 96), 0);

    // The promoted leaf now has no effective parent. Restoring the old
    // middle surface as a private app must not restore its former children.
    video.unmap();
    check_capture(&host.capture(), (224, 96), 245);
    video.configure_transient(&middle, VIDEO);
    video.expect(Event::Release(12));
    video.commit_transient(&middle, &pixels, 13);
    let restored = find(host, 0, Kind::Hdr10, (80, 96), 594);
    restored.check((224, 96), 594);
    host.flip(restored.target);
    presented(video, 13);
    let capture = host.capture();
    check_capture(&capture, (80, 96), 0);
    check_capture(&capture, (224, 96), 245);

    // Only a fresh set_parent establishes the link again. Destroying that
    // mapped role has the same unmap semantics as a null-buffer commit.
    dialog.set_parent(Some(&middle));
    video.sync();
    check_capture(&host.capture(), (224, 96), 0);
    drop(middle);
    video.sync();
    check_capture(&host.capture(), (224, 96), 245);
    eprintln!(
        "private ancestry: promoted on unmap, released when the root unmapped, not restored on \
         remap"
    );
}

fn presented(client: &mut Client, id: u32) {
    let event = client.take(|e| matches!(e, Event::Displayed { .. } | Event::Discarded(_)));
    assert!(
        matches!(event, Event::Displayed { id: n, .. } if n == id),
        "commit {id}: {event:?}"
    );
}

struct Frame {
    target: Target,
    kind: Kind,
    pixels: Vec<u8>,
}

impl Frame {
    fn read(host: &Host, output: usize, kind: Kind) -> Self {
        let (target, pixels) = host.resolve(output, kind);
        assert_eq!(pixels.len(), 640 * 480 * 4);
        Self {
            target,
            kind,
            pixels,
        }
    }

    fn unchanged(&self, host: &Host) {
        let other = Self::read(host, self.target.output as usize, self.kind);
        assert_eq!(other.target, self.target);
        same(&self.pixels, &other.pixels);
    }

    fn channels(&self, (x, y): Point) -> [u32; 3] {
        let bytes = pixel(&self.pixels, x, y);
        if self.kind == Kind::Hdr10 {
            let packed = u32::from_le_bytes(bytes);
            assert_eq!(packed >> 30, 3);
            [0, 10, 20].map(|shift| (packed >> shift) & 1023u32)
        } else {
            rgb8(bytes)
        }
    }

    fn check(&self, point: Point, expected: u32) -> [u32; 3] {
        let actual = self.channels(point);
        assert!(
            near(actual, expected),
            "{:?} {point:?}: {actual:?} not {expected}",
            self.target
        );
        actual
    }

    fn pq(&self, white: [u32; 3]) {
        let paper = self.check(EDITOR, 594);
        assert!(
            white
                .into_iter()
                .zip(paper)
                .all(|(a, b)| a.abs_diff(b) <= 1)
        );
        self.patches();
    }

    fn patches(&self) {
        for (x, code) in PATCHES.into_iter().zip(CODES) {
            self.check(x, code);
        }
    }

    fn sdr(&self) {
        self.check(EDITOR, 255);
        self.check(PATCHES[0], 187);
        self.check(PATCHES[1], 255);
        self.check(PATCHES[2], 255);
    }
}

// Mapping and configuration may produce earlier frames before the commit.
fn find(host: &mut Host, id: usize, kind: Kind, point: Point, code: u32) -> Frame {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let frame = Frame::read(host, id, kind);
        let sample = frame.channels(point);
        if near(sample, code) {
            return frame;
        }
        assert!(Instant::now() < deadline, "{sample:?} not {code}");
        eprintln!(
            "prior {:?} {point:?}: {sample:?} awaiting {code}",
            frame.target
        );
        host.flip(frame.target);
    }
}

fn near(actual: [u32; 3], expected: u32) -> bool {
    actual.into_iter().all(|a| a.abs_diff(expected) <= 1)
}

fn check_capture(bytes: &[u8], (x, y): Point, expected: u32) {
    let actual = rgb8(pixel(bytes, x, y));
    assert!(
        near(actual, expected),
        "capture ({x}, {y}): {actual:?} not {expected}"
    );
}

fn pixel(bytes: &[u8], x: usize, y: usize) -> [u8; 4] {
    let start = (y * 640 + x) * 4;
    bytes[start..start + 4].try_into().unwrap()
}

fn rgb8([b, g, r, a]: [u8; 4]) -> [u32; 3] {
    assert_eq!(a, 255);
    [b, g, r].map(u32::from)
}

fn same(before: &[u8], after: &[u8]) {
    assert_eq!(before.len(), after.len());
    if let Some(i) = before.iter().zip(after).position(|(a, b)| a != b) {
        panic!("byte {i} changed from {} to {}", before[i], after[i]);
    }
}
