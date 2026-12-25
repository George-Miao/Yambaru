use std::{
    env,
    process::{Child, Command},
};

use rustix::io::Errno;
use support::{DISPLAY, IPC, Input, TIMEOUT, isolated, session};
use yambaru::{Backend, Driver};

mod foot;
mod headless;
mod ipc;

#[path = "../support/mod.rs"]
mod support;

#[test]
#[ignore = "requires the pinned shell and YAM_BIN; run cargo xtask verify S01"]
fn two_clients() {
    isolated(
        "two_clients",
        |_, exe| Command::new(exe),
        |runtime| {
            let run = |driver| {
                session(runtime, driver, Backend::Headless, |input| {
                    let subscription = ipc::exercise(input);
                    headless::run(runtime, input, &subscription);
                    subscription
                })
                .finish();
            };
            run(Driver::Polling);
            match Driver::IoUring.runtime() {
                Ok(driver) => assert!(driver.driver_type().is_iouring()),
                Err(error)
                    if matches!(
                        Errno::from_io_error(&error),
                        Some(Errno::PERM | Errno::ACCESS | Errno::NOSYS)
                    ) =>
                {
                    eprintln!("io_uring unavailable: {error}");
                    return;
                }
                Err(error) => panic!("io_uring startup failed: {error}"),
            }
            run(Driver::IoUring);
        },
    );
}

#[test]
#[ignore = "requires Weston, foot and pinned fonts; run cargo xtask verify S01"]
fn nested_foot() {
    isolated("nested_foot", foot::weston, |runtime| {
        assert_eq!(env::var("WAYLAND_DISPLAY").unwrap(), "parent");
        session(runtime, Driver::Auto, Backend::Nested, foot::run);
    });
}

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
