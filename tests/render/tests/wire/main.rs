#[path = "../client/mod.rs"]
mod client;
mod host;

use std::env;
use std::path::Path;
use std::time::Instant;

use rustix::time::{ClockId, clock_gettime};
use yambaru_harness::ClientEvent as Window;
use yambaru_render::Target;
use yambaru_wayland::TestInput::{Close, Motion, Position, RemoveOutput};

use client::{Buffer, Client, Event};
use host::{Host, Stamp};

type Color = [u8; 4];
const RED: Color = [0, 0, 255, 255];
const GREEN: Color = [0, 255, 0, 255];
const BLUE: Color = [255, 0, 0, 255];
const GOLD: Color = [16, 174, 236, 255];
const LILAC: Color = [205, 155, 200, 255];

#[test]
#[ignore = "requires the pinned Lavapipe and validation environment"]
fn presentation() {
    host::isolated(exercise);
}

fn exercise(socket: &Path, host: &mut Host) {
    let mut a = WindowTest::new(socket, "left", 0);
    let mut b = WindowTest::new(socket, "right", 1);
    a.commit(1, RED);
    b.commit(1, GREEN);
    a.present(host, 1, RED);
    b.present(host, 1, GREEN);
    assert_ne!(a.global, b.global);
    motion(host, &mut a, 50.0);
    motion(host, &mut b, 51.0);

    // A has a resolved frame awaiting scanout. A release grants the client
    // write access, but repainting the same memory must not change this frame.
    a.commit(2, BLUE);
    let held = a.hold(host, BLUE);
    let left = host.metrics(0);
    let right = host.metrics(1);
    for head in [left, right] {
        assert!(head.samples > 0);
        assert_eq!(head.input_samples, 1);
    }
    a.commit(3, GOLD);
    host.stale(Target {
        revision: held.revision + 1,
        ..held
    });
    host.timer();
    for (id, color) in [(2, LILAC), (3, GREEN), (4, RED), (5, BLUE)] {
        motion(host, &mut b, 60.0 + f64::from(id));
        b.commit(id, color);
        b.present(host, id, color);
    }
    assert_eq!(host.metrics(0).samples, left.samples);
    let progress = host.metrics(1);
    assert_eq!(progress.input_samples, right.input_samples + 4);
    assert!(progress.samples >= right.samples + 4);
    let (same, pixel) = host.sample(0, 88, 100);
    assert_eq!(held, same);
    assert!(
        matches_color(pixel, BLUE),
        "held image changed to {pixel:?}"
    );
    a.pending(2);
    a.pending(3);
    a.displayed(2, host.flip(held));
    // Four right-hand refreshes elapsed while the left submission was held.
    assert!(host.metrics(0).missed > left.missed);
    a.present(host, 3, GOLD);
    eprintln!("stalled left: right presented four revisions, input and timer delivered");

    // No output retains this sample after supersession and flip rejection.
    a.commit(4, LILAC);
    let failed = a.hold(host, LILAC);
    a.commit(5, GREEN);
    a.client.sync();
    host.fail(failed);
    a.client.expect(Event::Discarded(4));
    a.pending(4);
    let replacement = a.hold(host, GREEN);
    let stamp = host.flip(replacement);
    a.displayed(5, stamp);
    // Pacing survives replacement, but the missed presentation never does.
    a.client
        .expect(Event::Frame(4, stamp.time.as_millis() as u32));
    a.client.sync();
    assert!(!a.client.events().iter().any(|event| matches!(
        event,
        Event::Displayed { id: 4, .. } | Event::Output(4, _) | Event::Discarded(4)
    )));

    match env::var_os("YAMBARU_RENDER_KVM") {
        None => eprintln!("DMA-BUF wire not exercised outside the dedicated guest"),
        Some(value) => {
            assert_eq!(value, "1");
            delayed_acquire(host, &mut a, &mut b);
            explicit_acquire(host, &mut a, &mut b);
        }
    }

    // The same B buffer now spans the 100% and 150% heads. Rejecting a
    // submission on one must not discard feedback still owned by the other.
    host.input(Position {
        client: 2,
        surface: b.client.surface_id(),
        x: 576,
        y: 0,
    });
    b.commit(10, GOLD);
    let rejected = find(host, 0, 608, 80, GOLD);
    let accepted = find(host, 1, 48, 120, GOLD);
    host.fail(rejected);
    b.pending(10);
    b.displayed(10, host.flip(accepted));
    host.stale(rejected);

    // Delay destruction after xdg_toplevel.close. Keep a pending frame on
    // the departing head, then deliver its obsolete flip after disconnect.
    host.input(Position {
        client: 2,
        surface: b.client.surface_id(),
        x: 640,
        y: 0,
    });
    b.commit(11, RED);
    let gone = b.hold(host, RED);
    host.input(Close);
    b.client.expect(Event::Window(Window::Close));
    host.timer();
    b.pending(11);
    b.client.unmap();
    host.input(RemoveOutput(1));
    host.stale(gone);
    b.client.expect(Event::Discarded(11));
    b.pending(11);
    a.client
        .expect(Event::Window(Window::GlobalRemoved(b.global)));
    b.close();
    a.commit(12, RED);
    a.present(host, 12, RED);
    assert!(host.metrics(0).samples > left.samples);
    a.close();
    eprintln!("rejected, superseded and disconnected submissions retired");
}

