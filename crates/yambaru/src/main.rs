mod kms;
mod native;
mod pad;
mod vulkan;
mod wayland;

use std::fmt::Display;
use std::io;
use std::os::fd::AsFd;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{ArgGroup, Parser};
use compio::runtime::fd::PollFd;
use nix::sys::signal::{SIGINT, SIGTERM, SIGUSR1, SigSet};
use nix::sys::signalfd::{SfdFlags, SignalFd};
use yambaru::{Backend, Driver};

#[derive(Parser)]
#[command(group(ArgGroup::new("mode").required(true).args(["probe", "headless", "nested", "native"])))]
struct Args {
    /// Report native capabilities without starting a session.
    #[arg(long)]
    probe: bool,

    /// Query a dedicated open KMS descriptor on stdin.
    #[arg(long, conflicts_with_all = ["headless", "nested", "native"])]
    kms_stdin: bool,

    /// Serve clients on virtual outputs.
    #[arg(long)]
    headless: bool,

    /// Present in a window on the parent Wayland display.
    #[arg(long)]
    nested: bool,

    /// Acquire the active seat, input devices and DRM display.
    #[arg(long)]
    native: bool,

    /// Restrict native DRM selection to this kernel driver.
    #[arg(
        long,
        conflicts_with_all = ["probe", "headless", "nested"],
        value_parser = clap::builder::NonEmptyStringValueParser::new()
    )]
    drm_driver: Option<String>,

    /// Native output, scene and touchpad settings in TOML.
    #[arg(long, conflicts_with_all = ["probe", "headless", "nested"], value_name = "PATH")]
    config: Option<PathBuf>,

    /// Arm one private SDR PNG export per SIGUSR1 for this native connector.
    #[arg(
        long,
        conflicts_with_all = ["probe", "headless", "nested"],
        value_name = "CONNECTOR",
        value_parser = clap::builder::NonEmptyStringValueParser::new()
    )]
    export_sdr: Option<String>,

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
    // Keep signals blocked through settlement, until process exit.
    let mut mask = SigSet::empty();
    mask.add(SIGINT);
    mask.add(SIGTERM);
    let fd = SignalFd::with_flags(&mask, SfdFlags::SFD_NONBLOCK | SfdFlags::SFD_CLOEXEC)?;
    // Also block USR1 when unarmed. It must never act as a shutdown signal.
    mask.add(SIGUSR1);
    mask.thread_block()?;
    let config = args.config.map(native::Source::new).transpose()?;
    let runtime = args.driver.runtime()?;
    let driver = if runtime.driver_type().is_iouring() {
        "io-uring"
    } else {
        "polling"
    };
    let ready = || println!("WAYLAND_DISPLAY={} driver={driver}", args.socket);
    let shutdown = async { PollFd::new(fd)?.read_ready().await };
    if args.native {
        return runtime.block_on(native::run(
            &args.socket,
            args.drm_driver.as_deref(),
            config,
            args.export_sdr,
            ready,
            shutdown,
        ));
    }
    let backend = if args.nested {
        Backend::Nested
    } else {
        Backend::Headless
    };
    runtime.block_on(yambaru::run(backend, &args.socket, ready, shutdown))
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
        for mode in ["--headless", "--nested", "--native"] {
            let result = Args::try_parse_from(["yambaru", mode, "--kms-stdin"]);
            assert!(
                matches!(result, Err(e) if e.kind() == clap::error::ErrorKind::ArgumentConflict)
            );
        }
    }

    #[test]
    fn native_options_require_explicit_ownership() {
        for option in ["--drm-driver", "--config", "--export-sdr"] {
            assert!(Args::try_parse_from(["yambaru", option, "x"]).is_err());
            for mode in ["--probe", "--headless", "--nested"] {
                assert!(Args::try_parse_from(["yambaru", mode, option, "x"]).is_err());
            }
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
