mod assist;
mod locker;
mod portal;
mod reader;
mod shell;
#[cfg(test)]
mod tests;
mod xwayland;

use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::rc::Rc;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;
use std::{env, io};

pub(super) use assist::Assist;
use compio::runtime::fd::PollFd;
use compio::runtime::{JoinHandle, spawn, spawn_blocking};
use compio::time::sleep;
pub(super) use locker::Locker;
use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction};
use nix::unistd::setsid;
pub(super) use portal::Portal;
pub(super) use reader::Reader;
use rustix::io::{FdFlags, fcntl_setfd};
use rustix::process::{
    Pid, PidfdFlags, getegid, geteuid, getgid, getuid, pidfd_open, pidfd_send_signal,
};
pub(super) use shell::Shell;
use xwayland::ClientEnv;
pub(super) use xwayland::Xwayland;

const CAPACITY: usize = 64;

pub(super) fn check_user() -> io::Result<()> {
    let uid = getuid();
    let gid = getgid();
    if uid.as_raw() == 0 || gid.as_raw() == 0 || uid != geteuid() || gid != getegid() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "desktop requires an unprivileged session user",
        ));
    }
    Ok(())
}

/// Admission covers both exec attempts and live direct children. Only the
/// former participate in shutdown: clients own their lifetime after exec.
pub(super) struct Launcher {
    display: Arc<str>,
    x11: Option<ClientEnv>,
    exits: Rc<Exits>,
    starting: RefCell<Vec<JoinHandle<()>>>,
    clients: Rc<RefCell<Vec<JoinHandle<()>>>>,
}

// Killing the private peer queues Wayland cleanup but need not make a
// socket readable. Coalesce exits until the next display dispatch.
#[derive(Default)]
struct Exits {
    pending: Cell<bool>,
    waiter: RefCell<Option<Waker>>,
}

impl Exits {
    fn poll(self: &Rc<Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.pending.take() {
            return Poll::Ready(());
        }
        // Only the launcher and live terminal guards hold references.
        if Rc::strong_count(self) > 1 {
            let mut waiter = self.waiter.borrow_mut();
            if !waiter.as_ref().is_some_and(|w| w.will_wake(cx.waker())) {
                *waiter = Some(cx.waker().clone());
            }
        }
        Poll::Pending
    }
}

struct Notify(Rc<Exits>);

impl Drop for Notify {
    fn drop(&mut self) {
        self.0.pending.set(true);
        if let Some(waiter) = self.0.waiter.take() {
            waiter.wake();
        }
    }
}

impl Launcher {
    pub(super) fn new(socket: &str, xwayland: Option<&Xwayland>) -> Self {
        Self {
            display: socket.into(),
            x11: xwayland.map(Xwayland::clients),
            exits: Rc::default(),
            starting: RefCell::default(),
            clients: Rc::default(),
        }
    }

    pub(super) fn spawn(&self, argv: Arc<[String]>) {
        let x11 = self.x11.clone();
        self.launch((), move |display| start(display, &argv, x11.as_ref()));
    }

    pub(super) fn poll_exit(&self, cx: &mut Context<'_>) -> Poll<()> {
        self.exits.poll(cx)
    }

