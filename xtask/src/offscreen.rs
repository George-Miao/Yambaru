use std::env;
use std::path::Path;
use std::process::Command;

use super::{Result, cargo_command, suite};

// The NixOS guest receives compiled suites, not Cargo and the source tree.
pub(super) fn check(prebuilt: Option<&Path>) -> Result<()> {
    if prebuilt.is_none() {
        super::workspace()?;
    }
    let tests = |name: &str| -> Result<Command> {
        if let Some(dir) = prebuilt {
            return Ok(Command::new(dir.join(name)));
        }
        let mut cargo = cargo_command()?;
        cargo.args(["test", "--release", "--locked", "-p", "yambaru-render"]);
        if name == "yambaru_render" {
            cargo.arg("--lib");
        } else {
            cargo.args(["--test", name]);
        }
        cargo.arg("--");
        Ok(cargo)
    };
    let icd = env::var_os("YAMBARU_LAVAPIPE").ok_or("run offscreen in nix develop")?;
    let layers = env::var_os("YAMBARU_VALIDATION").ok_or("missing pinned validation layers")?;
    suite(&mut tests("yambaru_render")?)?;
    suite(&mut tests("retirement")?)?;
    // Requesting validation does not guarantee it was actually loaded.
    for name in ["yambaru_render", "dmabuf", "offscreen"] {
        let output = suite(
            tests(name)?
                .env_remove("VK_ADD_DRIVER_FILES")
                .env_remove("VK_ICD_FILENAMES")
                .env("VK_DRIVER_FILES", &icd)
                .env("VK_LAYER_PATH", &layers)
                .env("VK_INSTANCE_LAYERS", "VK_LAYER_KHRONOS_validation")
                .env("VK_LAYER_VALIDATE_SYNC", "1")
                .env("VK_LOADER_DEBUG", "layer")
                .args(["--ignored", "--nocapture", "--test-threads=1"]),
        )?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !stderr.contains("Inserted device layer \"VK_LAYER_KHRONOS_validation\"") {
            return Err("Vulkan validation layer was not active".into());
        }
        for log in [stderr, String::from_utf8_lossy(&output.stdout)] {
            if log.contains("VUID-")
                || log.contains("Validation Error")
                || log.contains("SYNC-HAZARD-")
            {
                return Err("Vulkan validation reported errors".into());
            }
        }
    }
    Ok(())
}
