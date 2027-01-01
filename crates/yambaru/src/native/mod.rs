mod config;
mod launch;
mod report;

use std::cell::{Cell, RefCell};
use std::future::{pending, poll_fn};
use std::io;
use std::path::Path;
use std::pin::pin;
use std::task::Poll;
use std::time::Instant;

pub(super) use config::Source;
use futures_lite::future::{or, zip};
use yambaru::{Exports, next};
use yambaru_ipc::{Handle, Pick, PickKind, Server};
use yambaru_wayland::keyboard::Request;
use yambaru_wayland::{Session, WindowConfig};

pub(super) enum Target<'a> {
    Native(Option<&'a str>),
    Desktop(Option<&'a str>),

    #[cfg(feature = "test-input")]
    Workspaces(Option<std::os::unix::net::UnixStream>),

    #[cfg(feature = "test-input")]
    Render {
        desktop: bool,
    },
}

impl Target<'_> {
    fn desktop(&self) -> bool {
        #[cfg(feature = "test-input")]
        if let Self::Render { desktop } = self {
            return *desktop;
        }
        matches!(self, Self::Desktop(_))
    }

    fn admit(&self, window: &WindowConfig) -> io::Result<()> {
        match (self, window.hook.is_some()) {
            (Self::Native(_), _) => Err(io::Error::other(
                "window profiles require --desktop or a workspace guest",
            )),

            #[cfg(feature = "test-input")]
            (Self::Render { desktop: false }, _) => Ok(()),

            (_, true) => Err(io::Error::other(
                "window hooks require a GPU workspace guest",
            )),
            (_, false) => Ok(()),
        }
    }
}

pub(super) fn target(
    driver: Option<&str>,
    desktop: bool,
    #[cfg(feature = "test-input")] input_method_fd: Option<i32>,
) -> io::Result<Target<'_>> {
    #[cfg(feature = "test-input")]
    {
        let render = std::env::var("YAMBARU_RENDER_VKMS").as_deref() == Ok("1");
        let workspaces = std::env::var("YAMBARU_WORKSPACES_VKMS").as_deref() == Ok("1");
        check_guest(driver, desktop, workspaces, render)?;
        if workspaces {
            let provider = input_method_fd
                .map(super::provider::inherit)
                .transpose()
                .map_err(|error| {
                    io::Error::new(error.kind(), format!("--input-method-fd: {error}"))
                })?;
            return Ok(Target::Workspaces(provider));
        }
        if input_method_fd.is_some() {
            return Err(io::Error::other(
                "--input-method-fd: requires the VKMS workspace guest",
            ));
        }
        if driver == Some("vkms") && render {
            return Ok(Target::Render { desktop });
        }
    }
    Ok(if desktop {
        Target::Desktop(driver)
    } else {
        Target::Native(driver)
    })
}

pub(super) fn check(path: &Path) -> io::Result<()> {
    let config = config::check(path)?;
    if let Some(window) = &config.window {
        Target::Desktop(None).admit(window)?;
    }
    if config.screen_reader {
        launch::Reader::check_support()?;
    }
    launch::Portal::check_support(config.screencast, config.global_shortcuts)?;
    if config.xwayland {
        launch::Xwayland::check_support()?;
    }
    Ok(())
}

enum Turn {
    Dispatch,
    Reload,
}

// A reserved report can outlive this turn. Settle visibility before IPC
// resumes, including on failure, but only inspect focus for a live receipt.
fn update<T>(
    session: &mut Session,
    publisher: &Handle,
    turn: Turn,
    apply: impl FnOnce(&mut Session) -> io::Result<T>,
) -> io::Result<T> {
    let revision = session.lock_revision();
    let privacy = matches!(turn, Turn::Reload).then(|| session.privacy_revision());
    let owner = publisher
        .placement_pending()
        .then(|| session.initial_placement_owner());
    let result = apply(session);
    let changed = session.lock_revision() != revision;
    if changed {
        publisher.revoke_lock_receipts();
    }
    if changed || privacy.is_some_and(|before| before != session.privacy_revision()) {
        publisher.revoke_native();
    } else if let Some(before) = owner
        && (before.is_none() || before != session.initial_placement_owner())
    {
        publisher.revoke_placement();
    }
    result
}

