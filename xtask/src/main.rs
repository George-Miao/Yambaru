mod offscreen;

use std::env;
use std::error::Error;
use std::ffi::OsStr;
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, ExitCode, Output};

const USAGE: &str = "Usage: cargo xtask <command>
  verify                                     Combined Rust, session and VM checks
  rust                                       Formatting, Clippy, tests, probe and replay
  headless | input | workspaces | navigation Private Wayland sessions
  desktop | lock | idle | layer | cast       Desktop features
  render | color                             Nix renderer and color checks
  offscreen [fixture-dir]                    Offscreen Vulkan checks
  replay <trace>                             Deterministic input replay";

type Result<T, E = Box<dyn Error>> = std::result::Result<T, E>;

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let command = args.next();
    let name = command.as_deref().and_then(OsStr::to_str);
    let result = match (name, args.next(), args.next()) {
        (Some("verify"), None, None) => verify(),
        (Some("rust"), None, None) => rust(),
        (Some("headless"), None, None) => headless(),
        (Some("workspaces"), None, None) => workspaces(),
        (Some("render"), None, None) => render(),
        (Some("color"), None, None) => color(),
        (
            Some(name @ ("input" | "navigation" | "desktop" | "lock" | "idle" | "layer" | "cast")),
            None,
            None,
        ) => harness(name),
        (Some("offscreen"), dir, None) => offscreen::check(dir.as_deref().map(Path::new)),
        (Some("replay"), Some(path), None) => replay(Path::new(&path)),
        (Some("-h" | "--help"), None, None) => {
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
    rust()?;
    headless()?;
    harness("input")?;
    workspaces()?;
    check("yambaru-vm")?;
    render()?;
    color()
}

fn rust() -> Result<()> {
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

fn render() -> Result<()> {
    check("yambaru-offscreen")?;
    check("yambaru-wire")?;
    check("yambaru-multihead")
}

fn color() -> Result<()> {
    check("yambaru-color")?;
    check("yambaru-export")
}

fn workspaces() -> Result<()> {
    workspace()?;
    suite(cargo_command()?.args(["test", "--locked", "-p", "yambaru-core", "--tests"]))?;
    sessions(cargo_command()?, "workspaces")
}

fn harness(name: &str) -> Result<()> {
    workspace()?;
    sessions(cargo_command()?, name)
}

fn check(name: &str) -> Result<()> {
    workspace()?;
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
    sessions(command, "headless")?;
    run(Command::new("bash")
        .arg("tests/wlcs/run.sh")
        .arg(artifacts.join("libyambaru_wlcs.so")))
}

fn sessions(mut command: Command, name: &str) -> Result<()> {
    suite(command.env_remove("YAMBARU_HARNESS_RUNTIME").args([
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
