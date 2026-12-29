use std::io;
use std::path::{Path, PathBuf};

use compio::runtime::fd::PollFd;
use futures_lite::future::or;
use nix::sys::signalfd::SignalFd;
use yambaru_ipc::{Handle, Reload};

use super::{Policy, ProfileSet, Source, load};

pub(in crate::native) struct Watch {
    signal: PollFd<SignalFd>,
    path: PathBuf,
    policy: Policy,
}

impl Source {
    pub(in crate::native) fn watch(self) -> io::Result<Watch> {
        Ok(Watch {
            signal: PollFd::new(self.signal)?,
            path: self.path,
            policy: if self.desktop {
                Policy::DesktopReload
            } else {
                Policy::Native
            },
        })
    }
}

impl Watch {
    pub(in crate::native) async fn prepare(
        &self,
        requests: Option<&Handle>,
        eligible: impl Fn() -> Option<u64>,
    ) -> io::Result<Prepared> {
        reload(&self.signal, &self.path, self.policy, requests, eligible).await
    }
}

pub(in crate::native) struct Prepared {
    profile: io::Result<ProfileSet>,
    lease: Option<(Reload, u64)>,
}

pub(super) async fn reload(
    signal: &PollFd<SignalFd>,
    path: &Path,
    policy: Policy,
    requests: Option<&Handle>,
    eligible: impl Fn() -> Option<u64>,
) -> io::Result<Prepared> {
    // Register only while idle. Claim a reserved request first, without
    // consuming a concurrent HUP. A fresh registration starts pending, so
    // coalesced signals get their own read before another IPC admission.
    let lease = loop {
        let hangup = async { signal.read_ready().await.map(|_| None) };
        let trigger = match requests {
            Some(handle) => or(async { Ok(Some(handle.next_reload().await)) }, hangup).await?,
            None => hangup.await?,
        };
        match trigger {
            Some(request) => {
                let Some(revision) = eligible() else {
                    request.unavailable();
                    continue;
                };
                if request.pending() {
                    break Some((request, revision));
                }
            }
            None if signal.read_signal()?.is_some() => break None,
            None => (),
        }
    };
    Ok(Prepared {
        profile: load(path, policy).await,
        lease,
    })
}

