mod process;
#[cfg(test)]
mod tests;

use std::future::pending;
use std::io::{IoSliceMut, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};
use std::{env, io, mem};

use compio::runtime::fd::PollFd;
use compio::time::{sleep_until, timeout};
use futures_lite::future::{or, zip};
use process::{Channel, Process};
use rustix::fs::{OFlags, fcntl_getfl};
use rustix::net::{
    AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SocketType,
    recvmsg, sockopt,
};
use yambaru_wayland::Session;

use super::prepare;

const FIRST_RETRY: Duration = Duration::from_millis(250);
const MAX_RETRY: Duration = Duration::from_secs(8);
const STARTUP: Duration = Duration::from_secs(10);

/// Each opted-in service owns a private channel and its own retry clock.
/// The ordinary frontend gets one non-replacing launch for the entire login.
pub(in crate::native) struct Portal {
    display: Box<str>,
    capture: Option<Broker>,
    shortcuts: Option<Broker>,
    frontend: &'static Path,
    desktop: Process,
}

#[derive(Clone, Copy)]
enum Kind {
    Capture,
    Shortcuts,
}

struct Broker {
    kind: Kind,
    program: &'static Path,
    process: Process,
    state: State,
    epoch: Option<u64>,
    delay: Duration,
}

enum State {
    Idle,
    Starting,
    Started {
        socket: Option<UnixStream>,
        control: PollFd<UnixStream>,
        deadline: Instant,
    },
    Serving {
        control: PollFd<UnixStream>,
        since: Instant,
        offer: Option<OwnedFd>,
    },
    Failed,
    Revoked,
    Retry(Instant),
}

enum Change {
    None,
    Start,
    Admit(UnixStream),
    Chooser(UnixStream),
    Revoke,
}

struct Programs {
    capture: Option<&'static Path>,
    shortcuts: Option<&'static Path>,
    frontend: &'static Path,
}

impl Programs {
    fn packaged(screencast: bool, global_shortcuts: bool) -> io::Result<Option<Self>> {
        Self::new(
            screencast,
            global_shortcuts,
            option_env!("YAMBARU_PORTAL"),
            option_env!("YAMBARU_SHORTCUT_PORTAL"),
            option_env!("YAMBARU_PORTAL_FRONTEND"),
        )
    }

    fn new(
        screencast: bool,
        global_shortcuts: bool,
        capture: Option<&'static str>,
        shortcuts: Option<&'static str>,
        frontend: Option<&'static str>,
    ) -> io::Result<Option<Self>> {
        if !screencast && !global_shortcuts {
            return Ok(None);
        }
        let feature = if screencast {
            "screencast"
        } else {
            "global_shortcuts"
        };
        Ok(Some(Self {
            capture: screencast
                .then(|| package(capture, "screencast"))
                .transpose()?,
            shortcuts: global_shortcuts
                .then(|| package(shortcuts, "global_shortcuts"))
                .transpose()?,
            frontend: package(frontend, feature)?,
        }))
    }
}

impl Portal {
    pub(in crate::native) fn check_support(
        screencast: bool,
        global_shortcuts: bool,
    ) -> io::Result<()> {
        Programs::packaged(screencast, global_shortcuts).map(|_| ())
    }

    pub(in crate::native) fn new(
        display: &str,
        screencast: bool,
        global_shortcuts: bool,
    ) -> io::Result<Option<Self>> {
        Ok(Programs::packaged(screencast, global_shortcuts)?
            .map(|programs| Self::configured(display, programs)))
    }

    fn configured(display: &str, programs: Programs) -> Self {
        Self {
            display: display.into(),
            capture: programs
                .capture
                .map(|path| Broker::new(Kind::Capture, path)),
            shortcuts: programs
                .shortcuts
                .map(|path| Broker::new(Kind::Shortcuts, path)),
            frontend: programs.frontend,
            desktop: Process::Idle,
        }
    }

