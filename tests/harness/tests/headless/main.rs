use std::env;
use std::process::{Child, Command};

use support::{DISPLAY, IPC, Input, TIMEOUT, isolated, session};
use yambaru::Backend;

mod clients;
mod foot;
mod ipc;

#[path = "../support/mod.rs"]
mod support;

#[test]
#[ignore = "requires the pinned shell and YAM_BIN; run cargo xtask headless"]
fn two_clients() {
    isolated(
        "two_clients",
        |_, exe| Command::new(exe),
        |runtime| {
            session(runtime, Backend::Headless, |input| {
                let subscription = ipc::exercise(input);
                clients::run(runtime, input, &subscription);
                subscription
            })
            .finish();
        },
    );
}

#[test]
#[ignore = "requires Weston, foot and pinned fonts; run cargo xtask headless"]
fn nested_foot() {
    isolated("nested_foot", foot::weston, |runtime| {
        assert_eq!(env::var("WAYLAND_DISPLAY").unwrap(), "parent");
        session(runtime, Backend::Nested, foot::run);
    });
}

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
