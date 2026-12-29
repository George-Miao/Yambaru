#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::fmt::Display;
use std::future::pending;
use std::io::Write;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::process::{Child, Command};
use std::rc::Rc;
use std::time::Duration;
use std::{env, io};

use compio::runtime::fd::PollFd;
use compio::runtime::{JoinHandle, spawn, spawn_blocking};
use compio::time::timeout;
use futures_lite::future::or;
use rustix::io::Errno;
use rustix::net::{
    AddressFamily, SendFlags, Shutdown, SocketFlags, SocketType, send, shutdown, socketpair,
};
use yambaru_wayland::{Announcement, Feedback};

use super::{exited, monitor, prepare, retire};

pub(in crate::native) struct Reader {
    program: &'static Path,
    channel: Channel<Announcement>,
}

/// IPC can lock the desktop while the display loop is awaiting readiness.
/// Revoke the socket in that same turn, without borrowing the supervisor.
#[derive(Clone)]
pub(in crate::native) struct Handle(Rc<RefCell<Interval>>);

enum Interval {
    Hidden,
    Open {
        socket: Rc<PollFd<OwnedFd>>,
        pid: Option<Rc<PollFd<OwnedFd>>>,
    },
    Failed,
}

struct Channel<T> {
    handle: Handle,
    task: Option<JoinHandle<io::Result<()>>>,
    last: Option<T>,
    blocked: bool,
}

impl Reader {
    pub(in crate::native) fn check_support() -> io::Result<()> {
        package(option_env!("YAMBARU_ATSPI")).map(|_| ())
    }

    pub(in crate::native) fn new() -> io::Result<Self> {
        Ok(Self {
            program: package(option_env!("YAMBARU_ATSPI"))?,
            channel: Channel::new(),
        })
    }

    pub(in crate::native) fn handle(&self) -> Handle {
        self.channel.handle.clone()
    }

    pub(in crate::native) fn sync(&mut self, feedback: Feedback) {
        match feedback {
            Feedback::Hidden => self.channel.handle.revoke(),
            Feedback::Pending => (),
            Feedback::Say(value) => {
                let program = self.program;
                self.channel.say(value, move || command(program));
            }
        }
    }

    pub(in crate::native) async fn wait(&mut self) {
        self.channel.wait().await;
    }

    pub(in crate::native) async fn settle(self) -> io::Result<()> {
        self.channel.settle().await
    }
}

impl Handle {
    pub(in crate::native) fn revoke(&self) {
        let old = self.0.replace(Interval::Hidden);
        if let Interval::Open { socket, pid } = old {
            // A cancelled write-readiness poll can still own the descriptor.
            // Disconnect even a provider that has not yet finished exec.
            let _ = shutdown(&*socket, Shutdown::Both);
            if let Some(pid) = pid {
                retire(&pid);
            }
        }
    }

    fn fail(&self) {
        // An absent bus or a dead provider gets one attempt per visible
        // interval. A late exit must not undo an intervening revocation.
        if matches!(*self.0.borrow(), Interval::Open { .. }) {
            self.revoke();
            self.0.replace(Interval::Failed);
        }
    }
}

impl<T: Display + Eq> Channel<T> {
    fn new() -> Self {
        Self {
            handle: Handle(Rc::new(RefCell::new(Interval::Hidden))),
            task: None,
            last: None,
            blocked: false,
        }
    }

    fn open(&mut self) -> io::Result<OwnedFd> {
        let (socket, stdin) = socketpair(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )?;
        let socket = Rc::new(PollFd::new(socket)?);
        self.handle.0.replace(Interval::Open { socket, pid: None });
        self.last = None;
        self.blocked = false;
        Ok(stdin)
    }