    pub(in crate::native) fn sync(&mut self, session: &mut Session) {
        if let Some(capture) = &mut self.capture {
            capture.sync_capture(&self.display, session);
        }
        if let Some(shortcuts) = &mut self.shortcuts {
            if matches!(shortcuts.state, State::Idle) {
                shortcuts.start(shortcut_command(shortcuts.program));
            }
            if let Some(grant) = shortcuts.publish(session.global_shortcuts_epoch()) {
                session.offer_global_shortcuts(grant);
            }
            self.revoke_exited(session);
        }
        if self.needs_frontend() {
            self.desktop = Process::frontend(self.frontend_command(self.frontend));
        }
    }

    fn needs_frontend(&self) -> bool {
        matches!(self.desktop, Process::Idle)
            && (self.capture.as_ref().is_some_and(Broker::serving)
                || self.shortcuts.as_ref().is_some_and(Broker::serving))
    }

    fn frontend_command(&self, path: &Path) -> Command {
        let mut frontend = command(&self.display, path, true);
        if self.capture.is_some() {
            frontend.env("YAMBARU_SCREENCAST", "1");
        }
        if self.shortcuts.is_some() {
            frontend.env("YAMBARU_GLOBAL_SHORTCUTS", "1");
        }
        frontend
    }

    // A lost broker must withdraw its grants before another input dispatch,
    // even when its grant socket is still open.
    pub(in crate::native) fn revoke_exited(&mut self, session: &mut Session) {
        if let Some(shortcuts) = &mut self.shortcuts
            && matches!(shortcuts.state, State::Failed)
        {
            session.revoke_global_shortcuts();
            shortcuts.revoke();
        }
    }

    pub(in crate::native) async fn wait(&mut self) {
        let frontend = async { drop(self.desktop.wait().await) };
        let shortcuts = Broker::wait(self.shortcuts.as_mut());
        let capture = Broker::wait(self.capture.as_mut());
        or(shortcuts, or(capture, frontend)).await;
    }

    pub(in crate::native) async fn settle(self, session: &mut Session) -> io::Result<()> {
        if self.shortcuts.is_some() {
            session.revoke_global_shortcuts();
        }
        if self.capture.is_some() && session.portal_attached() {
            session.portal_exited();
        }
        self.shutdown().await
    }

    async fn shutdown(self) -> io::Result<()> {
        // Keep the frontend alive until it has relayed any final release
        // and Closed. A hung child still gets the normal bounded teardown.
        let (shortcuts, capture) =
            zip(Broker::settle(self.shortcuts), Broker::settle(self.capture)).await;
        shortcuts.and(capture).and(self.desktop.settle().await)
    }
}

impl Broker {
    fn new(kind: Kind, program: &'static Path) -> Self {
        Self {
            kind,
            program,
            process: Process::Idle,
            state: State::Idle,
            epoch: None,
            delay: Duration::ZERO,
        }
    }

    fn start(&mut self, command: Command) {
        self.state = State::Starting;
        self.process = Process::broker(command, self.kind);
    }

    fn serving(&self) -> bool {
        // Capture binds its epoch before exec. Shortcuts must first receive
        // the initial stamp, even when it is zero.
        self.epoch.is_some() && matches!(self.state, State::Serving { .. })
    }

    // No grant can cross a stop, lock or reload. A queued descriptor can
    // still arrive later, so the session also checks the stamp on the grant.
    fn publish(&mut self, epoch: u64) -> Option<OwnedFd> {
        // Send the first policy before the child claims its D-Bus name.
        if self.epoch != Some(epoch) {
            let control = match &mut self.state {
                State::Started { control, .. } => control,
                State::Serving { control, offer, .. } => {
                    *offer = None;
                    control
                }
                _ => return None,
            };
            if !matches!((&**control).write(&epoch.to_ne_bytes()), Ok(8)) {
                self.state = State::Failed;
            } else {
                self.epoch = Some(epoch);
            }
            return None;
        }
        match &mut self.state {
            State::Serving { offer, .. } => offer.take(),
            _ => None,
        }
    }

