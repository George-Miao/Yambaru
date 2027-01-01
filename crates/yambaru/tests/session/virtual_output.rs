use std::fs::{self, File};
use std::io::{BufReader, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{ChildStderr, Stdio};
use std::time::{Duration, Instant};

use nix::sys::signal::{SIGTERM, SIGUSR1};
use rustix::event::{PollFd, PollFlags, poll};
use wayland_client::protocol::{wl_output, wl_registry};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum};
use yambaru_harness::{ClientEvent, XdgClient};

use super::{Session, command, runtime};

const TIMEOUT: Duration = Duration::from_secs(5);
const COLOR: [u8; 3] = [32, 112, 223];

// Observe globals and mode flags on the same public connection as the app.
#[derive(Default)]
struct Display {
    name: Option<String>,
    mode: Option<(i32, i32, i32)>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for Display {
    fn event(
        _: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global {
            name, interface, ..
        } = event
        else {
            return;
        };
        match interface.as_str() {
            "wl_output" => {
                // The compositor sends surface.enter for each output
                // resource, including this second observer on the same
                // connection. The app resolves it by registry name.
                registry.bind::<wl_output::WlOutput, _, _>(name, 4, qh, name);
            }
            "ext_output_image_capture_source_manager_v1"
            | "ext_foreign_toplevel_list_v1"
            | "ext_foreign_toplevel_image_capture_source_manager_v1"
            | "ext_image_copy_capture_manager_v1"
            | "zwlr_screencopy_manager_v1"
            | "zwlr_export_dmabuf_manager_v1" => panic!("publicly advertised {interface}"),
            _ => {}
        }
    }
}

impl Dispatch<wl_output::WlOutput, u32> for Display {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_output::Event::Name { name } => state.name = Some(name),
            wl_output::Event::Mode {
                flags,
                width,
                height,
                refresh,
            } => {
                let both = wl_output::Mode::Current | wl_output::Mode::Preferred;
                assert_eq!(flags, WEnum::Value(both));
                assert!(state.mode.replace((width, height, refresh)).is_none());
            }
            _ => {}
        }
    }
}

fn output(client: &mut XdgClient, mode: (i32, i32, i32)) -> u32 {
    let mut queue = client.connection().new_event_queue();
    client
        .connection()
        .display()
        .get_registry(&queue.handle(), ());
    let mut display = Display::default();
    // The client's bounded sync drives both queues: first discover the
    // globals, then collect the events from binding wl_output.
    for _ in 0..2 {
        client.roundtrip().unwrap();
        queue.dispatch_pending(&mut display).unwrap();
    }
    assert_eq!(display.name.as_deref(), Some("Yambaru-0"));
    assert_eq!(display.mode, Some(mode));
    assert_eq!(client.outputs().len(), 1);
    let (&id, head) = client.outputs().first_key_value().unwrap();
    assert_eq!(head.scale, Some(1));
    id
}

fn configure(client: &mut XdgClient, fullscreen: bool) -> (i32, i32) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let events = client.dispatch_until(deadline).unwrap();
        let size = events.iter().rev().find_map(|event| match *event {
            ClientEvent::Configure { width, height, .. } => Some((width, height)),
            _ => None,
        });
        if let Some(size) = size
            && client.fullscreen_configured() == fullscreen
        {
            return size;
        }
    }
}

fn frame(client: &mut XdgClient, id: u64) {
    let deadline = Instant::now() + TIMEOUT;
    let event = ClientEvent::Frame(id);
    while !client.dispatch_until(deadline).unwrap().contains(&event) {}
}

fn window(dir: &Path, mode: (i32, i32, i32), color: [u8; 3]) -> XdgClient {
    let mut client = XdgClient::connect(&dir.join("private"), "solid").unwrap();
    let (w, h) = configure(&mut client, false);
    let first = client.commit(w, h).unwrap();
    frame(&mut client, first);
    let head = output(&mut client, mode);
    client.fullscreen(Some(head)).unwrap();
    let (w, h) = configure(&mut client, true);
    assert_eq!((w, h), (mode.0, mode.1));
    assert!(client.ack_configure());
    let solid = client.commit_acked(w, h, color).unwrap();
    frame(&mut client, solid);
    client
}