    fn say(&mut self, value: T, command: impl FnOnce() -> Command + Send + 'static) {
        if self.task.is_none() && matches!(*self.handle.0.borrow(), Interval::Hidden) {
            let Ok(stdin) = self.open() else {
                self.handle.0.replace(Interval::Failed);
                return;
            };
            self.task = Some(spawn(supervise(self.handle.clone(), stdin, command)));
        }
        if self.blocked || self.last.as_ref() == Some(&value) {
            return;
        }
        // The socket exists before exec, so startup bursts reach the same
        // coalescing receiver as ordinary updates. Never queue work per frame.
        let result = {
            let interval = self.handle.0.borrow();
            let Interval::Open { socket, .. } = &*interval else {
                return;
            };
            let mut packet = [0; 255];
            let mut rest = &mut packet[..];
            if write!(rest, "{value}").is_err() {
                return;
            }
            let len = 255 - rest.len();
            send(
                &**socket,
                &packet[..len],
                SendFlags::DONTWAIT | SendFlags::NOSIGNAL,
            )
        };
        match result {
            Ok(_) => self.last = Some(value),
            Err(Errno::AGAIN | Errno::INTR) => self.blocked = true,
            Err(_) => self.handle.fail(),
        }
    }

    // Losing a display race drops only these borrows. On a writable wake,
    // sample fresh feedback after dispatch rather than sending stale text.
    async fn wait(&mut self) {
        let Some(task) = &mut self.task else {
            return pending().await;
        };
        let writable = async {
            let socket = match &*self.handle.0.borrow() {
                Interval::Open { socket, .. } if self.blocked => Some(socket.clone()),
                _ => None,
            };
            let Some(socket) = socket else {
                return pending().await;
            };
            Some(socket.write_ready().await)
        };
        let done = async {
            let _ = task.await;
            None
        };
        match or(done, writable).await {
            None => {
                self.task = None;
                self.handle.fail();
            }
            Some(Ok(())) => self.blocked = false,
            Some(Err(_)) => self.handle.fail(),
        }
    }

    async fn settle(mut self) -> io::Result<()> {
        self.handle.revoke();
        let Some(task) = &mut self.task else {
            return Ok(());
        };
        let result = timeout(Duration::from_secs(2), task).await.map_err(|_| {
            io::Error::new(io::ErrorKind::TimedOut, "screen reader shutdown timed out")
        })?;
        self.task = None;
        result.map_err(|_| io::Error::other("screen reader supervisor failed"))?
    }
}

impl<T> Drop for Channel<T> {
    fn drop(&mut self) {
        self.handle.revoke();
        if let Some(task) = self.task.take() {
            // Even cancellation of settlement must leave the reaper alive.
            task.detach();
        }
    }
}

async fn supervise(
    handle: Handle,
    stdin: OwnedFd,
    command: impl FnOnce() -> Command + Send + 'static,
) -> io::Result<()> {
    if !matches!(*handle.0.borrow(), Interval::Open { .. }) {
        return Ok(());
    }
    let launch = spawn_blocking(move || {
        let mut command = command();
        prepare(&mut command);
        command.stdin(stdin).spawn().map(Provider)
    });
    let Ok(Ok(mut child)) = launch.await else {
        return Ok(());
    };
    let ready = monitor(&child.0).map(Rc::new);
    if let Some(fd) = &ready
        && let Interval::Open { pid, .. } = &mut *handle.0.borrow_mut()
    {
        *pid = Some(fd.clone());
    } else {
        // Stale exec or no stable revocation handle. Only this task ever
        // waits for the direct child, whose PID is still pinned.
        child.0.kill()?;
    }
    exited(&mut child.0, ready.as_deref()).await.map(drop)
}

struct Provider(Child);

impl Drop for Provider {
    fn drop(&mut self) {
        // A blocking exec may finish after the runtime itself has shut down.
        if let Ok(None) = self.0.try_wait() {
            let _ = self.0.kill();
            let _ = self.0.try_wait();
        }
    }
}

fn command(program: &Path) -> Command {
    let mut command = Command::new(program);
    command.env_clear();
    for name in ["XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"] {
        if let Some(value) = env::var_os(name) {
            command.env(name, value);
        }
    }
    command
}

fn package(path: Option<&str>) -> io::Result<&Path> {
    path.map(Path::new)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "desktop.screen_reader requires the packaged AT-SPI support",
            )
        })
}
