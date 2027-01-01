//! Real SHM clients on a single logical desktop. The guest driver samples the
//! physical CRTCs only after the session has matched their confirmed flips.

use std::io;
use std::path::Path;
use std::time::Instant;

use yambaru_color::{Calibration, Temperature};
use yambaru_color_tests::monitor;
use yambaru_harness::XdgClient;
use yambaru_wayland::{Encoding, GraphicsConfig, Session, SignalPolicy};

use super::client::TIMEOUT;
use super::host::display_config;
use super::{Host, Output, Window, checkpoint, outputs};

const NOTES: &str = "org.example.Notes";
const SLIDES: &str = "org.example.Slides";
const RED: [u8; 3] = [192, 64, 64];
const GREEN: [u8; 3] = [64, 192, 64];
const BLUE: [u8; 3] = [64, 64, 192];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Backend {
    Lavapipe,
    Pixman,
}

#[derive(Clone, Copy)]
pub(super) enum Style {
    Public,
    WarmSource,
    WarmSink,
    CalibratedSink,
    HideOnSink,
    HideEverywhere,
}

impl Style {
    pub(super) fn config(self, backend: Backend) -> io::Result<GraphicsConfig> {
        let mut config = display_config(false)?;
        if backend == Backend::Pixman {
            // A real, accessible render node is not necessarily a Vulkan GPU.
            let path = std::fs::canonicalize(std::env::var_os("YAMBARU_RENDER_VGEM").unwrap())?;
            let node: yambaru_kms::RenderNode = path.to_str().unwrap().parse()?;
            node.open()?.verify()?;
            config.render_node = Some(node);
        }
        // The fixture assigns Auto to the first *numeric* connector. Name
        // order alone is unreliable across a boundary such as 9 to 10.
        let (source, output) = config
            .outputs
            .iter_mut()
            .find(|(_, o)| o.mode == SignalPolicy::Auto)
            .unwrap();
        let source = source.clone();
        if matches!(self, Self::WarmSource) {
            output.temperature = Temperature::new(3000).unwrap();
        }
        let sink = config
            .outputs
            .values_mut()
            .find(|o| o.mode == SignalPolicy::Hdr)
            .unwrap();
        sink.mirror_of = Some(source);
        match self {
            Self::WarmSink => sink.temperature = Temperature::new(3000).unwrap(),
            Self::CalibratedSink => {
                sink.calibration = Some(Calibration::from_icc(&monitor([1.0; 3])).unwrap())
            }
            Self::HideOnSink => sink.mirror_private_apps.push(NOTES.into()),
            Self::HideEverywhere => {
                config.private_apps.push(NOTES.into());
                // A nonempty, unrelated sink rule must not override the
                // global list or match the public tile by prefix.
                sink.mirror_private_apps.push("org.example.Slide".into());
            }
            Self::Public | Self::WarmSource => (),
        }
        Ok(config)
    }
}

#[derive(Clone, Copy)]
pub(super) enum Change {
    Copy,
    Reload(Style),
    Disconnected,
    Lock,
    LockedMirrorOnly,
}

pub(super) struct Probe {
    backend: Backend,
    waiting: Option<Change>,
    frame: Option<u64>,
    latest_copy: Option<u64>,
}

impl Probe {
    pub(super) fn new(backend: Backend) -> Self {
        Self {
            backend,
            waiting: Some(Change::Copy),
            frame: None,
            latest_copy: None,
        }
    }

    pub(super) fn begin(&mut self, session: &mut Session, change: Change) -> io::Result<()> {
        assert!(self.waiting.replace(change).is_none());
        // A copy can beat the client's request after its frame callback.
        // A reload or lock starts here and needs a strictly later receipt.
        if !matches!(change, Change::Copy) {
            self.frame = self.latest_copy;
        }
        match change {
            Change::Reload(style) => session.configure_graphics(style.config(self.backend)?)?,
            Change::Lock => assert!(session.request_lock()),
            // Removing the interactive connector does not require a second
            // flip on an already black, verified projector.
            Change::LockedMirrorOnly => self.frame = None,
            Change::Copy | Change::Disconnected => (),
        }
        Ok(())
    }