    pub(super) fn terminal<G: 'static>(&self, command: Arc<[String]>, peer: UnixStream, guard: G) {
        // Tuple fields drop in order: disconnect the private peer before
        // waking dispatch, including on rejection or cancelled launch.
        self.direct(command, peer, (guard, Notify(self.exits.clone())));
    }

    pub(super) fn scratchpad(&self, command: Arc<[String]>, peer: UnixStream) {
        self.direct(command, peer, ());
    }

    /// The session already registered the other end as an ordinary client.
    fn direct<G: 'static>(&self, command: Arc<[String]>, peer: UnixStream, guard: G) {
        self.launch(guard, move |display| {
            let mut command = desktop(display, &command)?;
            command.env_remove("XLOCAL");
            transfer(command, peer)
        });
    }

    fn launch<G: 'static>(
        &self,
        guard: G,
        run: impl FnOnce(&str) -> io::Result<Child> + Send + 'static,
    ) {
        let mut starting = self.starting.borrow_mut();
        starting.retain(|task| !task.is_finished());
        let mut clients = self.clients.borrow_mut();
        clients.retain(|task| !task.is_finished());
        if starting.len() + clients.len() >= CAPACITY {
            eprintln!("yambaru: launch failed: too many desktop clients");
            return;
        }
        drop(clients);

        let display = self.display.clone();
        let clients = self.clients.clone();
        starting.push(spawn(async move {
            // Keep the guard on the local task so cancellation revokes
            // the peer even if the exec worker is still running.
            let result = spawn_blocking(move || run(&display))
                .await
                .unwrap_or_else(|_| Err(io::Error::other("launch worker failed")));
            match result {
                Ok(child) => clients.borrow_mut().push(watch(child, guard)),
                Err(error) => eprintln!("yambaru: launch failed: {error}"),
            }
        }));
    }

    pub(super) async fn settle(self) {
        for task in self.starting.into_inner() {
            if task.await.is_err() {
                eprintln!("yambaru: launch failed: task cancelled");
            }
        }
    }
}

fn watch<G: 'static>(child: Child, guard: G) -> JoinHandle<()> {
    spawn(async move {
        let ready = monitor(&child);
        reap(child, ready.as_ref()).await;
        drop(guard);
    })
}

fn monitor(child: &Child) -> Option<PollFd<OwnedFd>> {
    let fd = pidfd_open(Pid::from_child(child), PidfdFlags::empty()).ok()?;
    PollFd::new(fd).ok()
}

async fn reap(mut child: Child, ready: Option<&PollFd<OwnedFd>>) {
    let pid = child.id();
    match exited(&mut child, ready).await {
        Ok(status) if status.success() => (),
        Ok(status) => eprintln!("yambaru: desktop client {pid}: {status}"),
        Err(error) => eprintln!("yambaru: cannot reap desktop client {pid}: {error}"),
    }
}

async fn exited(child: &mut Child, ready: Option<&PollFd<OwnedFd>>) -> io::Result<ExitStatus> {
    // Never wait for an arbitrary child. A pidfd normally gives one wake at
    // exit. Even if registration fails (e.g. descriptor pressure), retain the
    // slot and periodically reap this child without tying up a worker.
    if let Some(fd) = ready {
        let _ = fd.read_ready().await;
    }
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Err(error) if error.kind() != io::ErrorKind::Interrupted => return Err(error),
            _ => sleep(Duration::from_millis(250)).await,
        }
    }
}

fn start(display: &str, argv: &[String], x11: Option<&ClientEnv>) -> io::Result<Child> {
    let mut command = desktop(display, argv)?;
    // Only public launches get the session's X11 credentials.
    if let Some(x11) = x11 {
        x11.apply(&mut command);
    }
    command.spawn().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("{:?}: {error}", command.get_program()),
        )
    })
}

fn desktop(display: &str, argv: &[String]) -> io::Result<Command> {
    let Some((program, args)) = argv.split_first() else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let mut command = Command::new(program);
    command
        .args(args)
        .env("WAYLAND_DISPLAY", display)
        .env("XDG_SESSION_TYPE", "wayland")
        .env("XDG_CURRENT_DESKTOP", "Yambaru")
        .env("XDG_SESSION_DESKTOP", "yambaru")
        .env("DESKTOP_SESSION", "yambaru")
        .env_remove("WAYLAND_SOCKET")
        .env_remove("WAYLAND_DEBUG")
        .env_remove("DISPLAY")
        .env_remove("XAUTHORITY")
        .env_remove("XAUTHLOCALHOSTNAME")
        .env_remove("DESKTOP_STARTUP_ID")
        .env_remove("XDG_ACTIVATION_TOKEN");
    match search_path(env::var_os("PATH"), option_env!("YAMBARU_DESKTOP_BIN")) {
        Some(path) => command.env("PATH", path),
        None => command.env_remove("PATH"),
    };
    prepare(&mut command);
    Ok(command)
}