// A completed profile must not replace an expired lock timer. Always finish
// the ordinary display turn under the old policy before settling the lease.
fn dispatch(
    session: &RefCell<Session>,
    publisher: &Handle,
    locker: Option<&mut launch::Locker>,
    portal: Option<&mut launch::Portal>,
    prepared: Option<config::watch::Prepared>,
    eligible: impl FnOnce() -> Option<u64>,
    apply: impl FnOnce(config::ProfileSet) -> io::Result<()>,
) -> io::Result<bool> {
    let running = update(
        &mut session.borrow_mut(),
        publisher,
        Turn::Dispatch,
        |session| {
            if !session.dispatch()? {
                return Ok(false);
            }
            // A valid unlock can be queued alongside the pidfd wakeup.
            if let Some(locker) = locker {
                locker.sync(session);
            }
            Ok(true)
        },
    )?;
    if running && let Some(prepared) = prepared {
        prepared.settle(
            || {
                let revision = eligible()?;
                // The old timer can mature after dispatch sampled it. Leave
                // expiry to the next ordinary turn; only veto this IPC edit.
                if session
                    .borrow()
                    .idle_lock_deadline()
                    .is_some_and(|at| at <= Instant::now())
                {
                    return None;
                }
                Some(revision)
            },
            apply,
        );
    }
    // A lock, stop or completed reload can invalidate an offer in this
    // same turn. Publish the new epoch before admitting any pending peer.
    if running && let Some(portal) = portal {
        portal.sync(&mut session.borrow_mut());
    }
    Ok(running)
}

fn presented(session: &Session) -> bool {
    let status = session.native_status().expect("bound native session");
    status.active
        && !session.locked()
        && status.outputs().any(|output| {
            output.presented_frame.is_some() && output.workspace.is_some() && output.signal.settled
        })
}

#[cfg(feature = "test-input")]
fn chord(session: &mut Session, command: u8) -> io::Result<()> {
    use std::time::Duration;

    use evdev::KeyCode as Key;
    use rustix::time::{ClockId, clock_gettime};
    use yambaru_wayland::TestInput;

    let keys: &[Key] = match command {
        b'L' => &[Key::KEY_LEFTMETA, Key::KEY_LEFTSHIFT, Key::KEY_LEFT],
        b'R' => &[Key::KEY_LEFTMETA, Key::KEY_LEFTSHIFT, Key::KEY_RIGHT],
        b'l' => &[Key::KEY_LEFTMETA, Key::KEY_LEFT],
        b'r' => &[Key::KEY_LEFTMETA, Key::KEY_RIGHT],
        b'f' => &[Key::KEY_LEFTMETA, Key::KEY_F],
        b'd' => &[Key::KEY_LEFTMETA, Key::KEY_LEFTSHIFT, Key::KEY_DOWN],
        b'u' => &[Key::KEY_LEFTMETA, Key::KEY_PAGEUP],
        b'n' => &[Key::KEY_LEFTMETA, Key::KEY_PAGEDOWN],
        _ => return Err(io::Error::other("--profile-fd: unknown shortcut")),
    };
    if !presented(session) {
        return Err(io::Error::other("--profile-fd: desktop unavailable"));
    }
    let time = Duration::try_from(clock_gettime(ClockId::Monotonic))
        .expect("monotonic clock")
        .as_millis() as u32;
    for key in keys {
        session.input(TestInput::Key(key.code().into(), true, time));
    }
    for key in keys.iter().rev() {
        session.input(TestInput::Key(key.code().into(), false, time));
    }
    Ok(())
}