    pub(super) fn confirmed(&mut self, session: &mut Session) -> bool {
        let status = session.native_status().unwrap();
        assert_eq!(status.vulkan, self.backend == Backend::Lavapipe);
        assert!(
            status
                .outputs()
                .all(|o| o.drm_render.is_none() && !o.cross_device)
        );
        let Some(sink) = status.outputs().find(|o| o.mirror_of.is_some()) else {
            return false;
        };
        assert!(sink.workspace.is_none() && !sink.direct_active);
        assert!(session.workspace_output(sink.generation as usize).is_none());
        let source = status.outputs().find(|o| o.mirror_of.is_none());
        // A late copy between a checkpoint and a removal cannot serve as
        // the new black flip. Keep tracking it until the source leaves.
        if source.is_some() && sink.mirrored_frame.is_some() {
            self.latest_copy = sink.presented_frame;
        }
        let Some(change) = self.waiting else {
            return false;
        };
        let Some(frame) = sink.presented_frame else {
            return false;
        };
        if self.frame.is_some_and(|old| frame <= old) || !sink.signal.settled {
            return false;
        }
        assert_eq!(sink.signal.presented, Some(Encoding::Sdr));
        match change {
            Change::Disconnected => {
                if source.is_some() || sink.mirrored_frame.is_some() {
                    return false;
                }
                assert_eq!(status.outputs().count(), 1);
            }
            Change::LockedMirrorOnly => {
                if source.is_some() || !session.lock_covered() {
                    return false;
                }
                assert!(status.active && !session.locker_ready() && !session.portal_ready());
                assert!(sink.mirrored_frame.is_none());
            }
            Change::Lock => {
                if !session.lock_covered() {
                    return false;
                }
                assert!(sink.mirrored_frame.is_none() && !session.portal_ready());
            }
            Change::Copy | Change::Reload(_) => {
                let Some(source) = source else { return false };
                let Some(shown) = source.presented_frame else {
                    return false;
                };
                // An empty desktop may have nothing public to copy until
                // the first client maps. Every sampled image needs proof.
                if !source.signal.settled
                    || self.frame.is_some()
                        && (source.workspace.is_none()
                            || sink.mirrored_frame != Some((source.generation, shown)))
                {
                    return false;
                }
                assert!(source.mirrored_frame.is_none());
                assert!(
                    session
                        .workspace_output(source.generation as usize)
                        .is_some()
                );
                assert_eq!(sink.mirror_of, Some(source.connector));
                assert_eq!(
                    (source.signal.policy, sink.signal.policy),
                    (SignalPolicy::Auto, SignalPolicy::Hdr)
                );
                assert_eq!(source.signal.presented, Some(Encoding::Sdr));
                if status.vulkan {
                    assert_eq!(
                        session.export_generation(source.connector).unwrap(),
                        source.generation
                    );
                }
                if matches!(change, Change::Reload(Style::HideOnSink)) {
                    let connector = sink.connector.to_owned();
                    let denied = session.export_generation(&connector).unwrap_err().kind();
                    assert_ne!(
                        denied,
                        io::ErrorKind::WouldBlock,
                        "sink was only temporarily unavailable"
                    );
                    let error = session
                        .request_export(&connector)
                        .expect_err("sink admitted an export");
                    assert_eq!(error.kind(), denied);
                }
            }
        }
        self.frame = Some(frame);
        self.waiting = None;
        true
    }
}

fn wait(client: &mut XdgClient, event: impl Fn(&Window) -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !client.dispatch_until(deadline).unwrap().iter().any(&event) {}
}

fn open(socket: &Path, app: &str, source: &Output) -> XdgClient {
    let mut client = XdgClient::connect(socket, app).unwrap();
    client.set_app_id(app);
    wait(&mut client, |e| matches!(e, Window::Configure { .. }));
    assert_eq!(client.outputs().len(), 1);
    let head = client.outputs().values().next().unwrap();
    assert_eq!(head.mode, Some((source.width, source.height)));
    client
}

fn paint(client: &mut XdgClient, source: &Output, rgb: [u8; 3]) {
    client.ack_configure();
    let frame = client
        .commit_acked(source.width / 2, source.height, rgb)
        .unwrap();
    wait(client, |e| *e == Window::Frame(frame));
    assert_eq!(client.outputs().len(), 1);
}

