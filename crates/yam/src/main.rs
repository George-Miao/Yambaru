use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::Parser;
use compio::runtime::Runtime;
use compio::time::timeout;
use yambaru_ipc::{Client, Command, Failure, Outcome, Reply, Request, socket_path};

mod waybar;

use waybar::Bar;

/// Query the running Yambaru session. Prints one JSON object per line.
#[derive(Debug, Parser)]
enum Yam {
    /// Report the server and protocol versions.
    Version,

    /// Show policy state, revision and, on native sessions, output signals and
    /// input state.
    Snapshot,

    /// Stream policy snapshots and ordered changes, excluding device samples.
    Subscribe,

    /// Show the desktop, including workspaces and displayed placements.
    Desktop {
        /// Stream complete replacement snapshots as the desktop changes.
        #[arg(long)]
        watch: bool,
    },

    /// Stream JSON for a Waybar custom module.
    Waybar {
        /// Pin the module to this connector instead of following the keyboard.
        #[arg(long, value_name = "CONNECTOR")]
        output: Option<String>,
    },

    /// Lock the desktop and wait for confirmed cover on every output.
    ///
    /// A timeout or other failure does not cancel a lock already requested.
    Lock,

    /// Click a window and press Enter to share its ID, or Escape to cancel.
    ///
    /// Requires ipc_pick enabled at login. The picker expires after 60 seconds.
    PickWindow,

    /// Preview a pixel's sRGB color and press Enter to share it.
    ///
    /// Left-click a public window and keep the pointer still. When the
    /// #RRGGBB preview appears, press Enter to share it or Escape to cancel.
    /// The sample uses screenshot colors, not raw display values.
    /// Requires ipc_pick_color enabled at login. Expires after 60 seconds.
    PickColor,

    /// Reload the running desktop's startup profile and its includes.
    ///
    /// Requires ipc_reload enabled at login. Success confirms application,
    /// not completion of deferred input or display changes.
    Reload,

    /// Increment the session test counter once.
    TestAction {
        /// Reject the action unless the current revision matches.
        #[arg(long)]
        expected_revision: Option<u64>,
    },
}

fn main() -> io::Result<ExitCode> {
    let mut bar = None;
    let run = |command| Runtime::new()?.block_on(confirm(socket_path()?, command, io::stdout()));
    let request = match Yam::parse() {
        Yam::Version => Request::new(1, Command::Version),
        Yam::Snapshot => Request::new(1, Command::Snapshot),
        Yam::Subscribe => Request::new(1, Command::Subscribe),
        Yam::Desktop { watch: false } => Request::new(1, Command::Desktop),
        Yam::Desktop { watch: true } => Request::new(1, Command::WatchDesktop),
        Yam::Waybar { output } => {
            bar = Some(Bar::new(output));
            Request::new(1, Command::WatchDesktop)
        }
        Yam::Lock => return run(Command::Lock),
        Yam::PickWindow => return run(Command::PickWindow),
        Yam::PickColor => return run(Command::PickColor),
        Yam::Reload => {
            let reply = socket_path()
                .and_then(|path| Runtime::new()?.block_on(receipt(path, Command::Reload)));
            return reload(reply, io::stdout().lock(), io::stderr().lock());
        }
        Yam::TestAction { expected_revision } => Request {
            expected_revision,
            ..Request::new(1, Command::TestAction)
        },
    };
    let result = Runtime::new().and_then(|runtime| runtime.block_on(query(request, bar.as_mut())));
    // Waybar retains the last line even if the connection ends in error.
    if let Some(mut bar) = bar {
        bar.update(io::stdout().lock(), None)?;
    }
    result
}

async fn receipt(path: PathBuf, command: Command) -> io::Result<Reply> {
    // Bound the entire exchange, including connection and request delivery.
    let seconds = if matches!(command, Command::PickWindow | Command::PickColor) {
        65
    } else {
        5
    };
    timeout(Duration::from_secs(seconds), async {
        let mut client = Client::send(path, Request::new(1, command)).await?;
        client.next().await
    })
    .await
    .map_err(|_| io::ErrorKind::TimedOut)??
    .ok_or_else(|| io::ErrorKind::UnexpectedEof.into())
}

async fn confirm(path: PathBuf, command: Command, out: impl Write) -> io::Result<ExitCode> {
    let reply = receipt(path, command).await?;
    write_reply(out, &reply)?;
    Ok(match reply.result {
        Outcome::Locked { .. } | Outcome::PickedWindow { .. } | Outcome::PickedColor { .. } => {
            ExitCode::SUCCESS
        }
        _ => ExitCode::FAILURE,
    })
}

