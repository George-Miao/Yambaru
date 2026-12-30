mod display;
#[cfg(test)]
mod tests;

use std::future::pending;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixListener;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::sync::Arc;
use std::time::{Duration, Instant};

use compio::runtime::fd::PollFd;
use compio::runtime::{JoinHandle, spawn_blocking};
use compio::time::{sleep_until, timeout};
pub(super) use display::ClientEnv;
use display::Display;
use futures_lite::future::or;
use rustix::fs::{Access, access};
use rustix::io::{Errno, FdFlags, fcntl_setfd};
use rustix::process::{Signal, pidfd_send_signal};

use super::{exited, monitor, prepare};

const FIRST_RETRY: Duration = Duration::from_millis(250);
const MAX_RETRY: Duration = Duration::from_secs(8);
const GRACE: Duration = Duration::from_millis(500);

/// Keep the display reservation across satellite exits. Only the satellite
/// gets the listeners; ordinary clients get a copy of the connection settings.
pub(in crate::native) struct Xwayland {
    state: State,
    display: Arc<Display>,
    socket: Box<str>,
    program: PathBuf,
    active: bool,
    delay: Duration,
}

enum State {
    Listening([PollFd<UnixListener>; 2]),
    Requested,
    Starting(JoinHandle<io::Result<Child>>),
    Running(Satellite),
    Retry(Instant),
}

struct Satellite {
    child: Child,
    ready: Option<PollFd<OwnedFd>>,
    started: Instant,
}

impl Xwayland {
    // A satellite presents several X11 clients through one native peer.
    // Do not approve it by WM_CLASS, even while exec is still in flight.
    pub(in crate::native) fn independent(&self, pid: u32) -> bool {
        match &self.state {
            State::Starting(_) => false,
            State::Running(satellite) => satellite.child.id() != pid,
            _ => true,
        }
    }

    pub(in crate::native) fn check_support() -> io::Result<()> {
        packaged().map(|_| ())
    }

    pub(in crate::native) async fn new(socket: &str) -> io::Result<Self> {
        let program = packaged()?;
        let display = spawn_blocking(move || {
            if !program.is_file() || access(program, Access::EXEC_OK).is_err() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    "packaged xwayland-satellite is unavailable",
                ));
            }
            Display::reserve()
        })
        .await
        .map_err(|_| io::Error::other("X11 reservation worker failed"))??;
        Self::bind(socket, program.to_owned(), display)
    }

    fn bind(socket: &str, program: PathBuf, display: Display) -> io::Result<Self> {
        Ok(Self {
            state: listen(&display)?,
            display: Arc::new(display),
            socket: socket.into(),
            program,
            active: false,
            delay: Duration::ZERO,
        })
    }

    pub(super) fn clients(&self) -> ClientEnv {
        self.display.clients()
    }

    /// Dispatch may have suspended or locked the desktop in the same turn as
    /// a connection. Do not act on readiness until that dispatch completes.
    pub(in crate::native) fn sync(&mut self, active: bool) {
        self.active = active;
        if active && matches!(self.state, State::Requested) {
            self.start(self.command(&self.program));
        }
    }

    fn command(&self, path: &Path) -> Command {
        let runtime = self
            .display
            .authority()
            .parent()
            .expect("authority is in the runtime directory");
        let mut command = Command::new(path);
        command
            .env_clear()
            .env("WAYLAND_DISPLAY", &*self.socket)
            .env("XDG_RUNTIME_DIR", runtime);
        prepare(&mut command);
        command
    }

    fn start(&mut self, command: Command) {
        let display = self.display.clone();
        self.state = State::Starting(spawn_blocking(move || launch(command, display)));
    }

    /// Each wait can lose the race with any other display source. Keep the
    /// registrations, exec, direct child and retry deadline in the supervisor.
    pub(in crate::native) async fn wait(&mut self) -> io::Result<()> {
        self.state = match &mut self.state {
            State::Listening([local, file]) if self.active => {
                or(local.accept_ready(), file.accept_ready()).await?;
                State::Requested
            }
            State::Listening(_) | State::Requested => return pending().await,
            State::Starting(task) => match Satellite::started(task).await {
                Some(child) => State::Running(child),
                None => self.retry(),
            },
            State::Running(child) => {
                let status = child.wait().await?;
                if !status.success() {
                    eprintln!("yambaru: xwayland-satellite exited: {status}");
                }
                if child.started.elapsed() >= MAX_RETRY {
                    self.delay = Duration::ZERO;
                }
                // Even a successful early exit can leave the original client
                // queued. Never immediately restart on the same connection.
                self.retry()
            }
            State::Retry(deadline) => {
                sleep_until(*deadline).await;
                match listen(&self.display) {
                    Ok(state) => state,
                    Err(error) => {
                        eprintln!("yambaru: cannot rearm X11 listeners: {}", error.kind());
                        self.retry()
                    }
                }
            }
        };
        Ok(())
    }

    fn retry(&mut self) -> State {
        self.delay = (self.delay * 2).clamp(FIRST_RETRY, MAX_RETRY);
        State::Retry(Instant::now() + self.delay)
    }

    pub(in crate::native) async fn settle(self) -> io::Result<()> {
        // A blocking exec is not cancelled by dropping its join handle. Keep
        // the reservation until even a late successful exec has been reaped.
        let child = match self.state {
            State::Starting(mut task) => Satellite::started(&mut task).await,
            State::Running(child) => Some(child),
            _ => None,
        };
        if let Some(child) = child {
            child.stop().await?;
        }
        Ok(())
    }
}

