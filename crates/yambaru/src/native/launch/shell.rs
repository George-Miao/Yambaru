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
    state: State,
    clients: Vec<JoinHandle<()>>,
    rejected: Vec<JoinHandle<()>>,
}

enum State {
    Starting(JoinHandle<io::Result<Peer>>),
    Ready(Option<Peer>),
    Done,
}

impl Shell {
    pub(in crate::native) fn new(socket: &str, commands: Vec<Arc<[String]>>) -> Self {
        let mut shell = Self {
            display: socket.into(),
            clients: Vec::with_capacity(commands.len()),
            rejected: Vec::new(),
            commands: commands.into_iter(),
            state: State::Done,
        };
        shell.start_next();
        shell
    }

    fn start_next(&mut self) {
        self.state = match self.commands.next() {
            Some(argv) => {
                let display = self.display.clone();
                State::Starting(spawn_blocking(move || connect(desktop(&display, &argv)?)))
            }
            None => State::Done,
        };
    }

    pub(in crate::native) fn sync(&mut self, session: &mut Session) {
        if !session.locked() {
            self.advance(|socket| session.admit_shell(socket));
        }
    }

    fn advance(&mut self, admit: impl FnOnce(UnixStream) -> io::Result<()>) {
        if let State::Ready(peer) = &mut self.state {
            self.rejected.retain(|task| !task.is_finished());
            if let Some(Peer { child, socket }) = peer.take() {
                match admit(socket) {
                    Ok(()) => self.clients.push(watch(child)),
                    Err(error) => {
                        eprintln!("yambaru: cannot admit desktop shell: {error}");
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
        let State::Starting(task) = &mut self.state else {
            return pending().await;
        };
        let result = task
            .await
            .unwrap_or_else(|_| Err(io::Error::other("shell launch worker failed")));
        self.state = State::Ready(match result {
            Ok(peer) => Some(peer),
            Err(error) => {
                eprintln!("yambaru: cannot start desktop shell: {error}");
                None
            }
        });
    }

    pub(in crate::native) async fn settle(mut self) {
        // Only admission transfers lifetime to the client. Collect any late
        // exec without starting another command or waiting for live panels.
        if matches!(self.state, State::Starting(_)) {
            self.wait().await;
        }
        if let State::Ready(Some(Peer { child, socket })) = self.state {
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
