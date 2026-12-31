#[cfg(test)]
mod tests;

use std::future::pending;
use std::io;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::vec::IntoIter;

use compio::runtime::{JoinHandle, spawn_blocking};
use yambaru_wayland::Session;

use super::{Peer, connect, desktop, reject, watch};

/// The initial profile owns this finite queue. Exec and admission are
/// ordered; clients run and are reaped independently of later launches.
pub(in crate::native) struct Shell {
    display: Arc<str>,
    commands: IntoIter<Arc<[String]>>,
    clipboard: Option<Arc<[String]>>,
    state: State,
    clients: Vec<JoinHandle<()>>,
    rejected: Vec<JoinHandle<()>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Shell,
    Clipboard,
}

impl Role {
    fn label(self) -> &'static str {
        match self {
            Self::Shell => "desktop shell",
            Self::Clipboard => "clipboard manager",
        }
    }
}

enum State {
    Starting(Role, JoinHandle<io::Result<Peer>>),
    Ready(Role, Option<Peer>),
    Watching(JoinHandle<()>),
    Exited,
    Done,
}

impl Shell {
    pub(in crate::native) fn new(
        socket: &str,
        commands: Vec<Arc<[String]>>,
        clipboard: Option<Arc<[String]>>,
    ) -> Self {
        let mut shell = Self {
            display: socket.into(),
            clients: Vec::with_capacity(commands.len()),
            rejected: Vec::new(),
            commands: commands.into_iter(),
            clipboard,
            state: State::Done,
        };
        shell.start_next();
        shell
    }

    fn start_next(&mut self) {
        // The sole manager follows the finite panel queue so that the same
        // wake can watch its lifetime without delaying any later launch.
        let command = self
            .commands
            .next()
            .map(|argv| (Role::Shell, argv))
            .or_else(|| self.clipboard.take().map(|argv| (Role::Clipboard, argv)));
        self.state = match command {
            Some((role, argv)) => {
                let display = self.display.clone();
                State::Starting(
                    role,
                    spawn_blocking(move || connect(desktop(&display, &argv)?)),
                )
            }
            None => State::Done,
        };
    }

    // Withdraw before the next dispatch, including while locked. Do not
    // let queued requests on an inherited endpoint outlive the child.
    pub(in crate::native) fn revoke_exited(&mut self, session: &mut Session) {
        if matches!(self.state, State::Exited) {
            session.clipboard_manager_exited();
            self.state = State::Done;
        }
    }

    pub(in crate::native) fn sync(&mut self, session: &mut Session) {
        if !session.locked() {
            self.advance(|role, socket| match role {
                Role::Shell => session.admit_shell(socket),
                Role::Clipboard => session.admit_clipboard_manager(socket),
            });
        }
    }

    fn advance(&mut self, admit: impl FnOnce(Role, UnixStream) -> io::Result<()>) {
        if let State::Ready(role, peer) = &mut self.state {
            self.rejected.retain(|task| !task.is_finished());
            if let Some(Peer { child, socket }) = peer.take() {
                match admit(*role, socket) {
                    Ok(()) if *role == Role::Clipboard => {
                        self.state = State::Watching(watch(child, ()));
                        return;
                    }
                    Ok(()) => self.clients.push(watch(child, ())),
                    Err(error) => {
                        eprintln!("yambaru: cannot admit {}: {error}", role.label());
                        self.rejected.push(reject(child));
                    }
                }
            }
            self.start_next();
        }
    }

    /// A lock may arrive during exec. Keep the private endpoint pending
    /// until an unlocked dispatch, without repeatedly waking the daemon.
    pub(in crate::native) async fn wait(&mut self) {
        if let State::Watching(task) = &mut self.state {
            if task.await.is_err() {
                eprintln!("yambaru: clipboard manager reaper failed");
            }
            self.state = State::Exited;
            return;
        }
        let State::Starting(role, task) = &mut self.state else {
            return pending().await;
        };
        let result = task
            .await
            .unwrap_or_else(|_| Err(io::Error::other("shell launch worker failed")));
        self.state = State::Ready(
            *role,
            match result {
                Ok(peer) => Some(peer),
                Err(error) => {
                    eprintln!("yambaru: cannot start {}: {error}", role.label());
                    None
                }
            },
        );
    }

    pub(in crate::native) async fn settle(mut self) {
        // Only admission transfers lifetime to the client. Collect any late
        // exec without starting another command or waiting for live panels.
        if matches!(self.state, State::Starting(..)) {
            self.wait().await;
        }
        if let State::Ready(_, Some(Peer { child, socket })) = self.state {
            drop(socket);
            self.rejected.push(reject(child));
        }
        for task in self.rejected {
            if task.await.is_err() {
                eprintln!("yambaru: rejected shell reaper failed");
            }
        }
    }
}
