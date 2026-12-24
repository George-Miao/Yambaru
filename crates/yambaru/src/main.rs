mod kms;
mod pad;
mod vulkan;
mod wayland;

use std::fmt::Display;
use std::io;
use std::os::fd::AsFd;
use std::process::ExitCode;

const USAGE: &str = "Usage: yambaru --probe [--kms-stdin]";

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    match (args.next().as_deref(), args.next().as_deref(), args.next()) {
        (Some(arg), option, None)
            if arg == "--probe" && option.is_none_or(|arg| arg == "--kms-stdin") =>
        {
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
            if option.is_some() {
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
        (Some(arg), None, None) if arg == "--help" || arg == "-h" => {
            println!(
                "{USAGE}\nReport native capabilities without starting a session.\n--kms-stdin: query a dedicated open KMS descriptor on stdin."
            );
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    }
    ExitCode::SUCCESS
}

const PAD: &str = "touchpad.native_drag+resolution";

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
    fn vanished_device_is_not_negative_capability_evidence() {
        let gone = std::path::Path::new("/proc/self/fd/-1");
        assert_eq!(
            pad::inspect(gone).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }
}
