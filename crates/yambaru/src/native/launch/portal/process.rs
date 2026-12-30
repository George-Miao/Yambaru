use std::future::pending;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command};
use std::time::Duration;

use compio::runtime::fd::PollFd;
use compio::runtime::{JoinHandle, spawn_blocking};
use compio::time::timeout;
use rustix::io::Errno;
use rustix::process::{Pid, PidfdFlags, Signal, pidfd_open, pidfd_send_signal};

use super::super::{Peer, connect, exited, monitor};
use super::Kind;

const SHUTDOWN: Duration = Duration::from_secs(2);

/// No simultaneous launches for one service. An in-flight exec remains
/// owned even if the outer wait loses a race or shutdown has begun.
pub(super) enum Process {
    Idle,
    Starting(JoinHandle<io::Result<Launch>>),
    Running { child: Child, fd: PollFd<OwnedFd> },
    Rejected(Child),
    Finished,
}

pub(super) struct Channel {
    pub(super) socket: Option<UnixStream>,
    pub(super) control: UnixStream,
}

pub(super) struct Launch {
    child: Option<Child>,
    channel: Option<Channel>,
}

impl Process {
    pub(super) fn broker(mut command: Command, kind: Kind) -> Self {
        Self::Starting(spawn_blocking(move || {
            let (control, peer) = UnixStream::pair()?;
            control.set_nonblocking(true)?;
            command.stdout(OwnedFd::from(peer));
            let (child, socket) = match kind {
                Kind::Capture => {
                    let Peer { child, socket } = connect(command)?;
                    (child, Some(socket))
                }
                Kind::Shortcuts => (command.spawn()?, None),
            };
            Ok(Launch {
                child: Some(child),
                channel: Some(Channel { socket, control }),
            })
        }))
    }

    pub(super) fn frontend(mut command: Command) -> Self {
        Self::Starting(spawn_blocking(move || {
            Ok(Launch {
                child: Some(command.spawn()?),
                channel: None,
            })
        }))
    }

    /// Return only a freshly executed broker's private endpoints. The
    /// session must still validate the epoch before admitting this peer.
    pub(super) async fn wait(&mut self) -> Option<Channel> {
        let result = match self {
            Self::Idle | Self::Finished => return pending().await,
            Self::Starting(task) => {
                let Ok(Ok(mut launch)) = task.await else {
                    *self = Self::Finished;
                    eprintln!("yambaru: cannot start desktop portal process");
                    return None;
                };
                let mut child = launch.child.take().expect("completed exec owns a child");
                let Some(fd) = monitor(&child) else {
                    // Fail closed under descriptor pressure. Wait for this
                    // child before letting the supervisor schedule a retry.
                    reject(&mut child);
                    *self = Self::Rejected(child);
                    return None;
                };
                *self = Self::Running { child, fd };
                return launch.channel.take();
            }
            Self::Running { child, fd } => exited(child, Some(fd)).await,
            Self::Rejected(child) => exited(child, None).await,
        };
        if result.is_err() {
            eprintln!("yambaru: cannot reap desktop portal process");
        }
        *self = Self::Finished;
        None
    }

    pub(super) fn stop(&self) -> io::Result<()> {
        if let Self::Running { fd, .. } = self {
            kill(fd)?;
        }
        Ok(())
    }

    pub(super) async fn settle(mut self) -> io::Result<()> {
        timeout(SHUTDOWN, async {
            if matches!(self, Self::Starting(_)) {
                drop(self.wait().await);
            }
            self.stop()?;
            match &mut self {
                Self::Running { child, fd } => exited(child, Some(fd)).await.map(drop),
                Self::Rejected(child) => exited(child, None).await.map(drop),
                _ => Ok(()),
            }
        })
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "portal shutdown timed out"))?
    }
}

fn kill(fd: &OwnedFd) -> io::Result<()> {
    match pidfd_send_signal(fd, Signal::KILL) {
        Ok(()) | Err(Errno::SRCH) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

fn reject(child: &mut Child) {
    // Only before admission. If pidfd_open itself fails, this is still
    // our direct unreaped child and no other code waits for it.
    if let Ok(fd) = pidfd_open(Pid::from_child(child), PidfdFlags::empty()) {
        let _ = kill(&fd);
    } else if let Ok(None) = child.try_wait() {
        let _ = child.kill();
    }
}

impl Drop for Launch {
    fn drop(&mut self) {
        // A blocking spawn can finish after its join was cancelled during
        // shutdown. Even that unclaimed child must not keep a bus name.
        if let Some(child) = self.child.as_mut() {
            reject(child);
            let _ = child.try_wait();
        }
    }
}
