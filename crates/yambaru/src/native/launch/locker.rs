#[cfg(test)]
mod tests;

use std::future::pending;
#[cfg(test)]
use std::os::fd::AsRawFd;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::rc::Rc;
use std::time::{Duration, Instant};
use std::{io, mem};

use compio::runtime::fd::PollFd;
use compio::runtime::{JoinHandle, spawn, spawn_blocking};
use compio::time::sleep_until;
use nix::sys::signal::{SIGUSR1, SigSet};
#[cfg(test)]
use rustix::io::FdFlags;
#[cfg(test)]
use rustix::process::{Signal, pidfd_send_signal};
use yambaru_wayland::Session;

use super::{Peer, monitor, prepare, reap, retire};

const FIRST_RETRY: Duration = Duration::from_millis(250);
const MAX_RETRY: Duration = Duration::from_secs(8);

/// One reserved slot, outside normal app admission. No new authority can
/// arrive until the previous child is reaped and its lease retired.
#[derive(Default)]
pub(in crate::native) struct Locker {
    state: State,
    delay: Duration,
}

#[derive(Default)]
enum State {
    #[default]
    Idle,
    Starting(JoinHandle<io::Result<Peer>>),
    Ready(io::Result<Peer>),
    Running {
        task: JoinHandle<()>,
        revoke: Option<Rc<PollFd<OwnedFd>>>,
        admitted: bool,
    },
    Exited {
        admitted: bool,
    },
    Retry(Instant),
}

impl Locker {
    /// Called only after protocol dispatch, including on pidfd wake. A valid
    /// pending unlock must be processed before revoking this child's lease.
    pub(in crate::native) fn sync(&mut self, session: &mut Session) {
        if let State::Exited { admitted: true } = self.state {
            session.locker_exited();
        }
        if !session.locked() {
            self.delay = Duration::ZERO;
        }
        let needed = session.needs_locker();
        self.state = match mem::take(&mut self.state) {
            State::Idle if needed => State::Starting(spawn_blocking(start)),
            State::Ready(Ok(peer)) => {
                supervise(peer, needed, |socket| session.admit_locker(socket))
            }
            State::Ready(Err(error)) => {
                eprintln!("yambaru: cannot start locker: {error}");
                self.retry(needed)
            }
            State::Running {
                task,
                revoke: Some(fd),
                admitted,
            } if needed => {
                retire(&fd);
                State::Running {
                    task,
                    revoke: None,
                    admitted,
                }
            }
            State::Exited { .. } => self.retry(needed),
            State::Retry(_) if !needed => State::Idle,
            state => state,
        };
    }

    fn retry(&mut self, needed: bool) -> State {
        if !needed {
            return State::Idle;
        }
        self.delay = (self.delay * 2).clamp(FIRST_RETRY, MAX_RETRY);
        State::Retry(Instant::now() + self.delay)
    }

    /// The task and absolute retry deadline survive losing a dispatch race.
    pub(in crate::native) async fn wait(&mut self) {
        self.state = match &mut self.state {
            State::Idle => return pending().await,
            State::Starting(task) => State::Ready(
                task.await
                    .unwrap_or_else(|_| Err(io::Error::other("locker launch worker failed"))),
            ),
            State::Running { task, admitted, .. } => {
                if task.await.is_err() {
                    eprintln!("yambaru: locker reaper failed");
                }
                State::Exited {
                    admitted: *admitted,
                }
            }
            State::Retry(deadline) => {
                sleep_until(*deadline).await;
                State::Idle
            }
            State::Ready(_) | State::Exited { .. } => return,
        };
    }

    pub(in crate::native) async fn settle(mut self) {
        // Shutdown ends the locker's authority, unlike an ordinary client's
        // lifetime. Collect even an exec that completed during session drain.
        if matches!(self.state, State::Starting(_)) {
            self.wait().await;
        }
        if let State::Ready(Ok(peer)) = self.state {
            self.state = reject(peer);
        }
        if let State::Running { revoke, .. } = &self.state {
            if let Some(fd) = revoke {
                retire(fd);
            }
            // A previously retired locker still has exactly one reaper.
            self.wait().await;
        }
    }
}

fn supervise(peer: Peer, needed: bool, admit: impl FnOnce(UnixStream) -> io::Result<()>) -> State {
    if !needed {
        return reject(peer);
    }
    // No private connection without a stable handle to its direct child.
    let Some(fd) = monitor(&peer.child) else {
        eprintln!("yambaru: cannot monitor locker");
        return reject(peer);
    };
    let Peer { child, socket } = peer;
    let fd = Rc::new(fd);
    let revoke = match admit(socket) {
        Ok(()) => Some(fd.clone()),
        Err(error) => {
            eprintln!("yambaru: cannot admit locker: {error}");
            retire(&fd);
            None
        }
    };
    State::Running {
        task: spawn(async move { reap(child, Some(&fd)).await }),
        admitted: revoke.is_some(),
        revoke,
    }
}

fn reject(Peer { child, socket }: Peer) -> State {
    drop(socket);
    State::Running {
        task: super::reject(child),
        revoke: None,
        admitted: false,
    }
}

fn start() -> io::Result<Peer> {
    match option_env!("YAMBARU_LOCKER") {
        Some(path) => swaylock(path),
        None => match swaylock("/run/current-system/sw/bin/swaylock") {
            Err(error) if error.kind() == io::ErrorKind::NotFound => swaylock("/usr/bin/swaylock"),
            result => result,
        },
    }
}

fn swaylock(path: &str) -> io::Result<Peer> {
    let mut command = command(Path::new(path))?;
    command.args(["--config", "/dev/null", "--color", "000000"]);
    connect(command)
}

fn command(path: &Path) -> io::Result<Command> {
    if !path.is_absolute() {
        return Err(io::Error::other("locker path must be absolute"));
    }
    let mut command = Command::new(path);
    command.env_clear().env("LANG", "C.UTF-8");
    prepare(&mut command);
    Ok(command)
}

fn connect(mut command: Command) -> io::Result<Peer> {
    // swaylock also accepts SIGUSR1 as an unlock request. Do not enable
    // that path: only its private PAM conversation should authorize unlock.
    let mut blocked = SigSet::empty();
    blocked.add(SIGUSR1);
    // SAFETY: pthread_sigmask is async-signal-safe and this runs after
    // prepare's detach hook, changing the dedicated locker child only.
    unsafe {
        command.pre_exec(move || {
            blocked.thread_block()?;
            Ok(())
        });
    }
    super::connect(command)
}