pub(super) async fn run(
    socket: &str,
    target: Target<'_>,
    source: Option<Source>,
    connector: Option<String>,
    #[cfg(feature = "test-input")] profile: Option<std::os::unix::net::UnixStream>,
    ready: impl FnOnce(),
    shutdown: impl Future<Output = io::Result<()>>,
) -> io::Result<()> {
    let mut shutdown = pin!(shutdown);
    let desktop = target.desktop();
    let stop = async { shutdown.as_mut().await.map(|()| None) };
    let startup = async {
        match &source {
            Some(file) => file.load().await,
            None if desktop => config::ProfileSet::desktop().await,
            None => Ok(config::ProfileSet::default()),
        }
        .map(Some)
    };
    let Some(mut config) = or(stop, startup).await? else {
        return Ok(());
    };
    if let Some(window) = &config.window {
        target.admit(window)?;
    }
    if desktop {
        launch::check_user()?;
    }
    let ipc_reload = config.ipc_reload;
    let ipc_pick = config.ipc_pick;
    let ipc_pick_color = config.ipc_pick_color;
    let screen_reader = config.screen_reader;
    let mut reader = screen_reader.then(launch::Reader::new).transpose()?;
    let speech = reader.as_ref().map(launch::Reader::handle);
    let screencast = config.screencast;
    let global_shortcuts = config.global_shortcuts;
    let mut portal = if desktop {
        launch::Portal::new(socket, screencast, global_shortcuts)?
    } else {
        None
    };
    let xwayland = config.xwayland;
    // Reserve the child environment before binding either server. A stop
    // cancels login, not the worker that must retire any paths it created.
    let mut bridge = if desktop && xwayland {
        let mut reserve = pin!(launch::Xwayland::new(socket));
        let stop = async { Err(shutdown.as_mut().await) };
        match or(stop, async { Ok(reserve.as_mut().await) }).await {
            Ok(result) => Some(result?),
            Err(stopped) => {
                drop(reserve.await);
                return stopped;
            }
        }
    } else {
        None
    };
    let autostart = std::mem::take(&mut config.autostart);
    let shell_commands = std::mem::take(&mut config.shell);
    let clipboard_manager = config.clipboard_manager.take();
    let rules = std::mem::take(&mut config.rules);
    let overview_corners = std::mem::take(&mut config.overview_corners);
    let workspace_groups = std::mem::take(&mut config.workspace_groups);
    let server = Server::bind()?;
    let handle = server.handle();
    let fixed_apps = (!desktop && source.is_some()).then(|| config.graphics.private_apps.clone());
    let mut session = bind(socket, target, config, move || handle.binding())?;
    let mut export = Exports::native(connector, &session)?;
    if desktop {
        session.install_placement_rules(rules);
        session.install_overview_corners(overview_corners);
        session.install_workspace_groups(workspace_groups);
    }
    let launcher = desktop.then(|| launch::Launcher::new(socket, bridge.as_ref()));
    let mut locker = desktop.then(launch::Locker::default);
    let mut assist = launch::Assist::default();
    let mut shell = None;
    let publisher = server.handle();

    // Display, reload and IPC callbacks share one thread. Never hold a
    // borrow while another source can be polled.
    let session = RefCell::new(session);
    let redispatch = Cell::new(false);
    let requested = Cell::new(None);
    let display = async {
        #[cfg(feature = "test-input")]
        let profile = profile.map(compio::runtime::fd::PollFd::new).transpose()?;
        let watch = source.map(Source::watch).transpose()?;
        let requests = (desktop && ipc_reload).then_some(&publisher);
        let eligible = || {
            let session = session.borrow();
            let status = session.native_status().expect("bound native session");
            (status.active && !session.locked()).then(|| session.lock_revision())
        };
        let prepare = || async {
            let Some(watch) = &watch else {
                return pending().await;
            };
            watch.prepare(requests, eligible).await
        };
        let mut loading = pin!(prepare());
        let mut prepared = None;
        let apply = |config: config::ProfileSet| {
            if config.ipc_reload != ipc_reload {
                return Err(io::Error::other(
                    "changing desktop.ipc_reload requires restart",
                ));
            }
            if config.ipc_pick != ipc_pick {
                return Err(io::Error::other(
                    "changing desktop.ipc_pick requires restart",
                ));
            }
            if config.ipc_pick_color != ipc_pick_color {
                return Err(io::Error::other(
                    "changing desktop.ipc_pick_color requires restart",
                ));
            }
            if config.clipboard_manager != clipboard_manager {
                return Err(io::Error::other(
                    "changing desktop.clipboard_manager requires restart",
                ));
            }
            if config.screen_reader != screen_reader {
                return Err(io::Error::other(
                    "changing desktop.screen_reader requires restart",
                ));
            }
            if config.screencast != screencast {
                return Err(io::Error::other(
                    "changing desktop.screencast requires restart",
                ));
            }
            if config.global_shortcuts != global_shortcuts {
                return Err(io::Error::other(
                    "changing desktop.global_shortcuts requires restart",
                ));
            }
            if config.xwayland != xwayland {
                return Err(io::Error::other(
                    "changing desktop.xwayland requires restart",
                ));
            }
            if fixed_apps
                .as_ref()
                .is_some_and(|apps| *apps != config.graphics.private_apps)
            {
                return Err(io::Error::other(
                    "changing protected apps requires a restart",
                ));
            }
            update(
                &mut session.borrow_mut(),
                &publisher,
                Turn::Reload,
                |session| {
                    // The worker validated both input profiles, including
                    // the serialized keymap. Commit the scene and both
                    // pipelines together before either input profile can
                    // change.
                    if config
                        .keyboard
                        .as_ref()
                        .is_some_and(|keys| !keys.can_restore_minimized())
                        && session
                            .workspace_scene()
                            .is_some_and(|scene| scene.desktop().has_minimized())
                    {
                        return Err(io::Error::other(
                            "restore minimized windows before removing their restore shortcut",
                        ));
                    }
                    if config
                        .keyboard
                        .as_ref()
                        .is_some_and(|keys| !keys.can_recover_scratchpad())
                        && session.has_scratchpads()
                    {
                        return Err(io::Error::other(
                            "release scratchpads before removing their shortcuts",
                        ));
                    }
                    session.configure_scene(config.graphics, config.window)?;
                    session.reload_native(config.pads)?;
                    if let Some(keyboard) = config.keyboard {
                        session.install_keyboard(keyboard);
                    }
                    if desktop {
                        // Only enabled desktop sessions reach here. The
                        // profile already checked the duration; no partial
                        // timer change on a rejected graphics or input
                        // transaction.
                        session.set_idle_lock(config.idle_lock)?;
                        session.set_lock_display_off(config.lock_display_off)?;
                        session.cancel_pick();
                        session.install_placement_rules(config.rules);
                        session.install_overview_corners(config.overview_corners);
                        session.install_workspace_groups(config.workspace_groups);
                        session.set_show_fps(config.show_fps);
                    }
                    redispatch.set(true);
                    Ok(())
                },
            )
        };
        let mut picks = pin!(publisher.next_pick());
        let mut picker: Option<Pick> = None;
        let mut startup = Some((ready, autostart, shell_commands));
        let mut event = None;
        #[cfg(feature = "test-input")]
        let mut command = None;
        loop {
            if !dispatch(
                &session,
                &publisher,
                locker.as_mut(),
                portal.as_mut(),
                prepared.take(),
                eligible,
                apply,
            )? {
                return Ok(());
            }
            // Drain any seat revocation or lock deadline before accepting a
            // shortcut. Dispatch the balanced chord before yielding again.
            #[cfg(feature = "test-input")]
            if let Some(command) = command.take() {
                update(
                    &mut session.borrow_mut(),
                    &publisher,
                    Turn::Dispatch,
                    |session| chord(session, command),
                )?;
                continue;
            }
            {
                let session = session.borrow();
                if desktop {
                    report::publish(&publisher, &session);
                }
                if let Some(reader) = &mut reader {
                    reader.sync(session.feedback());
                }
                // Confirmation wakes waiters; it need not finish their writes.
                // Keep checking the interval until the last handoff. A new
                // cover can satisfy waiters but cannot revive an old receipt.
                if let Some(interval) = requested.get() {
                    if !publisher.lock_pending() {
                        requested.set(None);
                    } else if session.lock_interval() != Some(interval) {
                        requested.set(None);
                        publisher.interrupt_lock();
                    } else if session.lock_covered() {
                        publisher.lock_covered();
                    } else {
                        publisher.revoke_lock_receipts();
                    }
                }
            }
            // Publish first. A valid click can lose its placement, the user's
            // consent or the requesting socket in this same display batch.
            if picker.is_some()
                && let Poll::Ready(result) = session.borrow_mut().poll_pick()
            {
                let pick = picker.take().unwrap();
                if let Some(selection) = result {
                    report::picked(pick, selection);
                }
                redispatch.set(true);
            }
            // A connected desktop head may still be waiting for its first flip.
            let available = !desktop
                || ((startup.is_some() || bridge.is_some()) && presented(&session.borrow()));
            if let Some(bridge) = &mut bridge {
                bridge.sync(available);
            }
            // Consume the startup list once, never on reload or reactivation.
            if let Some((notify, commands, shell_commands)) = startup.take_if(|_| available) {
                notify();
                if let Some(launcher) = &launcher {
                    if !shell_commands.is_empty() || clipboard_manager.is_some() {
                        shell = Some(launch::Shell::new(
                            socket,
                            shell_commands,
                            clipboard_manager.clone(),
                        ));
                    }
                    for command in commands {
                        launcher.spawn(command);
                    }
                }
            }
            if let Some(shell) = &mut shell {
                shell.sync(&mut session.borrow_mut());
            }
            if let Some(launcher) = &launcher {
                let requests = std::iter::from_fn(|| session.borrow_mut().take_desktop_request());
                for request in requests {
                    match request {
                        Request::Spawn(command) => launcher.spawn(command),
                        Request::Assist { id, command } => {
                            let mut session = session.borrow_mut();
                            if session.assistance_recipient(id).is_some_and(|pid| {
                                bridge.as_ref().is_none_or(|bridge| bridge.independent(pid))
                            }) {
                                assist.request(&mut session, id, command);
                            } else {
                                session.end_assistance(id);
                            }
                        }
                        Request::Scratchpad { name, command } => {
                            match session.borrow_mut().open_scratchpad(&name) {
                                Ok(Some(peer)) => launcher.scratchpad(command, peer),
                                Ok(None) => (),
                                Err(error) => {
                                    eprintln!("yambaru: scratchpad launch failed: {error}")
                                }
                            }
                        }
                        Request::ReplaceTerminal { window, command } => {
                            match session.borrow_mut().open_terminal_child(window) {
                                Ok(Some((peer, guard))) => launcher.terminal(command, peer, guard),
                                Ok(None) => (),
                                Err(error) => {
                                    eprintln!("yambaru: terminal child launch failed: {error}")
                                }
                            }
                        }
                        Request::Quit => return Ok(()),
                    }
                }
                // Recheck offers after dispatch and reload, even when a lock
                // or seat change prevented any new requests.
                assist.sync(&mut session.borrow_mut());
            }
            export.dispatch(&mut session.borrow_mut(), event);
            let deadline = session.borrow().deadline();
            let ready = poll_fn(|cx| {
                if redispatch.replace(false)
                    || launcher
                        .as_ref()
                        .is_some_and(|l| l.poll_exit(cx).is_ready())
                {
                    return Poll::Ready(Ok(()));
                }
                session.borrow().poll_ready(cx)
            });
            let supervisor = async {
                let Some(locker) = &mut locker else {
                    return pending().await;
                };
                locker.wait().await;
                Ok(None)
            };
            let assistance = async {
                if let Some(id) = assist.wait().await {
                    // Withdraw before dispatching any buffered requests from
                    // a connection inherited past the direct child's exit.
                    session.borrow_mut().end_assistance(id);
                }
                Ok(None)
            };
            let broker = async {
                let Some(portal) = &mut portal else {
                    return pending().await;
                };
                portal.wait().await;
                portal.revoke_exited(&mut session.borrow_mut());
                Ok(None)
            };
            let admission = async {
                let Some(shell) = &mut shell else {
                    return pending().await;
                };
                shell.wait().await;
                shell.revoke_exited(&mut session.borrow_mut());
                Ok(None)
            };
            let satellite = async {
                let Some(bridge) = &mut bridge else {
                    return pending().await;
                };
                bridge.wait().await?;
                Ok(None)
            };
            let announcements = async {
                let Some(reader) = &mut reader else {
                    return pending().await;
                };
                reader.wait().await;
                Ok(None)
            };
            let selection = async {
                if !desktop || !(ipc_pick || ipc_pick_color) {
                    return pending().await;
                }
                if let Some(active) = &mut picker {
                    active.cancelled().await;
                    session.borrow_mut().cancel_pick();
                    picker = None;
                } else {
                    let request = picks.as_mut().await;
                    picks.set(publisher.next_pick());
                    if request.pending() {
                        let opened = match request.kind() {
                            PickKind::Window => {
                                ipc_pick && session.borrow_mut().begin_window_pick()
                            }
                            PickKind::Color => {
                                ipc_pick_color && session.borrow_mut().begin_color_pick()
                            }
                        };
                        if opened {
                            picker = Some(request);
                        } else {
                            request.unavailable();
                        }
                    }
                }
                Ok(None)
            };
            let image = async { export.wait().await.map(Some) };
            // Keep the same read across other wakes. Once ready, carry its
            // result through next's fairness yield to the next dispatch.
            let settings = async {
                prepared = Some(loading.as_mut().await?);
                loading.set(prepare());
                Ok(None)
            };
            let services = or(assistance, or(broker, or(admission, or(satellite, image))));
            let wake = or(supervisor, or(selection, or(announcements, services)));
            #[cfg(feature = "test-input")]
            let wake = or(wake, async {
                use rustix::net::{RecvFlags, recv};

                let Some(fd) = &profile else {
                    return pending().await;
                };
                fd.read_ready().await?;
                let mut byte = [0];
                let (_, len) = recv(&**fd, &mut byte[..], RecvFlags::DONTWAIT)?;
                if len == 0 {
                    return Err(io::Error::other("--profile-fd: peer closed"));
                }
                command = Some(byte[0]);
                Ok(None)
            });
            event = next(ready, deadline, or(settings, wake))
                .await?
                .transpose()?
                .flatten();
        }
    };
    let mut result = Ok(());
    let stop = async { result = or(shutdown, display).await };
    let sample = || report::sample(&session.borrow());
    let settled = if desktop {
        let lock = || {
            // Revoke and redact in the accepting inbox turn, before another
            // request can sample the desktop. Only dispatch can confirm it.
            let mut session = session.borrow_mut();
            let revision = session.lock_revision();
            session.request_lock();
            let interval = session.lock_interval();
            let previous = requested.replace(interval);
            if session.lock_revision() != revision {
                if let Some(speech) = &speech {
                    speech.revoke();
                }
                publisher.revoke_native();
                // A repeat can reap a dead locker before the next dispatch.
                if previous == interval {
                    publisher.revoke_lock_receipts();
                } else if previous.is_some() {
                    publisher.interrupt_lock();
                }
            }
            report::publish(&publisher, &session);
            redispatch.set(true);
            interval.is_some()
        };
        server.run_desktop(stop, sample, lock).await
    } else {
        server.run_native(stop, sample).await
    };
    if let Some(speech) = speech {
        speech.revoke();
    }
    assist.revoke(&mut session.borrow_mut());
    // Revoke portal grants before draining GPU and scanout uses, even on
    // a failed display or IPC turn. A late helper exec must not delay this.
    let drain = async {
        let mut session = session.into_inner();
        let stopped = match portal {
            Some(portal) => portal.settle(&mut session).await,
            None => Ok(()),
        };
        stopped.and(session.drain().await)
    };
    let ((), drained) = zip(assist.settle(), drain).await;
    if let Some(locker) = locker {
        locker.settle().await;
    }
    if let Some(shell) = shell {
        shell.settle().await;
    }
    if let Some(launcher) = launcher {
        launcher.settle().await;
    }
    // In-flight ordinary execs must finish before the reserved display goes
    // away.
    let retired = match bridge {
        Some(bridge) => bridge.settle().await,
        None => Ok(()),
    };
    let closed = match reader {
        Some(reader) => reader.settle().await,
        None => Ok(()),
    };
    result.and(settled).and(drained).and(retired).and(closed)
}