fn motion(host: &Host, window: &mut WindowTest, x: f64) {
    let origin = window.output as f64 * 640.0;
    host.input(Motion(origin + x, 89.0, now_ms()));
    window.client.take(|event| {
        matches!(
            event,
            Event::Window(Window::PointerEnter { x: local, y: 89.0 } | Window::Motion { x: local, y: 89.0 })
                if local == x
        )
    });
}

fn now_ms() -> u32 {
    let now = clock_gettime(ClockId::Monotonic);
    (now.tv_sec * 1000 + now.tv_nsec / 1_000_000) as u32
}

fn delayed_acquire(host: &mut Host, a: &mut WindowTest, b: &mut WindowTest) {
    let (dma, signal) = a.client.implicit_dma(2);
    dma.paint(RED);
    a.client.commit(&dma, 6);
    a.client.sync();
    host.timer();
    b.commit(6, LILAC);
    b.present(host, 6, LILAC);
    a.pending(6);
    assert!(
        !a.client.events().contains(&Event::Release(2)),
        "released DMA-BUF before producer completion"
    );
    // A premature copy sees the wrong color even if the compositor happens to
    // hold back wl_buffer.release until the fence becomes readable.
    dma.paint(BLUE);
    signal();
    a.present(host, 6, BLUE);
    a.client.expect(Event::Release(2));
    dma.paint(GOLD);
    a.client.commit(&dma, 7);
    a.present(host, 7, GOLD);
    a.client.expect(Event::Release(2));
    a.client.sync();
    assert!(!a.client.events().contains(&Event::Release(2)));
    eprintln!("guest LINEAR DMA-BUF: delayed producer, released twice across two uses");
}

fn explicit_acquire(host: &mut Host, a: &mut WindowTest, b: &mut WindowTest) {
    let dma = a.client.dmabuf(3);
    dma.image.paint(RED);
    let signal = dma.commit_explicit(&mut a.client, 8);
    host.timer();
    b.commit(7, BLUE);
    b.present(host, 7, BLUE);
    a.pending(8);
    no_explicit_release(&a.client);

    // Only the final pixels are valid. A compositor ignoring sync_file
    // reads red even if it withholds both releases until producer completion.
    dma.image.paint(LILAC);
    signal();
    let frame = a.hold(host, LILAC);
    a.pending(8);
    released(&mut a.client, 8);
    a.displayed(8, host.flip(frame));

    // Reuse the same wl_buffer with a new release object and a new wait.
    // Replacing it unread must retire this use without waiting on the writer.
    dma.image.paint(GOLD);
    let late = dma.commit_explicit(&mut a.client, 9);
    host.timer();
    a.pending(9);
    no_explicit_release(&a.client);
    a.commit(10, GREEN);
    a.client.expect(Event::Discarded(9));
    released(&mut a.client, 9);
    late();
    let frame = a.hold(host, GREEN);
    a.pending(9);
    a.pending(10);
    let stamp = host.flip(frame);
    a.displayed(10, stamp);
    a.client
        .expect(Event::Frame(9, stamp.time.as_millis() as u32));
    a.pending(9);
    no_explicit_release(&a.client);
    // Destroying the proxy and closing the client-side DMA-BUF fd cannot
    // revoke an outstanding committed use or its independent release object.
    dma.image.paint(BLUE);
    let finish = dma.commit_explicit(&mut a.client, 11);
    drop(dma);
    host.timer();
    a.pending(11);
    no_explicit_release(&a.client);
    finish();
    a.present(host, 11, BLUE);
    a.client.expect(Event::Immediate(11));
    a.client.sync();
    no_explicit_release(&a.client);
    eprintln!("guest sync_file: independent acquire and release verified");
}

