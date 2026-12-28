use std::{env, io};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use wayland_client::Connection;
use yambaru_harness::ime::Provider;

use crate::read_commands;
use crate::trace::{Event, Trace};

pub(super) fn run() -> io::Result<()> {
    // connect_to_env takes ownership of the inherited stream. Never let it
    // fall back to WAYLAND_DISPLAY or use one of the command or trace pipes.
    if !matches!(
        env::var("WAYLAND_SOCKET")
            .ok()
            .and_then(|fd| fd.parse::<i32>().ok()),
        Some(3..)
    ) {
        return Err(io::Error::other(
            "provider requires inherited WAYLAND_SOCKET",
        ));
    }
    let connection = Connection::connect_to_env().map_err(io::Error::other)?;
    let mut provider = Provider::connect(connection)?;
    let mut trace = Trace::default();
    trace.emit(None, Event::InputMethodManager { available: true })?;
    trace.emit(None, Event::Ready)?;
    let stdin = io::stdin();
    let mut line = Vec::with_capacity(32);
    let timeout = Timespec {
        tv_sec: 120,
        tv_nsec: 0,
    };
    loop {
        let mut fds = [
            PollFd::new(&stdin, PollFlags::IN),
            PollFd::new(provider.connection(), PollFlags::IN),
        ];
        match poll(&mut fds, Some(&timeout)) {
            Ok(0) => return Err(io::ErrorKind::TimedOut.into()),
            Err(rustix::io::Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
            Ok(_) => {}
        }
        if !fds[0].revents().is_empty() {
            if !read_commands(&stdin, &mut line, |command| match command {
                b"sync" => {
                    provider.sync()?;
                    provider.take_method();
                    trace.emit(None, Event::Synced)?;
                    Ok(true)
                }
                b"quit" => Ok(false),
                _ => Err(io::Error::other("unknown provider command")),
            })? {
                return Ok(());
            }
        } else {
            provider.sync()?;
            provider.take_method();
        }
    }
}