impl Prepared {
    // A completed read is not authority to install. The session first
    // dispatches under the old policy, then settles without another yield.
    pub(in crate::native) fn settle(
        self,
        eligible: impl FnOnce() -> Option<u64>,
        apply: impl FnOnce(ProfileSet) -> io::Result<()>,
    ) {
        let commit = || self.profile.and_then(apply);
        match self.lease {
            None => match commit() {
                Ok(()) => eprintln!("yambaru: config reload accepted"),
                Err(error) => eprintln!("yambaru: config reload rejected: {error}"),
            },
            Some((request, before)) if eligible() != Some(before) => request.unavailable(),
            Some((request, _)) if request.pending() => match commit() {
                Ok(()) => request.applied(),
                Err(_) => request.rejected(),
            },
            Some(_) => (),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::fs::{self, Permissions};
    use std::io::Write;
    use std::net::Shutdown;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    use compio::time::timeout;
    use nix::sys::signal::{SIGHUP, SigSet, raise};
    use yambaru::Driver;
    use yambaru_ipc::{Client, Command, Failure, Outcome, Request, Server};

    use super::*;

    const SETTINGS: &str = "version=1\ndesktop.ipc_reload=true\nscene.private_apps=['chat']";

    fn private_dir() -> tempfile::TempDir {
        tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
            .unwrap()
    }

    async fn request(path: &Path) -> Outcome {
        let mut client = Client::send(path, Request::new(1, Command::Reload))
            .await
            .unwrap();
        client.next().await.unwrap().unwrap().result
    }

    #[test]
    fn interrupted_request_preserves_pending_hangup_and_next_read() {
        let dir = private_dir();
        let path = dir.path().join("settings");
        fs::write(&path, SETTINGS).unwrap();
        let mask = SigSet::thread_get_mask().unwrap();
        let source = Source::new(path.clone(), true).unwrap();
        Driver::Polling.runtime().unwrap().block_on(async {
            let socket = dir.path().join("ipc");
            let server = Server::bind_at(&socket).unwrap();
            let handle = server.handle();
            let (applied, changes) = async_channel::bounded(2);
            let revision = Cell::new(None);
            let eligible = || {
                let before = revision.get();
                if before == Some(1) {
                    // An intervening lock and unlock leaves the desktop active
                    // again. A HUP arriving after claim is still independent.
                    revision.set(Some(3));
                    raise(SIGHUP).unwrap();
                }
                before
            };
            let run = server.run(async {
                let watch = source.watch().unwrap();
                loop {
                    let prepared = watch.prepare(Some(&handle), eligible).await.unwrap();
                    prepared.settle(eligible, |profile| {
                        applied.try_send(profile.graphics.private_apps).unwrap();
                        Ok(())
                    });
                }
            });
            let check = async {
                let unavailable = Outcome::Error {
                    error: Failure::Unavailable,
                };
                assert_eq!(request(&socket).await, unavailable);
                revision.set(Some(1));
                assert_eq!(request(&socket).await, unavailable);
                assert_eq!(changes.recv().await.unwrap(), ["chat"]);

                fs::write(&path, "version=1\ninclude=['missing']")?;
                assert_eq!(
                    request(&socket).await,
                    Outcome::Error {
                        error: Failure::Rejected
                    }
                );
                fs::write(
                    &path,
                    "version=1\ndesktop.ipc_reload=true\nscene.private_apps=[]",
                )?;
                assert_eq!(
                    request(&socket).await,
                    Outcome::Reloaded {
                        epoch: handle.snapshot().epoch
                    }
                );
                assert!(changes.try_recv().unwrap().is_empty());
                Ok(())
            };
            timeout(Duration::from_secs(3), or(check, run))
                .await
                .unwrap()
                .unwrap();
        });
        mask.thread_set_mask().unwrap();
    }

    #[cfg(feature = "test-input")]
    #[test]
    fn due_idle_lock_preempts_a_prepared_reload() {
        use std::cell::RefCell;
        use std::time::Instant;
        use std::{env, process};

        use yambaru_wayland::Session;

        use crate::native::{Turn, dispatch, update};

        // This test binds a real Wayland listener. Give it its own runtime
        // without mutating the parallel test runner's environment.
        const RUNTIME: &str = "YAMBARU_IDLE_RELOAD_RUNTIME";
        let Some(runtime) = env::var_os(RUNTIME) else {
            let dir = private_dir();
            let status = process::Command::new(env::current_exe().unwrap())
                .args([
                    "--exact",
                    "native::config::watch::tests::due_idle_lock_preempts_a_prepared_reload",
                    "--nocapture",
                ])
                .env(RUNTIME, dir.path())
                .env("XDG_RUNTIME_DIR", dir.path())
                .env_remove("YAMBARU_SOCKET")
                .env_remove("WAYLAND_DISPLAY")
                .env_remove("WAYLAND_SOCKET")
                .status()
                .unwrap();
            assert!(status.success());
            assert!(dir.path().join("complete").is_file());
            return;
        };
        assert_eq!(env::var_os("XDG_RUNTIME_DIR").as_ref(), Some(&runtime));
        let mask = SigSet::thread_get_mask().unwrap();
        for due in [true, false] {
            let dir = private_dir();
            let path = dir.path().join("settings");
            fs::write(
                &path,
                "version=1\ndesktop.ipc_reload=true\ndesktop.idle_lock_seconds=60",
            )
            .unwrap();
            let source = Source::new(path.clone(), true).unwrap();
            Driver::Polling.runtime().unwrap().block_on(async {
                let login = source.load().await.unwrap();
                let mut session = Session::bind_desktop_headless("reload-idle", || {}).unwrap();
                session.set_idle_lock(login.idle_lock).unwrap();
                session.dispatch().unwrap();
                let privacy = session.privacy_revision();
                let session = RefCell::new(session);
                let eligible = || {
                    let session = session.borrow();
                    (!session.locked()).then(|| session.lock_revision())
                };
                let socket = dir.path().join("ipc");
                let server = Server::bind_at(&socket).unwrap();
                let handle = server.handle();
                // Remove the timer and change live capture policy together.
                fs::write(&path, SETTINGS).unwrap();
                let watch = source.watch().unwrap();
                let run = server.run(async {
                    let prepared = watch.prepare(Some(&handle), eligible).await.unwrap();
                    assert_eq!(prepared.profile.as_ref().unwrap().idle_lock, None);
                    if due {
                        let at = session.borrow_mut().backdate_idle_lock().unwrap();
                        assert!(at <= Instant::now());
                    }
                    assert!(!session.borrow().locked());
                    assert!(
                        dispatch(
                            &session,
                            &handle,
                            None,
                            None,
                            Some(prepared),
                            eligible,
                            |config| {
                                update(
                                    &mut session.borrow_mut(),
                                    &handle,
                                    Turn::Reload,
                                    |session| {
                                        session.configure_scene(config.graphics, config.window)?;
                                        session.set_idle_lock(config.idle_lock)
                                    },
                                )
                            },
                        )
                        .unwrap()
                    );
                    std::future::pending().await
                });
                let check = async {
                    let result = request(&socket).await;
                    let session = session.borrow();
                    if due {
                        assert_eq!(
                            result,
                            Outcome::Error {
                                error: Failure::Unavailable
                            }
                        );
                        assert!(session.locked());
                        assert_eq!(session.privacy_revision(), privacy);
                    } else {
                        assert_eq!(
                            result,
                            Outcome::Reloaded {
                                epoch: handle.snapshot().epoch
                            }
                        );
                        assert!(!session.locked());
                        assert_ne!(session.privacy_revision(), privacy);
                    }
                    Ok(())
                };
                timeout(Duration::from_secs(3), or(check, run))
                    .await
                    .unwrap()
                    .unwrap();
            });
        }
        mask.thread_set_mask().unwrap();
        fs::File::create_new(Path::new(&runtime).join("complete")).unwrap();
    }

    #[test]
    fn withdrawal_after_preparation_cannot_replace_the_live_profile() {
        let dir = private_dir();
        let path = dir.path().join("settings");
        fs::write(&path, SETTINGS).unwrap();
        let mask = SigSet::thread_get_mask().unwrap();
        let source = Source::new(path.clone(), true).unwrap();
        Driver::Polling.runtime().unwrap().block_on(async {
            let mut active = source.load().await.unwrap();
            fs::write(
                &path,
                "version=1\ndesktop.ipc_reload=true\nscene.private_apps=[]",
            )
            .unwrap();
            let socket = dir.path().join("ipc");
            let server = Server::bind_at(&socket).unwrap();
            let handle = server.handle();
            // Retain synchronous shutdown authority so EOF is visible at the
            // commit check, before the next server turn can observe it.
            let mut peer = UnixStream::connect(&socket).unwrap();
            let request = br#"{"version":1,"id":7,"command":"reload"}"#;
            peer.write_all(&(request.len() as u32).to_be_bytes())
                .unwrap();
            peer.write_all(request).unwrap();
            let signal = PollFd::new(source.signal).unwrap();
            let claimed = Cell::new(false);
            let eligible = || {
                if claimed.replace(true) {
                    peer.shutdown(Shutdown::Both).unwrap();
                }
                Some(1)
            };
            let run = server.run(async {
                let prepared = reload(
                    &signal,
                    &path,
                    Policy::DesktopReload,
                    Some(&handle),
                    eligible,
                )
                .await
                .unwrap();
                prepared.settle(eligible, |next| {
                    active = next;
                    Ok(())
                });
            });
            timeout(Duration::from_secs(3), run).await.unwrap().unwrap();
            assert!(claimed.get());
            assert_eq!(active.graphics.private_apps, ["chat"]);
        });
        mask.thread_set_mask().unwrap();
    }
}
