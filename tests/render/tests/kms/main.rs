#[path = "../client/mod.rs"]
pub mod client;
mod host;
mod lease;
mod mirror;
mod primary;

use std::env;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::Duration;

use client::{Buffer, Client, Event};
use host::{Host, Output, Scenario};
use primary::lease_desktop;
use yambaru_harness::ClientEvent as Window;
use yambaru_render::Target;
use yambaru_wayland::SignalPolicy;

type Color = [u8; 4];
const RED: Color = [0, 0, 255, 255];
const GREEN: Color = [0, 255, 0, 255];
const BLUE: Color = [255, 0, 0, 255];
const YELLOW: Color = [0, 255, 255, 255];

#[test]
#[ignore = "requires the dual-output VKMS guest"]
fn dual_vkms() {
    host::run(Scenario::Lease, lease::exercise);
    host::run(Scenario::Heads, exercise);
    println!("dual VKMS: two heads, survivor and replacement presented");
    println!("dual VKMS: HDR and auto fell back to SDR (Edid) through replug");
    host::run(Scenario::Primary, primary::exercise);
    for backend in [mirror::Backend::Lavapipe, mirror::Backend::Pixman] {
        host::run(Scenario::Mirror(backend), |socket, host| {
            mirror::exercise(socket, host, backend);
        });
    }
    host::run(Scenario::Primary, primary::unplug);
}

fn checkpoint(name: &str) {
    File::create_new(Path::new(&env::var_os("XDG_RUNTIME_DIR").unwrap()).join(name)).unwrap();
    // The VM driver bounds each rendezvous and checks the test exit marker.
    assert_eq!(fs::read("/run/primary-observed").unwrap(), b"1\n");
}

fn outputs<const N: usize>(host: &Host) -> [Output; N] {
    host.outputs()
        .try_into()
        .unwrap_or_else(|actual: Vec<Output>| {
            panic!("expected {N} VKMS heads, got {}", actual.len());
        })
}

fn exercise(socket: &Path, host: &Host) {
    let runtime = PathBuf::from(env::var_os("XDG_RUNTIME_DIR").unwrap());
    let [first, second] = outputs(host);
    assert_ne!(first.id, second.id);
    assert_ne!(first.connector, second.connector);
    assert_eq!(first.policy, SignalPolicy::Auto);
    assert_eq!(second.policy, SignalPolicy::Hdr);
    let mut left = View::open(socket, "left");
    let red = left.present(host, &first, 1, RED);
    let mut right = View::open(socket, "right");
    let green = right.present(host, &second, 2, GREEN);
    assert_ne!(left.global, right.global);
    assert_eq!(red.target.epoch, green.target.epoch);
    assert_ne!(red.target.generation, green.target.generation);

    // The guest changes the real virtual connector. Wait for registry events,
    // not an estimate of how long a udev rescan or a modeset takes.
    File::create_new(runtime.join("client-ready")).unwrap();
    let removed = right.global;
    left.client
        .expect(Event::Window(Window::GlobalRemoved(removed)));
    right
        .client
        .expect(Event::Window(Window::GlobalRemoved(removed)));
    right.close();
    let [survivor] = outputs(host);
    assert_eq!(survivor.connector, first.connector);
    assert_eq!(survivor.policy, first.policy);
    assert_eq!(survivor.id, first.id);
    let blue = left.present(host, &survivor, 3, BLUE);
    blue.follows(&red);

    File::create_new(runtime.join("client-survived")).unwrap();
    let Event::Window(Window::OutputScale(added, scale)) = left.client.take(|e| {
        matches!(e, Event::Window(Window::OutputScale(id, _)) if id != left.global && id != removed)
    }) else { unreachable!() };
    assert_eq!(scale, 1);
    let [still_live, replacement] = outputs(host);
    assert_eq!(still_live.id, first.id);
    assert_eq!(replacement.connector, second.connector);
    assert_eq!(still_live.policy, first.policy);
    assert_eq!(replacement.policy, second.policy);
    assert_ne!(replacement.id, second.id);
    assert_ne!(replacement.id, first.id);
    let mut fresh = View::open(socket, "replacement");
    assert_eq!(fresh.global, added);
    let yellow = fresh.present(host, &replacement, 4, YELLOW);
    assert_eq!(yellow.target.epoch, green.target.epoch);
    assert_ne!(yellow.target.generation, green.target.generation);
    assert_ne!(yellow.target.generation, blue.target.generation);
    left.present(host, &still_live, 5, GREEN).follows(&blue);
    fresh.close();
    left.close();
}