fn bind(
    socket: &str,
    target: Target<'_>,
    config: config::ProfileSet,
    binding: impl FnMut() + 'static,
) -> io::Result<Session> {
    let desktop = target.desktop();
    let mut session = match target {
        Target::Native(driver) => Session::bind_native(socket, driver, config.pads, binding)?,
        Target::Desktop(driver) => Session::bind_desktop(socket, driver, config.pads, binding)?,

        #[cfg(feature = "test-input")]
        Target::Workspaces(provider) => {
            let mut session = Session::bind_vkms_workspaces(socket, config.pads, binding)?;
            if let Some(provider) = provider {
                session.admit_input_method(provider)?;
            }
            session
        }

        #[cfg(feature = "test-input")]
        Target::Render { desktop } => {
            // Only the initial profile can opt a non-desktop guest into
            // workspaces.
            if desktop {
                Session::bind_vkms_desktop(socket, config.pads, binding)?
            } else if config.window.is_some() {
                Session::bind_vkms_scene(socket, config.pads, binding)?
            } else {
                Session::bind_vkms(socket, config.pads, binding)?
            }
        }
    };
    if desktop {
        session.set_idle_lock(config.idle_lock)?;
        session.set_lock_display_off(config.lock_display_off)?;
        session.set_show_fps(config.show_fps);
    }
    session.configure_scene(config.graphics, config.window)?;
    if let Some(keyboard) = config.keyboard {
        session.install_keyboard(keyboard);
    }
    Ok(session)
}

