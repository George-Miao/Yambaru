use std::mem::MaybeUninit;
use std::os::fd::AsFd;
use std::process::Command;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::Duration;
use std::{io, thread};

use super::Source;
use crate::dmabuf::snapshot::{END, READ, sync};

// One reaper per reader, created before any child. Closing the sender is
// sufficient on normal teardown, including while startup is stalled. Never
// wait for a process, or for a wedged exporter, on the compositor thread.
#[derive(Debug)]
pub(super) struct Process {
    stop: SyncSender<Source>,
    reaped: Receiver<()>,
}

impl Process {
    pub fn start(mut command: Command) -> io::Result<Self> {
        // Child::kill relies on an unreaped child reserving its PID. Never
        // spawn if a launcher enabled auto-reaping or installed a handler
        // that could reap our process. Do not change the inherited policy.
        let mut action = MaybeUninit::<libc::sigaction>::uninit();
        // SAFETY: A null new handler only queries the disposition. On success
        // sigaction initializes the previous handler and flags in `action`.
        // The rest of libc's mask storage may be uninitialized.
        let (handler, flags) = unsafe {
            if libc::sigaction(libc::SIGCHLD, std::ptr::null(), action.as_mut_ptr()) != 0 {
                return Err(io::Error::last_os_error());
            }
            let saved = action.as_ptr();
            ((*saved).sa_sigaction, (*saved).sa_flags)
        };
        if handler != libc::SIG_DFL || flags & libc::SA_NOCLDWAIT != 0 {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let (stop, requests) = sync_channel::<Source>(1);
        let (done, reaped) = sync_channel(1);
        thread::Builder::new()
            .name("dmabuf-reaper".into())
            .spawn(move || {
                let Ok(mut child) = command.spawn() else {
                    return;
                };
                drop(command);
                let interrupted = requests.recv().ok();
                let _ = child.kill();
                if child.wait().is_err() {
                    // No proof the child stopped reading. Keep the allocation
                    // pinned, just as on unclean renderer shutdown.
                    std::mem::forget(interrupted);
                    return;
                }
                if let Some(source) = interrupted {
                    let _ = sync(source.fd.as_fd(), READ | END);
                }
                let _ = done.send(());
            })?;
        Ok(Self { stop, reaped })
    }

    pub fn abort(self, source: Source) -> bool {
        // The task normally retires the failed read immediately. If a kernel
        // wait persists, the reaper keeps the source and release obligation.
        source.defer();
        self.stop.send(source).is_ok()
            && self.reaped.recv_timeout(Duration::from_millis(100)).is_ok()
    }
}
