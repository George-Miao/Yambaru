use std::fs::{self, Permissions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use nix::sys::signal::{SIGINT, SIGTERM, Signal, kill};
use nix::unistd::Pid;
use rustix::event::{PollFd, PollFlags, poll};
use tempfile::TempDir;

#[path = "session/virtual_output.rs"]
mod virtual_output;

struct Session(Child);

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn runtime() -> TempDir {
    tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
        .unwrap()
}

fn command(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_yambaru"));
    command
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .env_remove("YAMBARU_SOCKET")
        .env("XDG_RUNTIME_DIR", dir)
        .arg("--headless")
        .stdout(Stdio::piped());
    command
}

impl Session {
    fn start(command: &mut Command, name: &str, driver: &str) -> Self {
        let mut session = Self(
            command
                .args(["--socket", name, "--driver", driver])
                .spawn()
                .unwrap(),
        );
        session.wait_for(PollFlags::IN);
        let mut line = String::new();
        BufReader::new(session.0.stdout.as_mut().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert!(
            line.starts_with(&format!("WAYLAND_DISPLAY={name} driver=")),
            "{line}"
        );
        if driver != "auto" {
            assert!(line.ends_with(&format!("={driver}\n")), "{line}");
        }
        session
    }

    fn wait_for(&self, flags: PollFlags) {
        let out = PollFd::new(self.0.stdout.as_ref().unwrap(), flags);
        let limit = Duration::from_secs(3).try_into().unwrap();
        assert_ne!(
            poll(&mut [out], Some(&limit)).unwrap(),
            0,
            "session timed out"
        );
    }

    fn signal(&self, signal: Signal) {
        kill(Pid::from_raw(self.0.id() as i32), signal).unwrap();
    }

    fn stop(mut self, signal: Signal) {
        self.signal(signal);
        self.wait_for(PollFlags::HUP);
        assert!(self.0.wait().unwrap().success());
    }
}

#[test]
fn signals_bypass_occupied_ipc_and_only_release_owned_endpoints() {
    let runtime = runtime();
    let dir = runtime.path();
    let first = Session::start(&mut command(dir), "first", "polling");
    let ipc = dir.join("second.sock");
    let second = Session::start(command(dir).env("YAMBARU_SOCKET", &ipc), "second", "auto");
    // A distinct IPC name still cannot claim the first display.
    let collision = dir.join("collision.sock");
    let mut duplicate = Session(
        command(dir)
            .env("YAMBARU_SOCKET", &collision)
            .args(["--socket", "first"])
            .spawn()
            .unwrap(),
    );
    duplicate.wait_for(PollFlags::HUP);
    assert!(!duplicate.0.wait().unwrap().success());
    assert!(!collision.exists());
    UnixStream::connect(dir.join("first")).unwrap();

    let mut stalled = Vec::new();
    for _ in 0..33 {
        let mut stream = UnixStream::connect(dir.join("yambaru.sock")).unwrap();
        stream.write_all(&[0]).unwrap();
        stalled.push(stream);
    }
    first.stop(SIGINT);
    assert!(!dir.join("first").exists());
    assert!(!dir.join("yambaru.sock").exists());
    UnixStream::connect(dir.join("second")).unwrap();
    UnixStream::connect(ipc).unwrap();
    second.stop(SIGTERM);
    assert!(fs::read_dir(dir).unwrap().next().is_none());
}
