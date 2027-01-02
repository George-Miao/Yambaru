//! Guest only: the client may inspect the controller, never complete a flip.

use std::collections::{BTreeMap, VecDeque};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;
use std::{env, fs, io, thread};

use yambaru::next;
use yambaru_color::Calibration;
use yambaru_color_tests::monitor;
use yambaru_render::Target;
use yambaru_wayland::keyboard::{Action, Binding, Key, Modifiers, Profile, Trigger};
use yambaru_wayland::native::Config;
use yambaru_wayland::{
    DirectReason, Encoding, GraphicsConfig, OutputConfig, Session, SignalFailure, SignalPolicy,
    Temperature, TestInput,
};

use super::mirror::{Backend, Change, Probe, Style};

#[derive(Clone, Copy)]
pub(super) enum Scenario {
    Heads,
    Primary,
    Lease,
    Mirror(Backend),
}

const SOCKET: &str = "yambaru-0";

// The configfs device is named by nix/multihead.nix. The kernel assigns
// connector numbers, which need not start at 1 on this boot.
pub(super) fn display_config(direct: bool) -> io::Result<GraphicsConfig> {
    let mut ids = Vec::new();
    for card in fs::read_dir("/sys/bus/faux/devices/dual/drm")? {
        let card = card?;
        let prefix = format!("{}-Virtual-", card.file_name().to_str().unwrap());
        for connector in fs::read_dir(card.path())? {
            let connector = connector?;
            if let Some(id) = connector
                .file_name()
                .to_str()
                .unwrap()
                .strip_prefix(&prefix)
            {
                assert_eq!(
                    fs::read_to_string(connector.path().join("status"))?.trim(),
                    "connected"
                );
                ids.push(id.parse::<u32>().unwrap());
            }
        }
    }
    assert_eq!(ids.len(), 2);
    ids.sort_unstable();
    let mut config = GraphicsConfig::default();
    for (id, mode) in ids.into_iter().zip([SignalPolicy::Auto, SignalPolicy::Hdr]) {
        config.outputs.insert(
            format!("Virtual-{id}"),
            OutputConfig {
                mode,
                white_nits: 203,
                direct_scanout: direct,
                ..Default::default()
            },
        );
    }
    Ok(config)
}

#[derive(Debug)]
pub(super) struct Output {
    pub id: u64,
    pub drm_primary: (u32, u32),
    pub presented_frame: Option<u64>,
    pub connector: String,
    pub policy: SignalPolicy,
    pub width: i32,
    pub height: i32,
    pub refresh_mhz: u32,
    pub direct: bool,
    pub reason: Option<DirectReason>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Presented {
    pub target: Target,
    pub sent: Option<[u8; 4]>,
    pub allow_tearing: bool,
    pub reason: Option<DirectReason>,
    pub flags: u32,
}

enum Request {
    Inactive,
    Outputs,
    Presented(u64, Duration, u64),
    Motion(f64),
    Zoom(bool),
    Counter(bool),
    PauseAfterSubmit(usize),
    Resume,
    Retune,
    Tearing {
        connector: String,
        enabled: bool,
    },
    Calibrate {
        connector: String,
        enabled: bool,
        export: bool,
    },
    Profile {
        enabled: bool,
        private: bool,
        temperature: u16,
    },
    Capture(String),
    Mirror(Change),
    Lock(Option<UnixStream>),
    Standby,
}

enum Reply {
    Ready,
    Submitted(Target),
    PrimaryDisplayed(Duration, u64),
    Outputs(Vec<Output>),
    Presented(Option<Presented>),
    Export(Vec<u8>, Option<Presented>),
}

pub(super) struct Host {
    requests: async_channel::Sender<Request>,
    replies: mpsc::Receiver<Reply>,
}

impl Host {
    fn reply(&self) -> Reply {
        self.replies
            .recv_timeout(Duration::from_secs(15))
            .expect("VKMS session stalled")
    }