#[cfg(any(test, feature = "test-input"))]
fn check_guest(
    driver: Option<&str>,
    desktop: bool,
    workspaces: bool,
    render: bool,
) -> io::Result<()> {
    if desktop && workspaces {
        return Err(io::Error::other(
            "--desktop conflicts with YAMBARU_WORKSPACES_VKMS",
        ));
    }
    if desktop && render && driver != Some("vkms") {
        return Err(io::Error::other(
            "the render guest requires --drm-driver vkms",
        ));
    }
    if !workspaces {
        return Ok(());
    }
    if driver != Some("vkms") {
        return Err(io::Error::other(
            "YAMBARU_WORKSPACES_VKMS requires --drm-driver vkms",
        ));
    }
    if render {
        return Err(io::Error::other(
            "YAMBARU_WORKSPACES_VKMS conflicts with YAMBARU_RENDER_VKMS",
        ));
    }
    Ok(())
}

#[test]
fn workspace_guest_rejects_automatic_or_physical_drm_and_the_render_guest() {
    assert!(check_guest(None, false, true, false).is_err());
    assert!(check_guest(Some("amdgpu"), false, true, false).is_err());
    assert!(check_guest(Some("vkms"), false, true, true).is_err());
}

#[test]
fn desktop_render_guest_requires_explicit_vkms_and_no_workspace_provider() {
    assert!(check_guest(Some("vkms"), true, false, false).is_ok());
    assert!(check_guest(Some("vkms"), true, false, true).is_ok());
    assert!(check_guest(None, true, false, true).is_err());
    assert!(check_guest(Some("vkms"), true, true, true).is_err());
    assert!(check_guest(Some("vkms"), true, true, false).is_err());
    assert!(check_guest(Some("amdgpu"), true, false, true).is_err());
}
