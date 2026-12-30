mod process;
#[cfg(test)]
mod tests;

use std::future::pending;
use std::io::{IoSliceMut, Read, Write};
use std::mem::MaybeUninit;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};
use std::{env, io, mem};

use compio::runtime::fd::PollFd;
use compio::time::sleep_until;
use futures_lite::future::{or, zip};
use process::{Channel, Process};
use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, recvmsg};
use yambaru_wayland::Session;

use super::prepare;

const FIRST_RETRY: Duration = Duration::from_millis(250);
const MAX_RETRY: Duration = Duration::from_secs(8);
const STARTUP: Duration = Duration::from_secs(10);

/// Only the broker has a private connection. It is replaced on revocation;
/// the ordinary frontend gets one non-replacing launch for the entire login.
pub(in crate::native) struct Portal {
    display: Box<str>,
    programs: Programs,
    backend: Process,
    desktop: Process,
    state: State,
    epoch: u64,
    delay: Duration,
}

enum State {
    Idle,
    Starting,
    Pending(Option<Channel>),
    Admitted {
        control: PollFd<UnixStream>,
        deadline: Instant,
    },
    Serving {
        control: PollFd<UnixStream>,
        since: Instant,
        chooser: Option<UnixStream>,
    },
    Failed,
    Revoked,
    Retry(Instant),
}

enum Change {
    None,
    Start,
    Frontend,
    Admit(UnixStream),
    Chooser(UnixStream),
    Revoke,
}

struct Programs {
    broker: &'static Path,
    frontend: &'static Path,
}

impl Programs {
    fn packaged() -> io::Result<Self> {
        Self::new(
            option_env!("YAMBARU_PORTAL"),
            option_env!("YAMBARU_PORTAL_FRONTEND"),
        )
    }

    fn new(broker: Option<&'static str>, frontend: Option<&'static str>) -> io::Result<Self> {
        Ok(Self {
            broker: package(broker)?,
            frontend: package(frontend)?,
        })
    }
}

impl Portal {
    pub(in crate::native) fn check_support() -> io::Result<()> {
        Programs::packaged().map(|_| ())
    }

    pub(in crate::native) fn new(display: &str) -> io::Result<Self> {
        Ok(Self::configured(display, Programs::packaged()?))
    }

    fn configured(display: &str, programs: Programs) -> Self {
        Self {
            display: display.into(),
            programs,
            backend: Process::Idle,
            desktop: Process::Idle,
            state: State::Idle,
            epoch: 0,
            delay: Duration::ZERO,
        }
    }

