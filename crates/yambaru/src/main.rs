mod kms;
mod pad;
mod vulkan;
mod wayland;

use std::fmt::Display;
use std::io;
use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    match (args.next().as_deref(), args.next()) {
        (Some(arg), None) if arg == "--probe" => {
            pad::library();
            devices(
                "touchpad.native_drag+resolution",
                "input",
                "event*",
                pad::inspect,
            );
            if let Err(error) = wayland::probe() {
                pending("wayland.color_protocols", error);
            }
            if let Err(error) = vulkan::probe() {
                pending("vulkan.dmabuf_import+fences", error);
            }
            devices("kms.properties", "drm", "card[0-9]*", kms::inspect);
        }
        (Some(arg), None) if arg == "--help" || arg == "-h" => {
            println!(
                "Usage: yambaru --probe\nReport native capabilities without starting a session."
            );
        }
        _ => {
            eprintln!("Usage: yambaru --probe");
            return ExitCode::from(2);
        }
    }
    ExitCode::SUCCESS
}

fn devices(name: &str, subsystem: &str, pattern: &str, inspect: fn(&Path) -> io::Result<()>) {
    let scan = || -> io::Result<()> {
        let mut devices = udev::Enumerator::new()?;
        devices.match_subsystem(subsystem)?;
        devices.match_sysname(pattern)?;
        if subsystem == "input" {
            devices.match_property("ID_INPUT_TOUCHPAD", "1")?;
        }
        let mut found = false;
        for device in devices.scan_devices()? {
            let Some(path) = device.devnode() else {
                continue;
            };
            found = true;
            println!("{name}.node={}", path.display());
            if let Err(error) = inspect(path) {
                pending(name, error);
            }
        }
        if !found {
            pending(name, "no matching udev device nodes");
        }
        Ok(())
    };
    if let Err(error) = scan() {
        pending(name, error);
    }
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
        let gone = Path::new("/proc/self/fd/-1");
        for inspect in [kms::inspect, pad::inspect] {
            assert_eq!(inspect(gone).unwrap_err().kind(), io::ErrorKind::NotFound);
        }
    }
}
