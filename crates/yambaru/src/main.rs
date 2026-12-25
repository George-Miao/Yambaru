mod kms;
mod pad;
mod vulkan;
mod wayland;

use std::fmt::Display;
use std::io;
use std::os::fd::AsFd;
use std::process::ExitCode;

use clap::{ArgGroup, Parser};
use compio::runtime::fd::PollFd;
use nix::sys::signal::{SIGINT, SIGTERM, SigSet};
use nix::sys::signalfd::{SfdFlags, SignalFd};
use yambaru::{Backend, Driver};

#[derive(Parser)]
#[command(group(ArgGroup::new("mode").required(true).args(["probe", "headless", "nested"])))]
struct Args {
    /// Report native capabilities without starting a session.
    #[arg(long)]
    probe: bool,

    /// Query a dedicated open KMS descriptor on stdin.
    #[arg(long, conflicts_with_all = ["headless", "nested"])]
    kms_stdin: bool,

    /// Serve clients on virtual outputs.
    #[arg(long)]
    headless: bool,

    /// Present in a window on the parent Wayland display.
    #[arg(long)]
    nested: bool,

    /// Wayland socket name in XDG_RUNTIME_DIR.
    #[arg(long, default_value = "yambaru-0", conflicts_with = "probe")]
    socket: String,

    /// Select the session completion driver.
    #[arg(long, value_enum, default_value = "auto", conflicts_with = "probe")]
    driver: Driver,
}

fn main() -> ExitCode {
    let args = Args::parse();
    if args.probe {
        probe(args.kms_stdin);
    } else if let Err(error) = start(args) {
        eprintln!("yambaru: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn start(args: Args) -> io::Result<()> {
    // Block before starting the runtime so all workers inherit the mask.
    // Keep both signals blocked through settlement, until process exit.
    let mut mask = SigSet::empty();
    mask.add(SIGINT);
    mask.add(SIGTERM);
    mask.thread_block()?;
    let fd = SignalFd::with_flags(&mask, SfdFlags::SFD_NONBLOCK | SfdFlags::SFD_CLOEXEC)?;
    let backend = if args.nested {
        Backend::Nested
    } else {
        Backend::Headless
    };
    let runtime = args.driver.runtime()?;
    let driver = if runtime.driver_type().is_iouring() {
        "io-uring"
    } else {
        "polling"
    };
    runtime.block_on(yambaru::run(
        backend,
        &args.socket,
        || println!("WAYLAND_DISPLAY={} driver={driver}", args.socket),
        async { PollFd::new(fd)?.read_ready().await },
    ))
}

const PAD: &str = "touchpad.native_drag+resolution";

fn probe(kms_stdin: bool) {
    pad::library();
    if let Err(error) = touchpads() {
        pending(PAD, error);
    }
    if let Err(error) = wayland::probe() {
        pending("wayland.color_protocols", error);
    }
    if let Err(error) = vulkan::probe() {
        pending("vulkan.dmabuf_import+fences", error);
    }
    if kms_stdin {
        if let Err(error) = kms::inspect(io::stdin().as_fd()) {
            pending("kms.properties", format_args!("stdin: {error}"));
        }
    } else {
        pending(
            "kms.properties",
            "pass --kms-stdin with a dedicated open KMS fd",
        );
    }
}

fn touchpads() -> io::Result<()> {
    let mut devices = udev::Enumerator::new()?;
    devices.match_subsystem("input")?;
    devices.match_sysname("event*")?;
    devices.match_property("ID_INPUT_TOUCHPAD", "1")?;
    let mut found = false;
    for device in devices.scan_devices()? {
        let Some(path) = device.devnode() else {
            continue;
        };
        found = true;
        println!("{PAD}.node={}", path.display());
        if let Err(error) = pad::inspect(path) {
            pending(PAD, error);
        }
    }
    if !found {
        pending(PAD, "no matching udev device nodes");
    }
    Ok(())
}

fn capability(name: impl Display, supported: bool, fallback: &str) {
    if supported {
        println!("{name}=supported shim=none");
    } else {
        println!("{name}=unsupported fallback={fallback}");
    }
}

fn pending(name: impl Display, reason: impl Display) {
    println!("{name}=pending reason={reason}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_descriptor_is_not_a_session_option() {
        for mode in ["--headless", "--nested"] {
            let result = Args::try_parse_from(["yambaru", mode, "--kms-stdin"]);
            assert!(
                matches!(result, Err(e) if e.kind() == clap::error::ErrorKind::ArgumentConflict)
            );
        }
    }

    #[test]
    fn vanished_device_is_not_negative_capability_evidence() {
        let gone = std::path::Path::new("/proc/self/fd/-1");
        assert_eq!(
            pad::inspect(gone).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }
}