fn saved(stderr: &mut ChildStderr) -> PathBuf {
    let deadline = Instant::now() + TIMEOUT;
    let mut log = Vec::new();
    let mut buf = [0; 1024];
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let fd = PollFd::new(stderr, PollFlags::IN);
        if poll(&mut [fd], Some(&left.try_into().unwrap())).unwrap() == 0 {
            break;
        }
        let n = stderr.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        log.extend_from_slice(&buf[..n]);
        for line in String::from_utf8_lossy(&log).split_inclusive('\n') {
            if let Some(path) = line
                .strip_suffix('\n')
                .and_then(|line| line.strip_prefix("yambaru: screenshot saved: "))
            {
                return PathBuf::from(path);
            }
        }
    }
    panic!("no screenshot saved: {}", String::from_utf8_lossy(&log));
}

fn check_png(dir: &Path, path: &Path) {
    assert_eq!(path.parent(), Some(dir));
    let name = path.file_name().unwrap().to_str().unwrap();
    assert!(name.starts_with("yambaru-sdr-") && name.ends_with(".png"));
    let meta = path.symlink_metadata().unwrap();
    assert!(meta.is_file());
    assert_eq!(meta.mode() & 0o7777, 0o600);
    assert_eq!(meta.uid(), rustix::process::getuid().as_raw());
    assert_eq!(meta.nlink(), 1);

    let decoder = png::Decoder::new(BufReader::new(File::open(path).unwrap()));
    let mut reader = decoder.read_info().unwrap();
    let info = reader.info();
    assert_eq!((info.width, info.height), (640, 480));
    assert_eq!(info.color_type, png::ColorType::Rgba);
    assert_eq!(info.bit_depth, png::BitDepth::Eight);
    assert!(info.srgb.is_some());
    // A fullscreen solid leaves nowhere for a cursor or another client's
    // pixels to hide, including at the initial pointer position.
    let [r, g, b] = COLOR;
    for y in 0..480 {
        let row = reader.next_row().unwrap().unwrap();
        let pixels = row.data().as_chunks::<4>().0;
        if let Some(x) = pixels.iter().position(|&pixel| pixel != [r, g, b, 255]) {
            panic!("unexpected pixel at {x},{y}: {:?}", pixels[x]);
        }
    }
}

fn no_png(dir: &Path) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        assert!(path.extension().is_none_or(|ext| ext != "png"), "{path:?}");
    }
}

#[test]
fn only_the_armed_virtual_display_publishes_a_screenshot() {
    let allowed = runtime();
    let denied = runtime();
    let mut armed = Session::start(
        command(allowed.path())
            .args(["--virtual-output", "640x480@59.94", "--virtual-capture"])
            .stderr(Stdio::piped()),
        "private",
        "polling",
    );
    let unarmed = Session::start(
        command(denied.path()).args(["--virtual-output", "320x240@10"]),
        "private",
        "polling",
    );
    let _visible = window(allowed.path(), (640, 480, 59_940), COLOR);
    let mut other = window(denied.path(), (320, 240, 10_000), [255, 0, 0]);
    unarmed.signal(SIGUSR1);
    // The first callback may be due immediately. Three serial requests at
    // 10 Hz still span two periods, allowing half a period of slack.
    let start = Instant::now();
    for _ in 0..3 {
        other.request_frame().unwrap();
        frame(&mut other, 0);
    }
    assert!(start.elapsed() >= Duration::from_millis(150));
    no_png(denied.path());
    no_png(allowed.path());

    armed.signal(SIGUSR1);
    let path = saved(armed.0.stderr.as_mut().unwrap());
    // Publication is the handoff: a request sent as soon as we see the
    // path must not be drained as part of the previous request.
    armed.signal(SIGUSR1);
    let second = saved(armed.0.stderr.as_mut().unwrap());
    assert_ne!(path, second);
    check_png(allowed.path(), &path);
    check_png(allowed.path(), &second);
    fs::remove_file(second).unwrap();
    armed.stop(SIGTERM);
    let mut remaining = fs::read_dir(allowed.path()).unwrap();
    assert_eq!(remaining.next().unwrap().unwrap().path(), path);
    assert!(remaining.next().is_none());

    other.request_frame().unwrap();
    frame(&mut other, 0);
    no_png(denied.path());
    unarmed.stop(SIGTERM);
    assert!(fs::read_dir(denied.path()).unwrap().next().is_none());
}