// Sample inside each half-width SHM tile, away from the pointer and edges.
// No display calibration or target-only mask may enter an SDR source still.
fn capture(host: &Host, source: &Output) -> [[u8; 4]; 2] {
    let pixels = host.capture(source);
    let width = source.width as usize;
    [1, 3].map(|quarter| {
        pixels.as_chunks::<4>().0[source.height as usize / 2 * width + quarter * width / 4]
    })
}

pub(super) fn exercise(socket: &Path, host: &Host, backend: Backend) {
    let [source, sink] = outputs(host);
    assert_eq!(source.policy, SignalPolicy::Auto);
    assert_eq!(sink.policy, SignalPolicy::Hdr);
    assert_ne!(source.id, sink.id);
    let check = |change, name: &str| {
        host.mirror(change);
        checkpoint(&format!("{backend:?}-{name}"));
    };
    host.point(96.);
    let mut slides = open(socket, SLIDES, &source);
    let global = *slides.outputs().keys().next().unwrap();
    paint(&mut slides, &source, GREEN);
    let mut notes = open(socket, NOTES, &source);
    paint(&mut notes, &source, RED);
    check(Change::Copy, "cursor");
    // Reattach identical pixels after moving the source pointer. Its KMS
    // image must change; a duplicate of that framebuffer would change too.
    host.point(f64::from(source.width) / 4.);
    paint(&mut slides, &source, GREEN);
    check(Change::Copy, "public");
    let still = (backend == Backend::Lavapipe).then(|| capture(host, &source));
    if let Some(tiles) = still {
        assert!(tiles.iter().any(|[b, g, r, _]| r > g && r > b));
        assert!(tiles.iter().any(|[b, g, r, _]| g > r && g > b));
    }
    for (style, name) in [
        (Style::WarmSource, "warm-source"),
        (Style::WarmSink, "warm-sink"),
        (Style::CalibratedSink, "calibrated"),
        (Style::Public, "neutral"),
        (Style::HideOnSink, "local"),
    ] {
        check(Change::Reload(style), name);
        if let Some(plain) = still {
            assert!(
                capture(host, &source) == plain,
                "source capture changed at {name}"
            );
        }
    }

    // Only one tile is masked. Its next commit changes just the source;
    // the other tile still changes both physical displays.
    paint(&mut notes, &source, BLUE);
    check(Change::Copy, "notes");
    paint(&mut slides, &source, RED);
    check(Change::Copy, "slides");
    check(Change::Reload(Style::HideEverywhere), "global");
    if backend == Backend::Lavapipe {
        let tiles = capture(host, &source);
        assert!(tiles.contains(&[0, 0, 0, 255]));
        assert!(tiles.iter().any(|[b, g, r, _]| r > g && r > b));
    }
    paint(&mut notes, &source, GREEN);
    check(Change::Copy, "global-notes");
    check(Change::Reload(Style::Public), "restored");

    wait(&mut slides, |e| *e == Window::GlobalRemoved(global));
    assert!(slides.outputs().is_empty());
    check(Change::Disconnected, "offline");
    wait(
        &mut slides,
        |e| matches!(e, Window::OutputScale(id, 1) if *id != global),
    );
    let [survivor, replacement] = outputs(host);
    assert_eq!(survivor.id, sink.id);
    assert_ne!(replacement.id, source.id);
    assert_eq!(replacement.connector, source.connector);
    paint(&mut slides, &replacement, BLUE);
    check(Change::Copy, "recovered");
    paint(&mut slides, &replacement, GREEN);
    check(Change::Copy, "updated");
    let replacement_global = *slides.outputs().keys().next().unwrap();
    check(Change::Lock, "locked");
    wait(&mut slides, |e| {
        *e == Window::GlobalRemoved(replacement_global)
    });
    check(Change::LockedMirrorOnly, "mirror-only");
    wait(
        &mut slides,
        |e| matches!(e, Window::OutputScale(id, 1) if *id != replacement_global),
    );
    notes.close().unwrap();
    slides.close().unwrap();
    println!(
        "VKMS mirror: {backend:?} confirmed single desktop, isolated color and privacy, replug \
         and lock"
    );
}