fn reload(reply: io::Result<Reply>, out: impl Write, mut err: impl Write) -> io::Result<ExitCode> {
    let message = match reply {
        Ok(reply) => {
            write_reply(out, &reply)?;
            match reply.result {
                Outcome::Reloaded { .. } => return Ok(ExitCode::SUCCESS),
                Outcome::Error {
                    error: Failure::Rejected,
                } => {
                    "Reload rejected. Previous settings retained. Check the profile and includes; \
                     some changes require restarting the session."
                }
                Outcome::Error {
                    error: Failure::Unavailable,
                } => {
                    "Reload unavailable. Check that the desktop is unlocked and IPC reload was \
                     enabled at startup."
                }
                Outcome::Error {
                    error: Failure::Busy,
                } => "Session busy. Try reloading again later.",
                Outcome::Error {
                    error: Failure::Cancelled,
                } => "Reload not confirmed: the settings may have been applied.",
                _ => "Reload not confirmed by the session.",
            }
        }
        // The update may have succeeded even if its reply was lost.
        Err(error) => match error.kind() {
            io::ErrorKind::TimedOut => "Reload not confirmed: timed out.",
            io::ErrorKind::UnexpectedEof => "Reload not confirmed: session connection closed.",
            io::ErrorKind::InvalidData => "Reload not confirmed: invalid session reply.",
            _ => "Reload not confirmed: cannot communicate with the session.",
        },
    };
    writeln!(err, "{message}")?;
    Ok(ExitCode::FAILURE)
}

fn write_reply(mut out: impl Write, reply: &Reply) -> io::Result<()> {
    serde_json::to_writer(&mut out, reply)?;
    writeln!(out)?;
    out.flush()
}