    pub(in crate::native) fn sync(&mut self, session: &mut Session) {
        match self.reconcile(
            session.portal_ready(),
            session.portal_epoch(),
            session.portal_attached(),
        ) {
            Change::None => (),
            Change::Start => {
                self.backend = Process::broker(self.command(self.programs.broker, false))
            }
            Change::Frontend => {
                self.desktop = Process::frontend(self.command(self.programs.frontend, true))
            }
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
        let current = ready && self.epoch == epoch;
        let failed = matches!(self.state, State::Failed);
        match &mut self.state {
            State::Idle if ready && !attached => {
                self.epoch = epoch;
                self.state = State::Starting;
                return Change::Start;
            }
            State::Starting if !current => self.revoke(),
            State::Pending(_) if !current || attached => self.revoke(),
            State::Pending(channel) => {
                let Channel { socket, control } = channel.take().expect("unclaimed broker");
                if let Ok(control) = PollFd::new(control) {
                    self.state = State::Admitted {
                        control,
                        deadline: Instant::now() + STARTUP,
                    };
                    return Change::Admit(socket);
                }
                self.revoke();
            }
            State::Admitted { .. } | State::Serving { .. } | State::Failed
                if !current || !attached || failed =>
            {
                self.revoke();
                if attached {
                    return Change::Revoke;
                }
            }
            State::Serving { chooser, .. } if chooser.is_some() => {
                return Change::Chooser(chooser.take().unwrap());
            }
            State::Serving { .. } if matches!(self.desktop, Process::Idle) => {
                // Never pass WAYLAND_SOCKET, a bus replacement option or a
                // service-manager activation environment to the frontend.
                return Change::Frontend;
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
        if self.backend.stop().is_err() {
            eprintln!("yambaru: cannot terminate desktop portal process");
        }
        if matches!(self.backend, Process::Finished) {
            self.delay = (self.delay * 2).clamp(FIRST_RETRY, MAX_RETRY);
            self.state = State::Retry(Instant::now() + self.delay);
        }
    }

    pub(in crate::native) async fn wait(&mut self) {
        enum Wake {
            Broker(Option<Channel>),
            Frontend,
            Ready(bool),
            Chooser(Option<UnixStream>),
            Retry,
        }
        let status = async {
            match &self.state {
                State::Admitted { control, deadline } => {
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
                    chooser: None,
                    ..
                } => {
                    let dialog = async {
                        control.read_ready().await.ok()?;
                        receive_chooser(control)
                    };
                    Wake::Chooser(dialog.await)
                }
                State::Retry(deadline) => {
                    sleep_until(*deadline).await;
                    Wake::Retry
                }
                _ => pending().await,
            }
        };
        let broker = async { Wake::Broker(self.backend.wait().await) };
        let frontend = async {
            drop(self.desktop.wait().await);
            Wake::Frontend
        };
        let wake = or(broker, or(status, frontend)).await;
        match wake {
            Wake::Frontend => (),
            Wake::Retry => self.state = State::Idle,
            Wake::Ready(true) => {
                let State::Admitted { control, .. } = mem::replace(&mut self.state, State::Failed)
                else {
                    unreachable!("only an admitted broker can signal readiness")
                };
                self.state = State::Serving {
                    control,
                    since: Instant::now(),
                    chooser: None,
                };
            }
            Wake::Chooser(Some(socket)) => {
                let State::Serving { chooser, .. } = &mut self.state else {
                    unreachable!("only the serving broker can send a chooser")
                };
                *chooser = Some(socket);
            }
            Wake::Ready(false) | Wake::Chooser(None) => self.state = State::Failed,
            Wake::Broker(_) if matches!(self.state, State::Revoked) => self.revoke(),
            Wake::Broker(Some(channel)) => self.state = State::Pending(Some(channel)),
            Wake::Broker(None) if matches!(self.state, State::Starting) => self.revoke(),
            Wake::Broker(None) => self.state = State::Failed,
        }
    }

    fn command(&self, executable: &Path, ordinary: bool) -> Command {
        let mut command = Command::new(executable);
        command
            .env_clear()
            .env("WAYLAND_DISPLAY", &*self.display)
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

    pub(in crate::native) async fn settle(self, session: &mut Session) -> io::Result<()> {
        if session.portal_attached() {
            session.portal_exited();
        }
        self.shutdown().await
    }

    async fn shutdown(self) -> io::Result<()> {
        drop(self.state);
        let (broker, frontend) = zip(self.backend.settle(), self.desktop.settle()).await;
        broker.and(frontend)
    }
}

fn package(path: Option<&'static str>) -> io::Result<&'static Path> {
    path.map(Path::new)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "desktop.screencast requires the packaged portal support",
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

// The readiness socket stays private to this broker. Each approval dialog
// gets a fresh display connection, never the broker's capture connection.
fn receive_chooser(control: &UnixStream) -> Option<UnixStream> {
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
    if msg.bytes != 1 || tag != *b"C" || msg.flags.contains(ReturnFlags::CTRUNC) {
        return None;
    }
    let mut messages = ancillary.drain();
    let RecvAncillaryMessage::ScmRights(mut fds) = messages.next()? else {
        return None;
    };
    let socket = fds.next()?;
    (fds.next().is_none() && messages.next().is_none()).then(|| UnixStream::from(socket))
}