impl Satellite {
    async fn started(task: &mut JoinHandle<io::Result<Child>>) -> Option<Self> {
        match task.await {
            Ok(Ok(child)) => {
                return Some(Self {
                    ready: monitor(&child),
                    child,
                    started: Instant::now(),
                });
            }
            Ok(Err(error)) => {
                eprintln!("yambaru: cannot start xwayland-satellite: {}", error.kind())
            }
            Err(_) => eprintln!("yambaru: xwayland-satellite launch worker failed"),
        }
        None
    }

    async fn wait(&mut self) -> io::Result<ExitStatus> {
        exited(&mut self.child, self.ready.as_ref()).await
    }

    async fn stop(mut self) -> io::Result<()> {
        if let Some(fd) = &self.ready {
            signal(fd, Signal::TERM)?;
        }
        if let Ok(status) = timeout(GRACE, self.wait()).await {
            return status.map(drop);
        }
        if let Some(fd) = &self.ready {
            signal(fd, Signal::KILL)?;
        } else if self.child.try_wait()?.is_none() {
            // No pidfd under descriptor pressure. Only this supervisor waits
            // on this owned direct child, so an unreaped child pins the PID.
            self.child.kill()?;
        }
        self.wait().await.map(drop)
    }
}

fn signal(fd: &OwnedFd, signal: Signal) -> io::Result<()> {
    match pidfd_send_signal(fd, signal) {
        Ok(()) | Err(Errno::SRCH) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn packaged() -> io::Result<&'static Path> {
    // The packaged build disables satellite's integrated syslog logger.
    // An arbitrary system installation can log display and client data.
    package(option_env!("YAMBARU_XWAYLAND_SATELLITE"))
}

fn package(path: Option<&str>) -> io::Result<&Path> {
    path.map(Path::new)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "desktop.xwayland requires the packaged xwayland-satellite",
            )
        })
}

fn listen(display: &Display) -> io::Result<State> {
    // Retire both one-shot polls on activation. The other socket may also
    // have been ready, but its queue belongs to the running X server now.
    let [local, file] = display.listeners();
    Ok(State::Listening([
        PollFd::new(local.try_clone()?)?,
        PollFd::new(file.try_clone()?)?,
    ]))
}

fn launch(mut command: Command, display: Arc<Display>) -> io::Result<Child> {
    command.arg(display.name());
    for listener in display.listeners() {
        let fd = listener.as_raw_fd();
        if fd < 3 {
            return Err(io::Error::other("X11 listener overlaps standard streams"));
        }
        command.arg("-listenfd").arg(fd.to_string());
    }
    command
        .args(["-nolisten", "tcp", "-auth"])
        .arg(display.authority());
    // SAFETY: prepare installed detach first. The closure retains the open
    // listeners through exec; only async-signal-safe fcntl runs in the child,
    // and the parent's descriptors remain close-on-exec throughout.
    unsafe {
        command.pre_exec(move || {
            for listener in display.listeners() {
                fcntl_setfd(listener, FdFlags::empty())?;
            }
            Ok(())
        });
    }
    command.spawn()
}

#[cfg(test)]
pub(super) fn fixture(base: &Path) -> io::Result<Xwayland> {
    Xwayland::bind("bridge-test", base.join("absent"), display::fixture(base)?)
}