    pub fn point(&self, x: f64) {
        self.requests.try_send(Request::Motion(x)).unwrap();
        assert!(matches!(self.reply(), Reply::Ready));
    }

    pub fn configure(&self, enabled: bool, private: bool, temperature: u16) {
        self.requests
            .try_send(Request::Profile {
                enabled,
                private,
                temperature,
            })
            .unwrap();
        assert!(matches!(self.reply(), Reply::Ready));
    }

    pub fn allow_tearing(&self, output: &Output, enabled: bool) {
        self.requests
            .try_send(Request::Tearing {
                connector: output.connector.clone(),
                enabled,
            })
            .unwrap();
        assert!(matches!(self.reply(), Reply::Ready));
    }

    pub fn calibrate(&self, output: &Output, enabled: bool, inspect: impl FnOnce()) -> Presented {
        self.requests
            .try_send(Request::Calibrate {
                connector: output.connector.clone(),
                enabled,
                export: false,
            })
            .unwrap();
        let pending = self.observe_primary(output, inspect);
        let Reply::Presented(Some(flip)) = self.reply() else {
            unreachable!()
        };
        assert_eq!(flip.target, pending);
        flip
    }

    pub fn calibrate_and_capture(
        &self,
        output: &Output,
        inspect: impl FnOnce(),
    ) -> (Presented, Vec<u8>) {
        self.requests
            .try_send(Request::Calibrate {
                connector: output.connector.clone(),
                enabled: true,
                export: true,
            })
            .unwrap();
        let pending = self.observe_primary(output, inspect);
        let (pixels, replacement) = self.exported(output);
        let flip = replacement.unwrap();
        assert_eq!(flip.target, pending);
        (flip, pixels)
    }

    pub fn zoom(&self, enabled: bool) {
        self.requests.try_send(Request::Zoom(enabled)).unwrap();
        assert!(matches!(self.reply(), Reply::Ready));
    }

    pub fn counter(&self, show: bool) {
        self.requests.try_send(Request::Counter(show)).unwrap();
        assert!(matches!(self.reply(), Reply::Ready));
    }

    pub fn hold_primary(&self, output: &Output) {
        self.requests
            .try_send(Request::PauseAfterSubmit(output.id as usize))
            .unwrap();
        assert!(matches!(self.reply(), Reply::Ready));
    }

    pub fn observe_primary(&self, output: &Output, inspect: impl FnOnce()) -> Target {
        let Reply::Submitted(target) = self.reply() else {
            unreachable!()
        };
        assert_eq!(target.output, output.id);
        inspect();
        self.requests.try_send(Request::Resume).unwrap();
        target
    }

    pub fn retune_pending(&self, output: &Output, inspect: impl FnOnce(Duration, u64)) {
        let Reply::Submitted(target) = self.reply() else {
            unreachable!()
        };
        assert_eq!(target.output, output.id);
        self.requests.try_send(Request::Retune).unwrap();
        let Reply::PrimaryDisplayed(time, msc) = self.reply() else {
            unreachable!()
        };
        inspect(time, msc);
        self.requests.try_send(Request::Resume).unwrap();
        assert!(matches!(self.reply(), Reply::Ready));
    }

    pub fn mirror(&self, change: Change) {
        self.requests.try_send(Request::Mirror(change)).unwrap();
        assert!(matches!(self.reply(), Reply::Ready));
    }

    pub fn inactive(&self) {
        self.requests.try_send(Request::Inactive).unwrap();
        assert!(matches!(self.reply(), Reply::Ready));
    }

    pub fn lock(&self) {
        self.requests.try_send(Request::Lock(None)).unwrap();
        assert!(matches!(self.reply(), Reply::Ready));
    }

    pub fn locker(&self) -> UnixStream {
        let (server, client) = UnixStream::pair().unwrap();
        self.requests.try_send(Request::Lock(Some(server))).unwrap();
        assert!(matches!(self.reply(), Reply::Ready));
        client
    }

