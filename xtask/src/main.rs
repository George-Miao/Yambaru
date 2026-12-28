mod offscreen;

use std::env;
use std::error::Error;
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, ExitCode, Output};

const USAGE: &str = "Usage: cargo xtask verify S00|S01|S02|S03|S04|S05 | cargo xtask headless | \
                     cargo xtask workspaces | cargo xtask navigation | cargo xtask desktop | \
                     cargo xtask lock | cargo xtask idle | cargo xtask layer | cargo xtask cast | \
                     cargo xtask offscreen | cargo xtask replay <trace>";

type Result<T, E = Box<dyn Error>> = std::result::Result<T, E>;

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let result = match (args.next(), args.next(), args.next()) {
        (Some(cmd), Some(stage), None) if cmd == "verify" && stage == "S00" => verify(),
        (Some(cmd), Some(stage), None) if cmd == "verify" && stage == "S01" => verify_s01(),
        (Some(cmd), Some(stage), None) if cmd == "verify" && stage == "S02" => verify_s02(),
        (Some(cmd), Some(stage), None) if cmd == "verify" && stage == "S03" => verify_s03(),
        (Some(cmd), Some(stage), None) if cmd == "verify" && stage == "S04" => verify_s04(),
        (Some(cmd), Some(stage), None) if cmd == "verify" && stage == "S05" => verify_s05(),
        (Some(cmd), None, None) if cmd == "headless" => headless(),
        (Some(cmd), None, None) if cmd == "workspaces" => workspaces(),
        (Some(cmd), None, None) if cmd == "navigation" => harness("s06"),
        (Some(cmd), None, None) if cmd == "desktop" => harness("desktop"),
        (Some(cmd), None, None) if cmd == "lock" => harness("lock"),
        (Some(cmd), None, None) if cmd == "idle" => harness("idle"),
        (Some(cmd), None, None) if cmd == "layer" => harness("layer"),
        (Some(cmd), None, None) if cmd == "cast" => harness("cast"),
        (Some(cmd), dir, None) if cmd == "offscreen" => {
            offscreen::check(dir.as_deref().map(Path::new))
        }
        (Some(cmd), Some(path), None) if cmd == "replay" => replay(Path::new(&path)),
        (Some(cmd), None, None) if cmd == "-h" || cmd == "--help" => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("xtask: {error}");
            ExitCode::FAILURE
        }
    }
}

fn workspace() -> Result<()> {
    // A shared target can reuse an xtask built in another checkout.
    let manifest = env::var_os("CARGO_MANIFEST_DIR").ok_or("run via cargo xtask")?;
    env::set_current_dir(Path::new(&manifest).join(".."))?;
    Ok(())
}

fn verify() -> Result<()> {
    workspace()?;
    cargo(&["fmt", "--all", "--check"])?;
    cargo(&[
        "clippy",
        "--locked",
        "--workspace",
        "--all-targets",
        "--",
        "-D",
        "warnings",
    ])?;
    cargo(&["test", "--locked", "--workspace"])?;
    cargo(&["run", "--locked", "--package", "yambaru", "--", "--probe"])?;
    replay(Path::new("tests/traces/pad.trace"))
}

fn verify_s01() -> Result<()> {
    verify()?;
    headless()
}

fn verify_s02() -> Result<()> {
    verify_s01()?;
    sessions(cargo_command()?, "s02")?;
    check("yambaru-vm")
}

fn verify_s03() -> Result<()> {
    verify_s02()?;
    check("yambaru-offscreen")?;
    check("yambaru-wire")?;
    check("yambaru-multihead")
}

fn verify_s04() -> Result<()> {
    verify_s03()?;
    check("yambaru-color")?;
    check("yambaru-export")
}

fn verify_s05() -> Result<()> {
    verify_s04()?;
    workspaces()
}

fn workspaces() -> Result<()> {
    workspace()?;
    suite(cargo_command()?.args(["test", "--locked", "-p", "yambaru-core", "--tests"]))?;
    sessions(cargo_command()?, "s05")
}

fn harness(name: &str) -> Result<()> {
    workspace()?;
    sessions(cargo_command()?, name)
}

fn check(name: &str) -> Result<()> {
    run(Command::new("nix")
        .args(["build", "--no-update-lock-file", "--no-link", "-L"])
        .arg(format!(".#checks.x86_64-linux.{name}")))
}

fn headless() -> Result<()> {
    workspace()?;
    // The cargo alias builds xtask with the same target and profile, even
    // when target-dir comes from a Cargo configuration outside this checkout.
    let exe = env::current_exe()?;
    let artifacts = exe.parent().ok_or("xtask has no parent directory")?;
    cargo(&["build", "--locked", "-p", "yam", "-p", "yambaru-wlcs"])?;
    let mut command = cargo_command()?;
    command.env("YAM_BIN", artifacts.join("yam"));
    sessions(command, "s01")?;
    run(Command::new("bash")
        .arg("tests/wlcs/run.sh")
        .arg(artifacts.join("libyambaru_wlcs.so")))
}

fn sessions(mut command: Command, name: &str) -> Result<()> {
    suite(command.env_remove("YAMBARU_S01_RUNTIME").args([
        "test",
        "--locked",
        "-p",
        "yambaru-harness",
        "--test",
        name,
        "--",
        "--ignored",
        "--nocapture",
        "--test-threads=1",
    ]))?;
    Ok(())
}

fn cargo_command() -> Result<Command> {
    Ok(Command::new(
        env::var_os("CARGO").ok_or("run via cargo xtask")?,
    ))
}

fn cargo(args: &[&str]) -> Result<()> {
    run(cargo_command()?.args(args))
}

// libtest exits successfully even when a filter no longer selects a test.
fn suite(command: &mut Command) -> Result<Output> {
    eprintln!("+ {command:?}");
    let output = command.output()?;
    io::stdout().write_all(&output.stdout)?;
    io::stderr().write_all(&output.stderr)?;
    if !output.status.success() {
        return Err(format!("{command:?} failed ({})", output.status).into());
    }
    let report = String::from_utf8_lossy(&output.stdout);
    if !report.contains("test result: ok.") || report.contains("test result: ok. 0 passed;") {
        return Err(format!("{command:?} did not exercise the requested suite").into());
    }
    Ok(output)
}

fn run(command: &mut Command) -> Result<()> {
    eprintln!("+ {command:?}");
    let status = command.status()?;
    if !status.success() {
        return Err(format!("{command:?} failed ({status})").into());
    }
    Ok(())
}

fn replay(path: &Path) -> Result<()> {
    let run = || yambaru_harness::replay(path).map_err(|e| format!("{}: {e}", path.display()));
    let first = run()?;
    let second = run()?;
    if first != second {
        return Err(format!("{} diverged:\n{first:#?}\n{second:#?}", path.display()).into());
    }
    println!("{}: two identical replays\n{first:#?}", path.display());
    Ok(())
}
