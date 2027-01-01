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
use yambaru_wayland::VirtualDisplay;

#[derive(Parser)]
#[command(group(ArgGroup::new("mode").required(true).args(["probe", "headless", "nested", "native", "check_config"])))]
struct Args {
    /// Validate desktop startup settings and includes without starting a
    /// session.
    #[arg(
        long,
        value_name = "PATH",
        conflicts_with_all = ["kms_stdin", "desktop", "drm_driver", "config", "export_sdr", "socket", "driver"]
    )]
    #[cfg_attr(feature = "test-input", arg(conflicts_with = "input_method_fd"))]
    check_config: Option<PathBuf>,

    /// Report native capabilities without starting a session.
    #[arg(long)]
    probe: bool,

    /// Query a dedicated open KMS descriptor on stdin.
    #[arg(long, conflicts_with_all = ["headless", "nested", "native"])]
    kms_stdin: bool,

    /// Serve clients on virtual outputs.
    #[arg(long)]
    headless: bool,

    /// Serve one private display instead of the headless pair (e.g.
    /// 1600x900@59.94).
    #[arg(
        long,
        requires = "headless",
        conflicts_with_all = ["probe", "nested", "native", "check_config"],
        value_name = "WIDTHxHEIGHT@HZ",
        value_parser = virtual_output
    )]
    virtual_output: Option<VirtualDisplay>,

    /// Allow one private PNG screenshot per SIGUSR1 on this virtual display.
    #[arg(long, requires = "virtual_output", conflicts_with_all = ["probe", "nested", "native", "check_config"])]
    virtual_capture: bool,

    /// Present in a window on the parent Wayland display.
    #[arg(long)]
    nested: bool,

    /// Acquire the active seat, input devices and DRM display.
    #[arg(long)]
    native: bool,

    /// Run the native workspace desktop with application shortcuts.
    #[arg(long, conflicts_with_all = ["probe", "headless", "nested"])]
    desktop: bool,

    /// Restrict native DRM selection to this kernel driver.
    #[arg(
        long,
        conflicts_with_all = ["probe", "headless", "nested"],
        value_parser = clap::builder::NonEmptyStringValueParser::new()
    )]
    drm_driver: Option<String>,

    /// Native output, scene and input settings in TOML.
    #[arg(long, conflicts_with_all = ["probe", "headless", "nested"], value_name = "PATH")]
    config: Option<PathBuf>,

    /// Inherited private input-method socket for the VKMS workspace guest.
    #[cfg(feature = "test-input")]
    #[arg(
        long,
        conflicts_with_all = ["probe", "headless", "nested", "desktop"],
        value_name = "N",
        value_parser = clap::value_parser!(i32).range(3..)
    )]
    input_method_fd: Option<i32>,

    /// Inherited private shortcut socket for native desktop profiling.
    #[cfg(feature = "test-input")]
    #[arg(
        long,
        requires_all = ["native", "desktop", "config"],
        conflicts_with_all = ["probe", "headless", "nested", "check_config", "input_method_fd"],
        value_name = "N",
        value_parser = clap::value_parser!(i32).range(3..)
    )]
    profile_fd: Option<i32>,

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

// wl_output reports integer millihertz. Parse the decimal as written so
// the advertised mode and its clock never disagree by a rounding step.
fn virtual_output(value: &str) -> io::Result<VirtualDisplay> {
    fn invalid() -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected WIDTHxHEIGHT@HZ, e.g. 1600x900@59.94",
        )
    }
    fn number(part: &str) -> io::Result<u32> {
        if !part.bytes().all(|b| b.is_ascii_digit()) {
            return Err(invalid());
        }
        part.parse().map_err(|_| invalid())
    }
    let (size, rate) = value.split_once('@').ok_or_else(invalid)?;
    let (width, height) = size.split_once('x').ok_or_else(invalid)?;
    let (hz, fraction) = match rate.split_once('.') {
        None => (rate, 0),
        Some((hz, digits)) if (1..=3).contains(&digits.len()) => {
            (hz, number(digits)? * 10u32.pow(3 - digits.len() as u32))
        }
        _ => return Err(invalid()),
    };
    let refresh = number(hz)?
        .checked_mul(1000)
        .and_then(|mhz| mhz.checked_add(fraction))
        .ok_or_else(invalid)?;
    VirtualDisplay::new(
        number(width)?.try_into().map_err(|_| invalid())?,
        number(height)?.try_into().map_err(|_| invalid())?,
        refresh,
    )
}

