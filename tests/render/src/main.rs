use std::env;
use std::io;
use std::path::Path;
use std::process::ExitCode;

#[path = "../tests/client/mod.rs"]
pub mod client;

const USAGE: &str = "Usage: yambaru-patches --socket /absolute/path/to/wayland-socket
Run on an otherwise empty native Yambaru session at scale 1. Keep the cursor clear.
One untagged editor and one independent PQ window per output; restart on output changes.
Commands on stdin: show (add PQ), hide (remove PQ), quit (or EOF).
READY reports compositor presentation feedback only, not HDR or link depth.
Expected native placement per output: white at (64,48); PQ at (136+16*n,48).
PQ10 neutral codes: 0 520 594 616 636 668 712 769 (0 100 203 250 300 400 600 1000 nits).";

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    match (args.next(), args.next(), args.next()) {
        (Some(help), None, None) if help == "--help" => {
            println!("{USAGE}");
            ExitCode::SUCCESS
        }
        (Some(flag), Some(socket), None)
            if flag == "--socket" && Path::new(&socket).is_absolute() =>
        {
            match client::patches::run(Path::new(&socket), &io::stdin()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("yambaru-patches: {error}");
                    ExitCode::FAILURE
                }
            }
        }
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}
