use std::env;
use std::error::Error;
use std::path::Path;
use std::process::{Command, ExitCode};

const USAGE: &str = "Usage: cargo xtask verify S00 | cargo xtask replay <trace>";

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let result = match (args.next(), args.next(), args.next()) {
        (Some(cmd), Some(stage), None) if cmd == "verify" && stage == "S00" => verify(),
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

fn verify() -> Result<(), Box<dyn Error>> {
    // A shared target can reuse an xtask built in another checkout.
    let manifest = env::var_os("CARGO_MANIFEST_DIR").ok_or("run verify via cargo xtask")?;
    env::set_current_dir(Path::new(&manifest).join(".."))?;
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

fn cargo(args: &[&str]) -> Result<(), Box<dyn Error>> {
    eprintln!("+ cargo {}", args.join(" "));
    let cargo = env::var_os("CARGO").ok_or("run verify via cargo xtask")?;
    let status = Command::new(cargo).args(args).status()?;
    if !status.success() {
        return Err(format!("cargo {} failed ({status})", args[0]).into());
    }
    Ok(())
}

fn replay(path: &Path) -> Result<(), Box<dyn Error>> {
    let run = || yambaru_harness::replay(path).map_err(|e| format!("{}: {e}", path.display()));
    let first = run()?;
    let second = run()?;
    if first != second {
        return Err(format!("{} diverged:\n{first:#?}\n{second:#?}", path.display()).into());
    }
    println!("{}: two identical replays\n{first:#?}", path.display());
    Ok(())
}