    fn sync_capture(&mut self, display: &str, session: &mut Session) {
        match self.reconcile(
            session.portal_ready(),
            session.portal_epoch(),
            session.portal_attached(),
        ) {
            Change::None => (),
            Change::Start => self.start(command(display, self.program, false)),
            Change::Admit(socket) => {
                if session.admit_portal(socket).is_err() {
                    self.revoke();
                }
            }
            Change::Chooser(socket) => {
                if session.admit_portal_chooser(socket).is_err() {
                    self.revoke();
                    session.portal_exited();
                }
            }
            Change::Revoke => session.portal_exited(),
        }
        if let Some(stream) = session.take_sharing_switch()
            && !self.switch(stream)
        {
            session.portal_exited();
        }
    }

    fn switch(&mut self, stream: u32) -> bool {
        let State::Serving { control, .. } = &self.state else {
            return false;
        };
        // Never finish a short write on a later turn, or retry a stale
        // command on a replacement broker. Lose the authority instead.
        if matches!((&**control).write(&stream.to_ne_bytes()), Ok(4)) {
            return true;
        }
        self.revoke();
        false
    }

    // Called after dispatch, never from the wake future. An epoch change
    // invalidates even a successful exec that raced stop and immediate resume.
    fn reconcile(&mut self, ready: bool, epoch: u64, attached: bool) -> Change {
        let current = ready && self.epoch == Some(epoch);
        let failed = matches!(self.state, State::Failed);
        match &mut self.state {
            State::Idle if ready && !attached => {
                self.epoch = Some(epoch);
                return Change::Start;
            }
            State::Starting if !current => self.revoke(),
            State::Started { socket, .. } if socket.is_some() => {
                if current && !attached {
                    return Change::Admit(socket.take().unwrap());
                }
                self.revoke();
            }
            State::Started { .. } | State::Serving { .. } | State::Failed
                if !current || !attached || failed =>
            {
                self.revoke();
                if attached {
                    return Change::Revoke;
                }
            }
            State::Serving { offer, .. } if offer.is_some() => {
                return Change::Chooser(UnixStream::from(offer.take().unwrap()));
            }
            _ => (),
        }
        Change::None
    }

    fn revoke(&mut self) {
        if let State::Serving { since, .. } = self.state
            && since.elapsed() >= MAX_RETRY
        {
            self.delay = Duration::ZERO;
        }
        self.state = State::Revoked;
        self.epoch = None;
        if self.process.stop().is_err() {
            eprintln!("yambaru: cannot terminate desktop portal process");
        }
        if matches!(self.process, Process::Finished) {
            self.delay = (self.delay * 2).clamp(FIRST_RETRY, MAX_RETRY);
            self.state = State::Retry(Instant::now() + self.delay);
        }
    }

    async fn settle(broker: Option<Self>) -> io::Result<()> {
        let Some(mut broker) = broker else {
            return Ok(());
        };
        let drain =
            matches!(broker.kind, Kind::Shortcuts) && matches!(broker.state, State::Serving { .. });
        // Closing the control channel requests a graceful, non-restarting
        // exit. Only a serving shortcut broker can have held actions.
        drop(broker.state);
        if drain {
            let _ = timeout(Duration::from_secs(1), broker.process.wait()).await;
        }
        broker.process.settle().await
    }

    async fn wait(broker: Option<&mut Self>) {
        let Some(broker) = broker else {
            return pending().await;
        };
        broker.watch().await;
    }