fn main() -> ExitCode {
    #[cfg(target_arch = "x86_64")]
    if let Some(status) = yambaru_render::CopyJob::init_reader() {
        return status;
    }
    let args = Args::parse();
    if let Some(path) = args.check_config.as_deref() {
        if let Err(error) = native::check(path) {
            eprintln!("yambaru: desktop config: {error}");
            return ExitCode::FAILURE;
        }
        println!("Desktop settings checked");
    } else if args.probe {
        probe(args.kms_stdin);
    } else if let Err(error) = start(args) {
        eprintln!("yambaru: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn start(args: Args) -> io::Result<()> {
    // Claim any explicitly inherited socket before opening descriptors or
    // starting workers. Nested and headless sessions never use a native target.
    #[cfg(feature = "test-input")]
    let profile = args
        .profile_fd
        .map(provider::inherit)
        .transpose()
        .map_err(|error| io::Error::new(error.kind(), format!("--profile-fd: {error}")))?;
    let target = args
        .native
        .then(|| {
            native::target(
                args.drm_driver.as_deref(),
                args.desktop,
                #[cfg(feature = "test-input")]
                args.input_method_fd,
            )
        })
        .transpose()?;
    // Block before starting the runtime so all workers inherit the mask.
    // Keep signals blocked through settlement, until process exit.
    let mut mask = SigSet::empty();
    mask.add(SIGINT);
    mask.add(SIGTERM);
    let fd = SignalFd::with_flags(&mask, SfdFlags::SFD_NONBLOCK | SfdFlags::SFD_CLOEXEC)?;
    // Also block USR1 when unarmed. It must never act as a shutdown signal.
    mask.add(SIGUSR1);
    mask.thread_block()?;
    let config = args
        .config
        .map(|path| native::Source::new(path, args.desktop))
        .transpose()?;
    let runtime = args.driver.runtime()?;
    let driver = if runtime.driver_type().is_iouring() {
        "io-uring"
    } else {
        "polling"
    };
    let ready = || println!("WAYLAND_DISPLAY={} driver={driver}", args.socket);
    let shutdown = async { PollFd::new(fd)?.read_ready().await };
    if let Some(target) = target {
        return runtime.block_on(native::run(
            &args.socket,
            target,
            config,
            args.export_sdr,
            #[cfg(feature = "test-input")]
            profile,
            ready,
            shutdown,
        ));
    }
    let backend = if let Some(display) = args.virtual_output {
        Backend::Private(if args.virtual_capture {
            display.allow_capture()
        } else {
            display
        })
    } else if args.nested {
        Backend::Nested
    } else {
        Backend::Headless
    };
    runtime.block_on(yambaru::run(backend, &args.socket, ready, shutdown))
}

#[cfg(feature = "test-input")]
mod provider {
    use std::io;
    use std::os::fd::{FromRawFd, OwnedFd, RawFd};
    use std::os::unix::net::UnixStream;

    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use rustix::io::{FdFlags, fcntl_setfd};
    use rustix::net::{AddressFamily, SocketType, sockopt};

    // The launcher hands over just this descriptor at exec. F_GETFD must
    // precede ownership: a stale argument is not a valid BorrowedFd.
    pub(super) fn inherit(raw: RawFd) -> io::Result<UnixStream> {
        // SAFETY: F_GETFD takes no pointer argument and accepts an invalid fd.
        let flags = unsafe { libc::fcntl(raw, libc::F_GETFD) };
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        if flags & libc::FD_CLOEXEC != 0 {
            return Err(io::Error::other("expected an inherited descriptor"));
        }
        // SAFETY: Called once before any runtime, thread or other descriptor
        // acquisition. The launcher transferred this open, non-stdio fd, and
        // nothing else in the process owns it.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        fcntl_setfd(&fd, FdFlags::CLOEXEC)?;
        if sockopt::socket_domain(&fd)? != AddressFamily::UNIX
            || sockopt::socket_type(&fd)? != SocketType::STREAM
        {
            return Err(io::Error::other("expected a Unix stream"));
        }
        let socket = UnixStream::from(fd);
        if !socket.local_addr()?.is_unnamed() || !socket.peer_addr()?.is_unnamed() {
            return Err(io::Error::other("expected a private socket pair"));
        }
        // Pending Wayland requests are fine. Even with unread bytes a dead
        // peer must not count as an admitted provider.
        let mut fds = [PollFd::new(&socket, PollFlags::RDHUP)];
        if poll(&mut fds, Some(&Timespec::default()))? != 0 {
            return Err(io::Error::other("peer closed"));
        }
        Ok(socket)
    }

    #[cfg(test)]
    mod tests {
        use std::io::{Read, Write};
        use std::os::fd::IntoRawFd;
        use std::os::unix::net::{UnixDatagram, UnixListener};

        use rustix::io::fcntl_getfd;

        use super::*;

        fn handoff(socket: impl Into<OwnedFd>) -> io::Result<UnixStream> {
            let fd = socket.into();
            fcntl_setfd(&fd, FdFlags::empty()).unwrap();
            inherit(fd.into_raw_fd())
        }

        #[test]
        fn provider_preserves_buffered_requests_and_cannot_leak_across_exec() {
            let (server, mut peer) = UnixStream::pair().unwrap();
            peer.write_all(b"request").unwrap();
            let mut admitted = handoff(server).unwrap();
            assert!(fcntl_getfd(&admitted).unwrap().contains(FdFlags::CLOEXEC));
            let mut request = [0; 7];
            admitted.read_exact(&mut request).unwrap();
            assert_eq!(&request, b"request");
            drop(admitted);
            assert_eq!(peer.read(&mut request).unwrap(), 0);
        }

        #[test]
        fn provider_rejects_dead_peers_even_with_buffered_requests() {
            let (server, mut peer) = UnixStream::pair().unwrap();
            peer.write_all(b"request").unwrap();
            drop(peer);
            assert_eq!(handoff(server).unwrap_err().to_string(), "peer closed");
        }

        #[test]
        fn provider_rejects_wrong_kind_and_named_connections() {
            let (socket, _peer) = UnixDatagram::pair().unwrap();
            assert!(handoff(socket).is_err());
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("public.sock");
            let listener = UnixListener::bind(&path).unwrap();
            let client = UnixStream::connect(&path).unwrap();
            let (server, _) = listener.accept().unwrap();
            assert!(handoff(server).is_err());
            assert!(handoff(client).is_err());
            assert!(handoff(listener).is_err());
        }
    }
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
    fn offline_check_excludes_every_session_and_probe_option_in_either_order() {
        let check = ["--check-config", "desktop.toml"];
        for option in [
            "--probe",
            "--kms-stdin",
            "--headless",
            "--nested",
            "--native",
            "--desktop",
            "--drm-driver=vkms",
            "--config=other.toml",
            "--export-sdr=DP-1",
            "--input-method-fd=3",
            "--profile-fd=3",
            "--socket=yambaru-0",
            "--driver=auto",
        ] {
            for args in [[option, check[0], check[1]], [check[0], check[1], option]] {
                assert!(
                    Args::try_parse_from(["yambaru"].into_iter().chain(args)).is_err(),
                    "{args:?}"
                );
            }
        }
    }

    #[test]
    fn a_private_mode_needs_precise_dimensions_and_an_explicit_refresh() {
        for (mode, mhz) in [
            ("1280x720@60", 60_000),
            ("1280x720@60.0", 60_000),
            ("1280x720@59.94", 59_940),
            ("1280x720@59.940", 59_940),
            ("1280x720@59.999", 59_999),
        ] {
            let args =
                Args::try_parse_from(["yambaru", "--headless", "--virtual-output", mode]).unwrap();
            assert_eq!(
                args.virtual_output,
                Some(VirtualDisplay::new(1280, 720, mhz).unwrap())
            );
        }
        for mode in [
            "640x480",
            "640@60",
            "@60",
            "640x480@",
            "640x480@60.",
            "640x480@.1",
            "640x480@60.0001",
            "640x480@6e1",
            "640x480@+60",
            "640x480@NaN",
            "640x480@0",
            "640x480@4294968",
            "4294967360x64@60",
            "8192x8192@60",
            "640x480@60@120",
        ] {
            assert!(
                Args::try_parse_from(["yambaru", "--headless", "--virtual-output", mode]).is_err(),
                "{mode}"
            );
        }
    }

    #[test]
    fn private_capture_cannot_arm_a_fixture_or_a_native_display() {
        let mode = "--virtual-output=640x480@60";
        for invalid in [
            "--probe",
            "--nested",
            "--native",
            "--check-config=desktop.toml",
        ] {
            for flags in [
                [invalid, mode],
                [mode, invalid],
                [invalid, "--virtual-capture"],
            ] {
                assert!(
                    Args::try_parse_from(["yambaru"].into_iter().chain(flags)).is_err(),
                    "{flags:?}"
                );
            }
        }
        for flags in [
            ["--headless", "--virtual-capture"],
            [mode, "--virtual-capture"],
            [mode, "--export-sdr=Yambaru-0"],
        ] {
            assert!(
                Args::try_parse_from(["yambaru"].into_iter().chain(flags)).is_err(),
                "{flags:?}"
            );
        }
        assert!(
            Args::try_parse_from(["yambaru", "--headless", mode, "--export-sdr=Yambaru-0"])
                .is_err()
        );
    }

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
    fn desktop_requires_native_and_excludes_private_providers() {
        let args = Args::try_parse_from([
            "yambaru",
            "--native",
            "--desktop",
            "--socket",
            "desk",
            "--drm-driver",
            "vkms",
            "--config",
            "desk.toml",
        ])
        .unwrap();
        assert!(args.desktop);
        assert_eq!(args.socket, "desk");
        assert_eq!(args.drm_driver.as_deref(), Some("vkms"));
        assert_eq!(args.config, Some(PathBuf::from("desk.toml")));

        assert!(Args::try_parse_from(["yambaru", "--desktop"]).is_err());
        for mode in ["--probe", "--headless", "--nested"] {
            assert!(Args::try_parse_from(["yambaru", mode, "--desktop"]).is_err());
        }
        assert!(
            Args::try_parse_from(["yambaru", "--native", "--desktop", "--input-method-fd", "3",])
                .is_err()
        );
    }

    #[test]
    fn provider_requires_the_explicit_test_build_and_native_mode() {
        for mode in ["--probe", "--headless", "--nested", "--native"] {
            let result = Args::try_parse_from(["yambaru", mode, "--input-method-fd", "3"]);
            assert_eq!(
                result.is_ok(),
                cfg!(feature = "test-input") && mode == "--native",
                "{mode}"
            );
        }
        for fd in ["0", "1", "2", "-1"] {
            assert!(
                Args::try_parse_from(["yambaru", "--native", "--input-method-fd", fd]).is_err()
            );
        }
    }

    #[test]
    fn profile_socket_requires_a_configured_native_test_desktop() {
        let config = "--config=desk.toml";
        let profile = "--profile-fd=3";
        let desktop = ["yambaru", "--native", "--desktop", config, profile];
        assert_eq!(
            Args::try_parse_from(desktop).is_ok(),
            cfg!(feature = "test-input")
        );
        for args in [
            ["yambaru", "--native", "--desktop", profile],
            ["yambaru", "--native", config, profile],
            ["yambaru", "--desktop", config, profile],
        ] {
            assert!(Args::try_parse_from(args).is_err(), "{args:?}");
        }
        for mode in ["--probe", "--headless", "--nested"] {
            assert!(Args::try_parse_from(["yambaru", mode, profile]).is_err());
        }
        assert!(Args::try_parse_from(desktop.into_iter().chain(["--input-method-fd=4"])).is_err());
        assert!(
            Args::try_parse_from(["yambaru", "--native", "--desktop", config, "--profile-fd=2"])
                .is_err()
        );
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
