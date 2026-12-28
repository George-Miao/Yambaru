pub mod client;

use std::path::{Path, PathBuf};
use std::{env, io};

use client::{Client, Event, TIMEOUT};
use rustix::time::{ClockId, clock_gettime};
use yambaru_harness::ClientEvent;

fn present(window: &mut Client, id: u32, value: u8) -> u32 {
    let image = window.shm(id);
    image.paint([value, value, value, 255]);
    window.commit(&image, id);
    let stamp = displayed(window, id);
    window.expect(Event::Release(id));
    stamp
}

fn displayed(window: &mut Client, id: u32) -> u32 {
    let event = window.take(|e| matches!(e, Event::Displayed { .. } | Event::Discarded(_)));
    let Event::Displayed { id: seen, time, .. } = event else {
        panic!("{event:?}")
    };
    assert_eq!(seen, id);
    time.as_millis() as u32
}

fn callback(window: &mut Client, id: u32) -> u32 {
    let Event::Frame(seen, stamp) = window.take(|e| matches!(e, Event::Frame(..))) else {
        unreachable!()
    };
    assert_eq!(seen, id);
    stamp
}

fn visible(window: &mut Client, id: u32, value: u8) -> u32 {
    let flip = present(window, id, value);
    assert_eq!(callback(window, id), flip);
    flip
}

fn monotonic_ms() -> u32 {
    let now = clock_gettime(ClockId::Monotonic);
    (now.tv_sec * 1000 + now.tv_nsec / 1_000_000) as u32
}

// Each transaction is bounded by the client watchdog, far below a full
// callback clock rollover. Two events in the same millisecond are valid.
fn within(start: u32, stamp: u32, end: u32) -> bool {
    stamp.wrapping_sub(start) <= end.wrapping_sub(start)
}

#[test]
fn callback_epoch_across_rollover() {
    let start = u32::MAX - 100;
    assert!(within(start, 99, 105));
    assert!(within(99, 99, 99));
    assert!(!within(start, 106, 105));
    assert!(!within(132_347_755, 47, 132_347_980));
}

fn fullscreen(cover: &mut Client, output: Option<u32>, id: u32) {
    cover.window.fullscreen(output).unwrap();
    while cover.window.fullscreen_configured() != output.is_some() {
        cover.take(|e| matches!(e, Event::Window(ClientEvent::Configure { .. })));
    }
    assert!(cover.window.ack_configure());
    present(cover, id, 64);
}

fn background(socket: &Path, window: &mut Client, output: u32, sample: u32, value: u8, fps: u32) {
    let mut cover = Client::connect_app(socket, "cover", "org.example.Cover");
    present(&mut cover, 1, 64);
    let first = sample - 3;
    let start = monotonic_ms();
    let before = visible(window, first - 1, 160);
    // Expansion removes the other placement entirely. Do not start the clock
    // at the request, configure, or even an arbitrary output flip.
    fullscreen(&mut cover, Some(output), 2);
    window.expect(Event::Window(ClientEvent::LeftOutput(output)));

    let stamps = [first, first + 1, first + 2].map(|id| {
        let image = window.shm(id);
        image.paint([160, 160, 160, 255]);
        let sent = monotonic_ms();
        window.commit(&image, id);
        let stamp = callback(window, id);
        let received = monotonic_ms();
        assert!(within(sent, stamp, received), "{sent} {stamp} {received}");
        window.expect(Event::Release(id));
        if id != first {
            window.expect(Event::Discarded(id - 1));
        }
        stamp
    });
    let [a, b, c] = stamps;
    assert!(within(start, before, a), "{start} {before} {a}");
    assert!(a.wrapping_sub(before) >= 1000 / fps);
    let gaps = [b.wrapping_sub(a), c.wrapping_sub(b)];
    for ms in gaps {
        assert!(
            ms >= 1000 / fps && u128::from(ms) <= TIMEOUT.as_millis(),
            "fps={fps} stamps={stamps:?}"
        );
    }
    // The final hidden commit is still eligible for a future presentation.
    // Its callback must not consume that feedback or run again on reveal.
    window.sync();
    for event in window.events() {
        assert!(
            !matches!(
                event,
                Event::Frame(..)
                    | Event::Displayed { .. }
                    | Event::Discarded(_)
                    | Event::Window(ClientEvent::EnteredOutput(_))
            ),
            "{event:?}"
        );
    }
    fullscreen(&mut cover, None, 3);
    window.expect(Event::Window(ClientEvent::EnteredOutput(output)));
    let reveal = displayed(window, first + 2);
    cover.close();
    let after = visible(window, sample, value);
    let end = monotonic_ms();
    assert!(within(c, after, end), "{c} {after} {end}");
    assert!(within(c, reveal, after), "{c} {reveal} {after}");
    let transitions = [a.wrapping_sub(before), after.wrapping_sub(c)];
    eprintln!("background fps={fps} hidden_ms={gaps:?} transitions_ms={transitions:?} restored");
}

#[test]
#[ignore = "requires the configured window scene in the SDR export guest"]
fn window_scene() {
    assert_eq!(env::var("YAMBARU_RENDER_VKMS").unwrap(), "1");
    let socket = PathBuf::from(env::var_os("XDG_RUNTIME_DIR").unwrap())
        .join(env::var_os("WAYLAND_DISPLAY").unwrap());
    let mut window = Client::connect_app(&socket, "window hook", "visible");
    let output = *window.window.outputs().keys().next().unwrap();
    window.expect(Event::Window(ClientEvent::EnteredOutput(output)));
    // Each command arrives after the guest has observed the reload outcome.
    // Require a new presentation, not merely the daemon's acknowledgement.
    for id in 1.. {
        let mut line = String::new();
        io::stdin().read_line(&mut line).unwrap();
        if line.trim_end() == "quit" {
            break;
        }
        let mut fields = line.split_ascii_whitespace();
        let value = fields.next().unwrap().parse().unwrap();
        // Reserve a visible baseline and three hidden commits per sample.
        let sample = id * 5;
        if let Some(fps) = fields.next() {
            background(
                &socket,
                &mut window,
                output,
                sample,
                value,
                fps.parse().unwrap(),
            );
        } else {
            visible(&mut window, sample, value);
        }
        eprintln!("window {id} presented {value}");
    }
    window.close();
}

#[test]
#[ignore = "requires the SDR export guest and its daemon"]
fn scene() {
    assert_eq!(env::var("YAMBARU_RENDER_VKMS").unwrap(), "1");
    let socket = PathBuf::from(env::var_os("XDG_RUNTIME_DIR").unwrap())
        .join(env::var_os("WAYLAND_DISPLAY").unwrap());
    // Three adjacent 128px windows. The private app deliberately has a public
    // title and vice versa: policy must follow the app ID, not the title.
    let mut windows = [
        ("secret", "left"),
        ("visible", "secret"),
        ("right", "right"),
    ]
    .map(|(title, app)| Client::connect_app(&socket, title, app));
    for (id, levels, command) in [(1, [255, 128, 128], "next"), (2, [128, 255, 255], "quit")] {
        for (window, value) in windows.iter_mut().zip(levels) {
            present(window, id, value);
        }
        eprintln!("scene {id} presented");
        let mut line = String::new();
        io::stdin().read_line(&mut line).unwrap();
        assert_eq!(line.trim_end(), command);
    }
    for window in windows {
        window.close();
    }
}