fn released(client: &mut Client, commit: u32) {
    client.expect(Event::Immediate(commit));
    client.expect(Event::Release(3));
    client.sync();
    no_explicit_release(client);
}

fn no_explicit_release(client: &Client) {
    for event in client.events() {
        assert!(
            !matches!(event, Event::Immediate(_) | Event::Release(3)),
            "premature or duplicate DMA-BUF release: {event:?}"
        );
    }
}

struct WindowTest {
    client: Client,
    buffer: Buffer,
    output: usize,
    global: u32,
    revision: Option<u64>,
    busy: bool,
}

impl WindowTest {
    fn new(socket: &Path, name: &str, output: usize) -> Self {
        let client = Client::connect(socket, name);
        client.check_software_globals();
        let buffer = client.shm(1);
        Self {
            client,
            buffer,
            output,
            global: 0,
            revision: None,
            busy: false,
        }
    }

    fn commit(&mut self, id: u32, color: Color) {
        if self.busy {
            self.client.expect(Event::Release(1));
            self.client.sync();
            assert!(
                !self.client.events().contains(&Event::Release(1)),
                "duplicate release"
            );
        }
        self.buffer.paint(color);
        self.client.commit(&self.buffer, id);
        self.busy = true;
    }

    fn close(self) {
        // No later reattach consumes this release. Keep the proxy alive
        // through the destroy roundtrip so a missing or second one is visible.
        let events = self.client.close();
        assert_eq!(
            events.iter().filter(|&&e| e == Event::Release(1)).count(),
            1,
            "final SHM release: {events:?}"
        );
        assert!(
            events
                .iter()
                .all(|e| matches!(e, Event::Window(_) | Event::Release(1))),
            "late feedback: {events:?}"
        );
    }

    fn hold(&mut self, host: &mut Host, color: Color) -> Target {
        let (x, y) = if self.output == 0 {
            (88, 100)
        } else {
            (132, 150)
        };
        let target = find(host, self.output, x, y, color);
        if let Some(last) = self.revision.replace(target.revision) {
            assert!(
                target.revision > last,
                "unchanged revision on repaint: {target:?}"
            );
        }
        target
    }

    fn pending(&mut self, id: u32) {
        self.client.sync();
        for event in self.client.events() {
            match event {
                Event::Frame(n, _)
                | Event::Output(n, _)
                | Event::Displayed { id: n, .. }
                | Event::Discarded(n) => {
                    assert_ne!(*n, id, "unconfirmed or duplicate event: {event:?}")
                }
                _ => (),
            }
        }
    }

    fn present(&mut self, host: &mut Host, id: u32, color: Color) {
        let target = self.hold(host, color);
        self.pending(id);
        self.displayed(id, host.flip(target));
    }

    fn displayed(&mut self, id: u32, stamp: Stamp) {
        if self.global == 0 {
            let Event::Window(Window::EnteredOutput(output)) = self
                .client
                .take(|e| matches!(e, Event::Window(Window::EnteredOutput(_))))
            else {
                unreachable!()
            };
            self.global = output;
        }
        self.client.expect(Event::Output(id, self.global));
        self.client.expect(Event::Displayed {
            id,
            time: stamp.time,
            sequence: stamp.sequence,
            refresh: 16_666_666,
            flags: 0,
        });
        self.client
            .expect(Event::Frame(id, stamp.time.as_millis() as u32));
        self.pending(id);
    }
}

fn matches_color(actual: Color, expected: Color) -> bool {
    actual
        .into_iter()
        .zip(expected)
        .all(|(a, b)| a.abs_diff(b) <= 1)
}

// Initial maps, cursor movement and positioning can submit their own plans
// before the commit reaches the server. Only complete real, ready frames.
fn find(host: &mut Host, output: usize, x: u32, y: u32, color: Color) -> Target {
    let deadline = Instant::now() + client::TIMEOUT;
    loop {
        let (target, pixel) = host.sample(output, x, y);
        assert!(
            Instant::now() < deadline,
            "stuck at {target:?}, got {pixel:?} not {color:?}"
        );
        if matches_color(pixel, color) {
            return target;
        }
        eprintln!("earlier frame {target:?} sampled {pixel:?}, waiting for {color:?}");
        host.flip(target);
    }
}