struct Peer {
    child: Child,
    socket: UnixStream,
}

fn retire(fd: &OwnedFd) {
    if let Err(error) = pidfd_send_signal(fd, rustix::process::Signal::KILL)
        && error != rustix::io::Errno::SRCH
    {
        eprintln!("yambaru: cannot retire private desktop client: {error}");
    }
}

// Only for a direct child that never received authority. Drop the pending
// socket before calling so even under pressure a descriptor is available.
fn reject(mut child: Child) -> JoinHandle<()> {
    let ready = match pidfd_open(Pid::from_child(&child), PidfdFlags::empty()) {
        Ok(fd) => {
            retire(&fd);
            PollFd::new(fd).ok()
        }
        Err(_) => {
            // Never admitted, never handed to a reaper: this direct Child
            // is still exclusively ours. Never use this for a live lease.
            if let Err(error) = child.try_wait().and_then(|status| match status {
                Some(_) => Ok(()),
                None => child.kill(),
            }) {
                eprintln!("yambaru: cannot retire unadmitted desktop client: {error}");
            }
            None
        }
    };
    spawn(async move { reap(child, ready.as_ref()).await })
}

/// Only the owning supervisor may grant a role to the matching server end.
fn connect(command: Command) -> io::Result<Peer> {
    let (socket, client) = UnixStream::pair()?;
    let child = transfer(command, client)?;
    Ok(Peer { child, socket })
}

// Consume the command so its hook drops the parent's copy immediately
// after spawn, even if the client lives on after closing its connection.
fn transfer(mut command: Command, client: UnixStream) -> io::Result<Child> {
    let fd = client.as_raw_fd();
    if fd < 3 {
        return Err(io::Error::other("Wayland socket overlaps standard streams"));
    }
    command.env("WAYLAND_SOCKET", fd.to_string());
    // SAFETY: This runs after prepare's detach hook. fcntl is
    // async-signal-safe, the closure owns the fresh endpoint and no descriptor
    // is ever made inheritable in the parent.
    unsafe {
        command.pre_exec(move || {
            fcntl_setfd(&client, FdFlags::empty())?;
            Ok(())
        });
    }
    command.spawn()
}

fn prepare(command: &mut Command) {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: The child hook only uses async-signal-safe operations and a
    // direct Linux syscall. It neither allocates nor touches parent locks.
    unsafe { command.pre_exec(detach) };
}

fn search_path(path: Option<OsString>, packaged: Option<&str>) -> Option<OsString> {
    let mut path = path.unwrap_or_default();
    if let Some(bin) = packaged.filter(|bin| !bin.is_empty()) {
        if !path.is_empty() {
            path.push(":");
        }
        path.push(bin);
    }
    (!path.is_empty()).then_some(path)
}

fn detach() -> io::Result<()> {
    // Leave Rust's exec-error channel usable until exec, but never grant a
    // client a seat, listener or other non-stdio fd. Fail closed on kernels
    // without CLOSE_RANGE_CLOEXEC (Linux 5.11).
    // SAFETY: This acts on the post-fork descriptor table only. All three
    // close_range arguments are unsigned integers, not pointers.
    if unsafe {
        libc::syscall(
            libc::SYS_close_range,
            3u32,
            u32::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    setsid()?;
    // Ignored dispositions survive exec. Reset them before unblocking the
    // signals used by signalfd and any inherited job-control signals.
    let default = SigAction::new(SigHandler::SigDfl, SaFlags::empty(), SigSet::empty());
    for signal in Signal::iterator() {
        if !matches!(signal, Signal::SIGKILL | Signal::SIGSTOP) {
            // SAFETY: This single-threaded child installs no handler or data.
            unsafe { sigaction(signal, &default) }?;
        }
    }
    SigSet::empty().thread_set_mask()?;
    Ok(())
}