    async fn watch(&mut self) {
        enum Wake {
            Broker(Option<Channel>),
            Ready(bool),
            Offer(Option<OwnedFd>),
            Retry,
        }
        let status = async {
            match &self.state {
                State::Started {
                    socket: None,
                    control,
                    deadline,
                } => {
                    let signal = async {
                        let mut byte = [0];
                        control.read_ready().await.is_ok()
                            && matches!((&**control).read(&mut byte), Ok(1))
                            && byte == *b"1"
                    };
                    let expiry = async {
                        sleep_until(*deadline).await;
                        false
                    };
                    Wake::Ready(or(signal, expiry).await)
                }
                State::Serving {
                    control,
                    offer: None,
                    ..
                } => {
                    let offer = async {
                        control.read_ready().await.ok()?;
                        receive(control, self.kind)
                    };
                    Wake::Offer(offer.await)
                }
                State::Retry(deadline) => {
                    sleep_until(*deadline).await;
                    Wake::Retry
                }
                _ => pending().await,
            }
        };
        let broker = async { Wake::Broker(self.process.wait().await) };
        match or(broker, status).await {
            Wake::Retry => self.state = State::Idle,
            Wake::Ready(true) => {
                let State::Started { control, .. } = mem::replace(&mut self.state, State::Failed)
                else {
                    unreachable!("only an admitted broker can signal readiness")
                };
                self.state = State::Serving {
                    control,
                    since: Instant::now(),
                    offer: None,
                };
            }
            Wake::Offer(Some(socket)) => {
                let State::Serving { offer, .. } = &mut self.state else {
                    unreachable!("only the serving broker can send an offer")
                };
                *offer = Some(socket);
            }
            Wake::Broker(_) if matches!(self.state, State::Revoked) => self.revoke(),
            Wake::Broker(Some(Channel { socket, control })) => {
                self.state = match PollFd::new(control) {
                    Ok(control) => State::Started {
                        socket,
                        control,
                        deadline: Instant::now() + STARTUP,
                    },
                    Err(_) => State::Failed,
                };
            }
            Wake::Ready(false) | Wake::Offer(None) | Wake::Broker(None) => {
                self.state = State::Failed;
            }
        }
    }
}

fn shortcut_command(executable: &Path) -> Command {
    let mut command = Command::new(executable);
    command.env_clear();
    inherit(
        &mut command,
        &["XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"],
    );
    prepare(&mut command);
    command
}

fn command(display: &str, executable: &Path, ordinary: bool) -> Command {
    let mut command = Command::new(executable);
    command
        .env_clear()
        .env("WAYLAND_DISPLAY", display)
        .env("XDG_SESSION_TYPE", "wayland")
        .env("XDG_CURRENT_DESKTOP", "Yambaru")
        .env("XDG_SESSION_DESKTOP", "yambaru");
    inherit(
        &mut command,
        &[
            "XDG_RUNTIME_DIR",
            "DBUS_SESSION_BUS_ADDRESS",
            "HOME",
            "LANG",
        ],
    );
    if ordinary {
        inherit(
            &mut command,
            &[
                "XDG_DATA_HOME",
                "XDG_DATA_DIRS",
                "XDG_CONFIG_HOME",
                "XDG_CONFIG_DIRS",
                "PATH",
            ],
        );
    }
    prepare(&mut command);
    command
}

fn package(path: Option<&'static str>, feature: &str) -> io::Result<&'static Path> {
    path.map(Path::new)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                format!("desktop.{feature} requires the packaged portal support"),
            )
        })
}

fn inherit(command: &mut Command, names: &[&str]) {
    for name in names {
        if let Some(value) = env::var_os(name) {
            command.env(name, value);
        }
    }
}

// Each broker can introduce only its own kind of peer. A grant is a packet
// socket, not a display connection; preserve both packet boundaries and flags.
fn receive(control: &UnixStream, kind: Kind) -> Option<OwnedFd> {
    let mut tag = [0];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut ancillary = RecvAncillaryBuffer::new(&mut space);
    let msg = recvmsg(
        control,
        &mut [IoSliceMut::new(&mut tag)],
        &mut ancillary,
        RecvFlags::CMSG_CLOEXEC,
    )
    .ok()?;
    if msg.bytes != 1 || msg.flags.contains(ReturnFlags::CTRUNC) {
        return None;
    }
    let mut messages = ancillary.drain();
    let RecvAncillaryMessage::ScmRights(mut fds) = messages.next()? else {
        return None;
    };
    let socket = fds.next()?;
    if fds.next().is_some() || messages.next().is_some() {
        return None;
    }
    let ty = match (kind, tag[0]) {
        (Kind::Capture, b'C') => SocketType::STREAM,
        (Kind::Shortcuts, b'G') if fcntl_getfl(&socket).ok()?.contains(OFlags::NONBLOCK) => {
            SocketType::SEQPACKET
        }
        _ => return None,
    };
    (sockopt::socket_domain(&socket).ok()? == AddressFamily::UNIX
        && sockopt::socket_type(&socket).ok()? == ty)
        .then_some(socket)
}
