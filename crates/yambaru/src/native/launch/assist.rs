#[cfg(test)]
mod tests;

use std::future::pending;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command};
use std::sync::Arc;
use std::{io, mem};

use compio::runtime::fd::PollFd;
use compio::runtime::{JoinHandle, spawn_blocking};
use yambaru_wayland::Session;

use super::{Peer, connect, exited, monitor, prepare, reject, retire};

/// Keep one slot through exec, revocation and reaping. Only the current
/// request can wait behind it, never a backlog of revoked helpers.
#[derive(Default)]
pub(in crate::native) struct Assist {
    next: Option<(u64, Arc<[String]>)>,
    state: State,
}

#[derive(Default)]
enum State {
    #[default]
    Idle,
    Starting(u64, JoinHandle<io::Result<Peer>>),
    Ready(u64, Peer, PollFd<OwnedFd>),
    Running {
        grant: Option<u64>,
        child: Child,
        fd: PollFd<OwnedFd>,
    },
    Rejected(JoinHandle<()>),
}

impl Assist {
    pub(in crate::native) fn request(
        &mut self,
        session: &mut Session,
        id: u64,
        command: Arc<[String]>,
    ) {
        if session.assistance_current(id) {
            self.next = Some((id, command));
        } else {
            session.end_assistance(id);
        }
    }

    pub(in crate::native) fn sync(&mut self, session: &mut Session) {
        if let State::Ready(id, ..)
        | State::Running {
            grant: Some(id), ..
        } = self.state
        {
            if !session.assistance_current(id) {
                self.stop();
                session.end_assistance(id);
            } else if matches!(self.state, State::Ready(..))
                && !session.assistance_deferred(id)
                && !self.admit(|socket, fd| session.admit_assistance(id, socket, fd))
            {
                session.end_assistance(id);
            }
        }
        if matches!(self.state, State::Idle)
            && let Some((id, argv)) = self
                .next
                .take_if(|(id, _)| !session.assistance_deferred(*id))
        {
            if session.assistance_current(id) {
                self.state = State::Starting(id, spawn_blocking(move || connect(command(&argv)?)));
            } else {
                session.end_assistance(id);
            }
        }
    }

    // A first map can defer admission. Watch the exit from exec onward,
    // even when another process keeps the child's endpoint open.
    fn watch(id: u64, mut peer: Peer) -> State {
        match peer.child.try_wait() {
            Ok(None) => {
                if let Some(fd) = monitor(&peer.child) {
                    return State::Ready(id, peer, fd);
                }
                eprintln!("yambaru: cannot monitor assistance helper");
            }
            Ok(Some(_)) => return State::Idle,
            Err(error) if error.raw_os_error() == Some(libc::ECHILD) => return State::Idle,
            Err(error) => eprintln!("yambaru: cannot check assistance helper: {error}"),
        }
        drop(peer.socket);
        State::Rejected(reject(peer.child))
    }

    fn admit(&mut self, admit: impl FnOnce(UnixStream, OwnedFd) -> io::Result<()>) -> bool {
        let State::Ready(id, Peer { mut child, socket }, fd) = mem::take(&mut self.state) else {
            unreachable!("only a completed exec can be admitted");
        };
        // A child can leave its endpoint open in another process. Do not
        // admit a dead owner. The session checks the same pidfd on use.
        match child.try_wait() {
            Ok(None) => (),
            Ok(Some(_)) => return false,
            Err(error) => {
                eprintln!("yambaru: cannot check assistance helper: {error}");
                // ECHILD means we no longer own this PID. Never try to
                // signal a replacement in that case.
                if error.raw_os_error() != Some(libc::ECHILD) {
                    drop(socket);
                    retire(&fd);
                    self.state = State::Running {
                        grant: None,
                        child,
                        fd,
                    };
                }
                return false;
            }
        }
        let grant = match OwnedFd::try_clone(&fd).and_then(|process| admit(socket, process)) {
            Ok(()) => Some(id),
            Err(error) => {
                eprintln!("yambaru: cannot admit assistance helper: {error}");
                retire(&fd);
                None
            }
        };
        self.state = State::Running { grant, child, fd };
        grant.is_some()
    }

    // Return the exact failed or exited grant for withdrawal before dispatch.
    // Successful exec only offers a peer for the next post-dispatch check.
    pub(in crate::native) async fn wait(&mut self) -> Option<u64> {
        let ended = match &mut self.state {
            State::Idle => return pending().await,
            State::Starting(id, task) => {
                let result = task
                    .await
                    .unwrap_or_else(|_| Err(io::Error::other("assistance launch worker failed")));
                match result {
                    Ok(peer) => {
                        let id = *id;
                        self.state = Self::watch(id, peer);
                        return (!matches!(self.state, State::Ready(..))).then_some(id);
                    }
                    Err(error) => eprintln!("yambaru: cannot start assistance helper: {error}"),
                }
                Some(*id)
            }
            State::Ready(id, peer, fd) => {
                if let Err(error) = exited(&mut peer.child, Some(fd)).await {
                    eprintln!("yambaru: cannot reap unadmitted helper: {error}");
                }
                Some(*id)
            }
            State::Running { grant, child, fd } => {
                if let Err(error) = exited(child, Some(fd)).await {
                    eprintln!("yambaru: cannot reap assistance helper: {error}");
                }
                *grant
            }
            State::Rejected(task) => {
                if task.await.is_err() {
                    eprintln!("yambaru: rejected assistance reaper failed");
                }
                None
            }
        };
        self.state = State::Idle;
        ended
    }

    fn stop(&mut self) {
        self.state = match mem::take(&mut self.state) {
            State::Ready(_, Peer { child, .. }, fd)
            | State::Running {
                grant: Some(_),
                child,
                fd,
            } => {
                retire(&fd);
                State::Running {
                    grant: None,
                    child,
                    fd,
                }
            }
            state => state,
        };
    }

    pub(in crate::native) fn revoke(&mut self, session: &mut Session) {
        if let Some((id, _)) = self.next.take() {
            session.end_assistance(id);
        }
        if let State::Starting(id, _)
        | State::Ready(id, ..)
        | State::Running {
            grant: Some(id), ..
        } = self.state
        {
            session.end_assistance(id);
        }
        self.stop();
    }

    pub(in crate::native) async fn settle(mut self) {
        // Never abandon an in-flight worker or start its queued successor.
        if matches!(self.state, State::Starting(..)) {
            self.wait().await;
        }
        self.stop();
        if !matches!(self.state, State::Idle) {
            self.wait().await;
        }
    }
}

fn command(argv: &[String]) -> io::Result<Command> {
    let Some((program, args)) = argv.split_first() else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    if !Path::new(program).is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "assistance helper path must be absolute",
        ));
    }
    let mut command = Command::new(program);
    command.args(args).env_clear().env("LANG", "C.UTF-8");
    prepare(&mut command);
    Ok(command)
}