    pub fn arm_standby(&self) {
        self.requests.try_send(Request::Standby).unwrap();
        assert!(matches!(self.reply(), Reply::Ready));
    }

    pub fn capture(&self, output: &Output) -> Vec<u8> {
        self.requests
            .try_send(Request::Capture(output.connector.clone()))
            .unwrap();
        let (pixels, replacement) = self.exported(output);
        assert!(replacement.is_none());
        pixels
    }

    fn exported(&self, output: &Output) -> (Vec<u8>, Option<Presented>) {
        let Reply::Export(pixels, replacement) = self.reply() else {
            unreachable!()
        };
        assert_eq!(
            pixels.len(),
            output.width as usize * output.height as usize * 4
        );
        (pixels, replacement)
    }

    pub fn outputs(&self) -> Vec<Output> {
        self.requests.try_send(Request::Outputs).unwrap();
        let Reply::Outputs(outputs) = self.reply() else {
            unreachable!()
        };
        outputs
    }

    pub fn presented(&self, id: u64, time: Duration, sequence: u64) -> Presented {
        self.requests
            .try_send(Request::Presented(id, time, sequence))
            .unwrap();
        let Reply::Presented(flip) = self.reply() else {
            unreachable!()
        };
        flip.expect("client feedback has no matching observed KMS flip")
    }
}

pub(super) fn run(scenario: Scenario, test: impl FnOnce(&Path, &Host)) {
    assert_eq!(env::var("YAMBARU_RENDER_KVM").as_deref(), Ok("1"));
    assert_eq!(env::var("YAMBARU_RENDER_VKMS").as_deref(), Ok("1"));
    assert_eq!(env::var("LIBSEAT_BACKEND").as_deref(), Ok("logind"));
    let icd = env::var("YAMBARU_LAVAPIPE").unwrap();
    assert_eq!(env::var("VK_DRIVER_FILES").unwrap(), icd);
    assert!(icd.contains("lvp_icd") && !icd.contains(':'));
    let runtime = env::var_os("XDG_RUNTIME_DIR").unwrap();
    let socket = Path::new(&runtime).join(SOCKET);
    let (requests, commands) = async_channel::bounded(1);
    let (results, replies) = mpsc::sync_channel(1);
    thread::scope(|scope| {
        let server = scope.spawn(move || {
            yambaru::runtime().unwrap().block_on(async move {
                let mut session = match scenario {
                    Scenario::Heads => Session::bind_vkms(SOCKET, Config::default(), || {}),
                    Scenario::Mirror(Backend::Pixman) => {
                        Session::bind_desktop(SOCKET, Some("vkms"), Config::default(), || {})
                    }
                    Scenario::Primary | Scenario::Lease | Scenario::Mirror(Backend::Lavapipe) => {
                        Session::bind_vkms_desktop(SOCKET, Config::default(), || {})
                    }
                }
                .unwrap();
                if !matches!(scenario, Scenario::Heads) {
                    let profile = Profile {
                        bindings: Some(
                            [(63, Action::ZoomIn), (64, Action::ResetZoom)]
                                .into_iter()
                                .map(|(code, action)| Binding {
                                    key: Key::Code(code),
                                    modifiers: Modifiers::default(),
                                    action,
                                    trigger: Trigger::Press,
                                    cooldown_ms: 0,
                                    label: None,
                                })
                                .collect(),
                        ),
                        ..Profile::default()
                    };
                    session.install_keyboard(profile.prepare().unwrap());
                }
                let (config, probe) = match scenario {
                    Scenario::Mirror(backend) => {
                        (Style::Public.config(backend), Some(Probe::new(backend)))
                    }
                    Scenario::Primary | Scenario::Lease => (display_config(true), None),
                    Scenario::Heads => (display_config(false), None),
                };
                let mut config = config.unwrap();
                let heads = if matches!(scenario, Scenario::Lease) {
                    let (connector, _) = config
                        .outputs
                        .iter()
                        .find(|(_, out)| out.mode == SignalPolicy::Hdr)
                        .unwrap();
                    session.designate_vkms_lease(connector).unwrap();
                    config.drm_lease = true;
                    1
                } else {
                    2
                };
                session.configure_graphics(config).unwrap();
                let served = serve(&mut session, commands, results, probe, heads).await;
                let drained = session.drain().await;
                served.and(drained).unwrap();
            });
        });
        let host = Host { requests, replies };
        assert!(matches!(host.reply(), Reply::Ready));
        test(&socket, &host);
        drop(host);
        server.join().unwrap();
    });
    assert!(!socket.exists());
}

#[derive(Default)]
struct Observations {
    pending: BTreeMap<u64, (Target, [u8; 4])>,
    flips: VecDeque<(Duration, u64, Presented)>,
}

impl Observations {
    fn observe(&mut self, session: &Session) -> usize {
        let status = session.native_status().unwrap();
        assert!(status.vulkan);
        self.pending
            .retain(|id, _| status.outputs().any(|out| out.generation == *id));
        let mut active = 0;
        for out in status.outputs() {
            assert_eq!(out.driver, "vkms");
            assert!(!out.async_active, "VKMS reported an asynchronous flip");
            let signal = out.signal;
            assert_eq!(out.white_nits, 203);
            assert_eq!(signal.target, Encoding::Sdr);
            assert_eq!(signal.failure, Some(SignalFailure::Edid));
            assert_eq!(signal.peak_nits, None);
            assert_eq!(signal.link_bpc, None);
            assert_eq!(signal.errno, None);
            if session.locked() {
                // Lock withdraws the desktop receipt before replacing the
                // pixels. Only waking for unlock needs a fresh signal.
                if session.lock_interval().is_some() || signal.settled {
                    assert_eq!(signal.presented, Some(Encoding::Sdr));
                } else {
                    assert_eq!(signal.presented, None);
                    assert_eq!(out.presented_frame, None);
                }
                assert!(!out.direct_active);
                assert_eq!(out.direct_reason, Some(DirectReason::Locked));
                assert!(out.fps.is_none() && out.last_frame_us.is_none());
                continue;
            }
            assert_eq!(signal.presented, out.presented_frame.map(|_| Encoding::Sdr));
            let id = out.generation;
            if let Some((target, time, msc, flags)) = session.last_flip(id as usize) {
                active += 1;
                assert_eq!(out.presented_frame, Some(target.frame));
                assert_eq!(target.output, id);
                assert_eq!(flags, 0);
                let rendered = self
                    .pending
                    .get(&id)
                    .is_some_and(|(held, _)| *held == target);
                if rendered
                    || (out.direct_active
                        && !self.flips.iter().any(|(_, _, flip)| flip.target == target))
                {
                    assert_ne!(rendered, out.direct_active);
                    let sent = self.pending.remove(&id).map(|(_, sent)| sent);
                    if self.flips.len() == 32 {
                        self.flips.pop_front();
                    }
                    self.flips.push_back((
                        time,
                        msc,
                        Presented {
                            target,
                            sent,
                            flags,
                            reason: out.direct_reason,
                            allow_tearing: out.allow_tearing,
                        },
                    ));
                    eprintln!(
                        "vkms presented generation={id} connector={} frame={} revision={} \
                         time_ns={} msc={msc} primary={} reason={:?} signal={signal:?}",
                        out.connector,
                        target.frame,
                        target.revision,
                        time.as_nanos(),
                        out.direct_active,
                        out.direct_reason
                    );
                }
            }
            // This is a sample of the completed SDR resolve copied to the
            // submitted dumb buffer, not panel readback or evidence of a flip.
            if let Some(sample) = session.submission(id as usize, 88, 100) {
                self.pending.insert(id, sample);
            }
        }
        active
    }
}

// Hold the event loop, not KMS. The old DMA-BUF must retire under its
// own feedback before the reload can submit a new composited framebuffer.
async fn retune(
    session: &mut Session,
    pending: Target,
    commands: &async_channel::Receiver<Request>,
    replies: &mpsc::SyncSender<Reply>,
) -> io::Result<()> {
    let id = pending.output as usize;
    let before = session.native_status().unwrap();
    let output = before
        .outputs()
        .find(|out| out.generation == pending.output)
        .unwrap();
    let connector = output.connector.to_owned();
    assert_eq!(output.signal.policy, SignalPolicy::Auto);
    let peer = before
        .outputs()
        .find(|out| out.generation != pending.output)
        .unwrap()
        .generation;
    // Replace a deferred change before the old primary's flip. The last
    // request still needs a fresh modeset despite identical SDR encoding.
    for (policy, white) in [(SignalPolicy::Sdr, 180), (SignalPolicy::Hdr, 203)] {
        let mut config = display_config(true)?;
        let requested = config.outputs.get_mut(&connector).unwrap();
        requested.mode = policy;
        requested.white_nits = white;
        let epoch = session.portal_epoch();
        session.configure_graphics(config)?;
        // No event dispatch or replacement submission has happened yet.
        // Even a chooser or launch already in flight has lost its grant.
        assert_ne!(session.portal_epoch(), epoch);
        let status = session.native_status().unwrap();
        let head = status
            .outputs()
            .find(|out| out.connector == connector)
            .unwrap();
        assert_eq!(head.generation, pending.output);
        assert_eq!((head.signal.policy, head.white_nits), (policy, white));
        assert_eq!(head.signal.presented, Some(Encoding::Sdr));
        assert!(!head.signal.settled && !session.portal_ready());
        assert_eq!(
            session.export_generation(&connector).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert_eq!(session.pending_primary(id), Some(pending));
    }
    let mut displayed = false;
    let mut composed = None;
    while session.dispatch()? {
        let status = session.native_status().unwrap();
        let other = status.outputs().find(|out| out.generation == peer).unwrap();
        assert!(other.signal.settled && other.signal.presented == Some(Encoding::Sdr));
        let head = status
            .outputs()
            .find(|out| out.generation == pending.output)
            .unwrap();
        assert_eq!(
            (head.signal.policy, head.white_nits),
            (SignalPolicy::Hdr, 203)
        );
        let (done, time, msc, _) = session.last_flip(id).unwrap();
        if done == pending && !displayed {
            assert!(head.direct_active && !head.signal.settled);
            // The client must see the original frame and feedback, but not
            // a release, before we can process the composited flip.
            replies
                .try_send(Reply::PrimaryDisplayed(time, msc))
                .map_err(|_| io::ErrorKind::BrokenPipe)?;
            assert!(matches!(commands.recv().await, Ok(Request::Resume)));
            displayed = true;
        }
        if let Some((frame, _)) = session.submission(id, 88, 100) {
            assert!(displayed);
            composed = Some(frame);
        }
        if head.signal.settled {
            assert_eq!(Some(done), composed);
            assert!(done.frame > pending.frame && !head.direct_active);
            assert_eq!(head.signal.failure, Some(SignalFailure::Edid));
            assert_eq!(head.signal.presented, Some(Encoding::Sdr));
            assert_eq!(head.signal.link_bpc, None);
            assert_eq!(session.export_generation(&connector)?, pending.output);
            assert!(displayed);
            return Ok(());
        }
        next(
            session.ready(),
            session.deadline(),
            std::future::pending::<()>(),
        )
        .await?;
    }
    Err(io::ErrorKind::BrokenPipe.into())
}

async fn serve(
    session: &mut Session,
    commands: async_channel::Receiver<Request>,
    replies: mpsc::SyncSender<Reply>,
    mut probe: Option<Probe>,
    heads: usize,
) -> io::Result<()> {
    let mut observations = Observations::default();
    let mut ready = false;
    let mut command = None;
    let mut capture = None;
    let mut covering = false;
    let mut hold = None;
    let mut resolving = None;
    while session.dispatch()? {
        let active = match &mut probe {
            Some(probe) => probe.confirmed(session),
            None => observations.observe(session) == heads,
        };
        // The driver has accepted a real atomic update. Pause only the
        // event loop, after flushing clients and before handling its flip.
        if let Some(id) = hold
            && let Some(target) = session.pending_primary(id)
        {
            assert!(command.is_none());
            hold = None;
            if replies.try_send(Reply::Submitted(target)).is_err() {
                break;
            }
            let Ok(request) = commands.recv().await else {
                break;
            };
            match request {
                Request::Resume => (),
                Request::Retune => {
                    compio::time::timeout(
                        Duration::from_secs(8),
                        retune(session, target, &commands, &replies),
                    )
                    .await
                    .unwrap()?;
                    if replies.try_send(Reply::Ready).is_err() {
                        break;
                    }
                }
                _ => unreachable!("expected primary inspection"),
            }
            continue;
        }
        let reply = match command.take() {
            Some(Request::Motion(x)) => {
                session.input(TestInput::Motion(x, 96., 1));
                Some(Reply::Ready)
            }
            Some(Request::Profile {
                enabled,
                private,
                temperature,
            }) => {
                let mut config = display_config(enabled)?;
                for output in config.outputs.values_mut() {
                    output.temperature = Temperature::new(temperature).unwrap();
                }
                if private {
                    config.private_apps.push("plane-test".into());
                }
                session.configure_graphics(config)?;
                Some(Reply::Ready)
            }
            Some(Request::Tearing { connector, enabled }) => {
                let mut config = display_config(true)?;
                config.outputs.get_mut(&connector).unwrap().allow_tearing = enabled;
                session.configure_graphics(config)?;
                for out in session.native_status().unwrap().outputs() {
                    assert_eq!(out.allow_tearing, enabled && out.connector == connector);
                }
                Some(Reply::Ready)
            }
            Some(Request::Calibrate {
                connector,
                enabled,
                export,
            }) => {
                let status = session.native_status().unwrap();
                let head = status
                    .outputs()
                    .find(|out| out.connector == connector)
                    .unwrap();
                assert_eq!(head.direct_active, enabled);
                let id = head.generation;
                let previous = head.presented_frame.unwrap();
                assert!(!observations.pending.contains_key(&id));
                let mut config = display_config(true)?;
                config.outputs.get_mut(&connector).unwrap().calibration =
                    enabled.then(|| Calibration::from_icc(&monitor([1.0; 3])).unwrap());
                session.configure_graphics(config)?;
                if export {
                    // Both requests must precede the next desktop dispatch.
                    let permit = session.request_export(&connector)?;
                    capture = Some((connector, permit, None));
                }
                resolving = Some((id, previous, false));
                continue;
            }
            None if resolving.is_some() => {
                let (id, previous, paused) = resolving.unwrap();
                if !paused && let Some(&(target, _)) = observations.pending.get(&id) {
                    assert!(target.frame > previous);
                    resolving = Some((id, previous, true));
                    if replies.try_send(Reply::Submitted(target)).is_err() {
                        break;
                    }
                    assert!(matches!(commands.recv().await, Ok(Request::Resume)));
                    continue;
                }
                observations
                    .flips
                    .iter()
                    .find(|(_, _, flip)| flip.target.output == id && flip.target.frame > previous)
                    .and_then(|&(_, _, flip)| {
                        assert!(paused && flip.sent.is_some());
                        resolving = None;
                        if let Some((_, _, replacement)) = &mut capture {
                            *replacement = Some(flip);
                            None
                        } else {
                            Some(Reply::Presented(Some(flip)))
                        }
                    })
            }
            Some(Request::Zoom(enabled)) => {
                let code = if enabled { 63 } else { 64 };
                session.input(TestInput::Key(code, true, 2));
                session.input(TestInput::Key(code, false, 3));
                Some(Reply::Ready)
            }
            Some(Request::Counter(show)) => {
                session.set_show_fps(show);
                Some(Reply::Ready)
            }
            Some(Request::PauseAfterSubmit(id)) => {
                assert!(hold.is_none() && session.pending_primary(id).is_none());
                // Re-enabling direct scanout requests a composed refresh.
                // Let it flip before the client starts its two-refresh plane
                // offer. Only the subsequent direct submission is held.
                if session.metrics_ready() {
                    hold = Some(id);
                    Some(Reply::Ready)
                } else {
                    command = Some(Request::PauseAfterSubmit(id));
                    None
                }
            }
            Some(Request::Resume | Request::Retune) => unreachable!("no paused primary"),
            Some(Request::Mirror(change)) => {
                probe.as_mut().unwrap().begin(session, change)?;
                continue;
            }
            Some(Request::Inactive) => {
                let status = session.native_status().unwrap();
                if !status.active && status.outputs().next().is_none() {
                    Some(Reply::Ready)
                } else {
                    command = Some(Request::Inactive);
                    None
                }
            }
            Some(Request::Lock(locker)) => {
                if let Some(stream) = locker {
                    session.admit_locker(stream)?;
                } else {
                    assert!(session.request_lock());
                }
                covering = true;
                continue;
            }
            Some(Request::Standby) => {
                assert!(session.lock_covered());
                session.set_lock_display_off(Some(Duration::from_secs(1)))?;
                if replies.try_send(Reply::Ready).is_err() {
                    break;
                }
                // Dispatch once to start the countdown under confirmed cover.
                continue;
            }
            None if covering && session.lock_covered() => {
                assert!(!session.portal_ready());
                for output in session.native_status().unwrap().outputs() {
                    assert_eq!(
                        session
                            .export_generation(output.connector)
                            .unwrap_err()
                            .kind(),
                        io::ErrorKind::PermissionDenied
                    );
                }
                covering = false;
                Some(Reply::Ready)
            }
            Some(Request::Capture(connector)) => {
                let permit = session.request_export(&connector)?;
                capture = Some((connector, permit, None));
                continue;
            }
            None if capture.is_some() => session.take_export().map(|result| {
                let (connector, _permit, replacement) = capture.take().unwrap();
                let status = session.native_status().unwrap();
                let output = status
                    .outputs()
                    .find(|out| out.connector == connector)
                    .unwrap();
                assert!(
                    !output.direct_active,
                    "export beat the composited replacement"
                );
                Reply::Export(result.unwrap().bgra, replacement)
            }),
            None if active && (!ready || probe.is_some()) => {
                ready = true;
                Some(Reply::Ready)
            }
            Some(Request::Outputs) => Some(Reply::Outputs(
                session
                    .native_status()
                    .unwrap()
                    .outputs()
                    .map(|out| Output {
                        id: out.generation,
                        drm_primary: out.drm_primary,
                        presented_frame: out.presented_frame,
                        connector: out.connector.to_owned(),
                        policy: out.signal.policy,
                        width: out.width,
                        height: out.height,
                        refresh_mhz: out.refresh_mhz,
                        direct: out.direct_active,
                        reason: out.direct_reason,
                    })
                    .collect(),
            )),
            Some(Request::Presented(id, time, sequence)) => Some(Reply::Presented(
                observations.flips.iter().find_map(|&(stamp, msc, frame)| {
                    (stamp == time && msc == sequence && frame.target.output == id).then_some(frame)
                }),
            )),
            None => None,
        };
        if let Some(reply) = reply
            && replies.try_send(reply).is_err()
        {
            break;
        }
        if let Some(request) = next(session.ready(), session.deadline(), commands.recv()).await? {
            let Ok(request) = request else { break };
            command = Some(request);
        }
    }
    Ok(())
}