async fn query(request: Request, mut bar: Option<&mut Bar>) -> io::Result<ExitCode> {
    let mut client = Client::send(socket_path()?, request).await?;
    while let Some(reply) = client.next().await? {
        let stdout = io::stdout().lock();
        if let Some(bar) = bar.as_deref_mut() {
            let Outcome::Desktop(snapshot) = &reply.result else {
                return Ok(ExitCode::FAILURE);
            };
            bar.update(stdout, Some(&snapshot.state))?;
        } else {
            write_reply(stdout, &reply)?;
            if matches!(reply.result, Outcome::Error { .. }) {
                return Ok(ExitCode::FAILURE);
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    use compio::buf::{BufResult, IoBufExt};
    use compio::io::{AsyncReadExt, AsyncWriteExt};
    use serde_json::{Value, json};
    use yambaru_ipc::Server;

    use super::*;

    #[test]
    fn lock_reports_an_unsupported_session_as_failure() {
        let dir = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let path = dir.path().join("session");
        Runtime::new().unwrap().block_on(async {
            let server = Server::bind_at(&path).unwrap();
            server
                .run(async {
                    let mut out = Vec::new();
                    let code = confirm(path, Command::Lock, &mut out).await.unwrap();
                    assert_eq!(code, ExitCode::FAILURE);
                    assert!(out.ends_with(b"\n"));
                    assert_eq!(
                        serde_json::from_slice::<Value>(&out).unwrap(),
                        json!({"version": 1, "id": 1, "type": "error", "error": "unavailable"})
                    );
                })
                .await
                .unwrap();
        });
    }

    async fn respond(listener: &compio::net::UnixListener, body: Option<&'static [u8]>) {
        let (mut stream, _) = listener.accept().await.unwrap();
        let BufResult(result, header) = stream.read_exact([0; 4]).await;
        result.unwrap();
        let bytes = u32::from_be_bytes(header) as usize;
        let request = Vec::<u8>::with_capacity(bytes).slice(..bytes);
        stream.read_exact(request).await.0.unwrap();
        if let Some(body) = body {
            stream
                .write_all((body.len() as u32).to_be_bytes())
                .await
                .0
                .unwrap();
            stream.write_all(body).await.0.unwrap();
        }
    }

    #[test]
    fn lock_rejects_eof_and_an_unrelated_success_without_printing_a_receipt() {
        let dir = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let path = dir.path().join("session");
        Runtime::new().unwrap().block_on(async {
            let listener =
                compio::net::UnixListener::from_std(UnixListener::bind(&path).unwrap()).unwrap();
            timeout(Duration::from_secs(3), async {
                for expected in [io::ErrorKind::UnexpectedEof, io::ErrorKind::InvalidData] {
                    let client = compio::runtime::spawn({
                        let path = path.clone();
                        async move {
                            let mut out = Vec::new();
                            let error = confirm(path, Command::Lock, &mut out).await.unwrap_err();
                            assert_eq!(error.kind(), expected);
                            assert!(out.is_empty());
                        }
                    });
                    let body: &[u8] = br#"{"version":1,"id":2,"type":"locked","epoch":99}"#;
                    respond(
                        &listener,
                        (expected == io::ErrorKind::InvalidData).then_some(body),
                    )
                    .await;
                    client.await.unwrap();
                }
            })
            .await
            .unwrap();
        });
    }

    #[test]
    fn pickers_print_only_the_requested_selection_or_cancellation() {
        let dir = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let path = dir.path().join("session");
        Runtime::new().unwrap().block_on(async {
            let listener =
                compio::net::UnixListener::from_std(UnixListener::bind(&path).unwrap()).unwrap();
            timeout(Duration::from_secs(3), async {
                let picked: &[u8] = br#"{"version":1,"id":1,"type":"picked-window","epoch":99,
                    "output":{"slot":1,"generation":2},"workspace":{"slot":3,"generation":4},
                    "window":{"slot":5,"generation":6}}"#;
                let color: &[u8] = br#"{"version":1,"id":1,"type":"picked-color","epoch":99,
                    "space":"srgb","rgb":[1,128,255]}"#;
                let cancelled: &[u8] =
                    br#"{"version":1,"id":1,"type":"error","error":"cancelled"}"#;
                let crossed: &[u8] = br#"{"version":1,"id":1,"type":"locked","epoch":99}"#;
                for (command, body, status) in [
                    (Command::PickWindow, picked, Some(ExitCode::SUCCESS)),
                    (Command::PickWindow, cancelled, Some(ExitCode::FAILURE)),
                    (Command::PickWindow, crossed, None),
                    (Command::PickWindow, color, None),
                    (Command::PickColor, color, Some(ExitCode::SUCCESS)),
                    (Command::PickColor, cancelled, Some(ExitCode::FAILURE)),
                    (Command::PickColor, picked, None),
                ] {
                    let path = path.clone();
                    let client = compio::runtime::spawn(async move {
                        let mut out = Vec::new();
                        let result = confirm(path, command, &mut out).await;
                        (result, out)
                    });
                    respond(&listener, Some(body)).await;
                    let (result, out) = client.await.unwrap();
                    if let Some(status) = status {
                        assert_eq!(result.unwrap(), status);
                        assert!(out.ends_with(b"\n"));
                        assert_eq!(
                            serde_json::from_slice::<Value>(&out).unwrap(),
                            serde_json::from_slice::<Value>(body).unwrap()
                        );
                    } else {
                        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
                        assert!(out.is_empty());
                    }
                }
            })
            .await
            .unwrap();
        });
    }

    #[test]
    fn reload_distinguishes_rejection_from_lost_and_invalid_receipts() {
        let dir = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let path = dir.path().join("session");
        Runtime::new().unwrap().block_on(async {
            let listener =
                compio::net::UnixListener::from_std(UnixListener::bind(&path).unwrap()).unwrap();
            timeout(Duration::from_secs(3), async {
                let rejected: &[u8] = br#"{"version":1,"id":1,"type":"error","error":"rejected"}"#;
                let cancelled: &[u8] =
                    br#"{"version":1,"id":1,"type":"error","error":"cancelled"}"#;
                let crossed: &[u8] = br#"{"version":1,"id":1,"type":"locked","epoch":99}"#;
                let malformed: &[u8] =
                    br#"{"version":1,"id":1,"type":"reloaded","epoch":"private"}"#;
                for body in [
                    Some(rejected),
                    Some(cancelled),
                    Some(crossed),
                    Some(malformed),
                    None,
                ] {
                    let client = compio::runtime::spawn(receipt(path.clone(), Command::Reload));
                    respond(&listener, body).await;
                    let mut out = Vec::new();
                    let mut err = Vec::new();
                    let code = reload(client.await.unwrap(), &mut out, &mut err).unwrap();
                    assert_eq!(code, ExitCode::FAILURE);
                    let message = str::from_utf8(&err).unwrap();
                    if body == Some(rejected) {
                        assert_eq!(
                            serde_json::from_slice::<Value>(&out).unwrap(),
                            json!({"version": 1, "id": 1, "type": "error", "error": "rejected"})
                        );
                        assert!(message.contains("Previous settings retained"));
                    } else if body == Some(cancelled) {
                        assert_eq!(
                            serde_json::from_slice::<Value>(&out).unwrap(),
                            json!({"version": 1, "id": 1, "type": "error", "error": "cancelled"})
                        );
                        assert_eq!(
                            message,
                            "Reload not confirmed: the settings may have been applied.\n"
                        );
                    } else {
                        assert!(out.is_empty());
                        assert_eq!(
                            message,
                            if body.is_none() {
                                "Reload not confirmed: session connection closed.\n"
                            } else {
                                "Reload not confirmed: invalid session reply.\n"
                            }
                        );
                    }
                }
            })
            .await
            .unwrap();
        });
    }
}