struct Flip {
    target: Target,
    time: Duration,
    sequence: u64,
}

impl Flip {
    fn follows(&self, previous: &Self) {
        assert_eq!(self.target.epoch, previous.target.epoch);
        assert_eq!(self.target.generation, previous.target.generation);
        assert!(self.target.frame > previous.target.frame);
        assert!(self.target.revision > previous.target.revision);
        assert!(self.time > previous.time);
        assert!(self.sequence > previous.sequence);
    }
}

struct View {
    client: Client,
    buffer: Buffer,
    global: u32,
}

impl View {
    fn open(socket: &Path, title: &str) -> Self {
        let mut client = Client::connect(socket, title);
        let Event::Window(Window::EnteredOutput(global)) =
            client.take(|e| matches!(e, Event::Window(Window::EnteredOutput(_))))
        else {
            unreachable!()
        };
        client.expect(Event::Window(Window::OutputScale(global, 1)));
        let buffer = client.shm(1);
        Self {
            client,
            buffer,
            global,
        }
    }

    fn present(&mut self, host: &Host, output: &Output, commit: u32, color: Color) -> Flip {
        self.buffer.paint(color);
        self.commit(host, output, commit, color)
    }

    fn commit(&mut self, host: &Host, output: &Output, commit: u32, color: Color) -> Flip {
        let client = &mut self.client;
        client.commit(&self.buffer, commit);
        let result = client.take(|e| matches!(e, Event::Displayed { .. } | Event::Discarded(_)));
        let Event::Displayed {
            id,
            time,
            sequence,
            refresh,
            flags,
        } = result
        else {
            panic!("expected presentation of commit {commit}, received {result:?}")
        };
        assert_eq!(id, commit);
        client.expect(Event::Output(id, self.global));
        client.expect(Event::Frame(id, time.as_millis() as u32));
        client.expect(Event::Release(1));
        client.sync();
        assert_no_feedback(client.events());

        // Match the *completed* KMS event, not the latest frame on this head.
        // The sample comes from the SDR pixels sent to that very scanout.
        let receipt = host.presented(output.id, time, sequence);
        let target = receipt.target;
        assert_eq!(target.output, output.id);
        assert_eq!(flags, receipt.flags);
        assert_eq!(flags, 0, "VKMS is not a hardware flip clock");
        assert_eq!(
            u64::from(refresh),
            1_000_000_000_000 / u64::from(output.refresh_mhz)
        );
        assert!(!time.is_zero());
        // Quantization in the linear BT.2020 intermediate can shift a channel
        // by one code value on the way back to a normalized sRGB attachment.
        let sent = receipt.sent.expect("ordinary native session must compose");
        assert!(
            sent.into_iter().zip(color).all(|(a, b)| a.abs_diff(b) <= 1),
            "commit {id}: scanout sample did not match the SHM content"
        );
        println!(
            "VKMS {} {}x{}@{}mHz wl_output={} commit={id} {target:?} time_ns={} msc={sequence} \
             refresh_ns={refresh} flags={flags} SHM sample matched",
            output.connector,
            output.width,
            output.height,
            output.refresh_mhz,
            self.global,
            time.as_nanos()
        );
        Flip {
            target,
            time,
            sequence,
        }
    }

    fn close(self) {
        drop(self.buffer);
        assert_no_feedback(&self.client.close());
    }
}

fn assert_no_feedback(events: &[Event]) {
    for event in events {
        assert!(
            matches!(event, Event::Window(_)),
            "unexpected late or duplicate event: {event:?}"
        );
    }
}
