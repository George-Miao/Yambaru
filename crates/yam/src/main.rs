use std::{
    io::{self, Write},
    process::ExitCode,
};

use clap::Parser;
use compio::runtime::Runtime;
use yambaru_ipc::{Client, Command, Outcome, Request, socket_path};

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

    /// Increment the session test counter once.
    TestAction {
        /// Reject the action unless the current revision matches.
        #[arg(long)]
        expected_revision: Option<u64>,
    },
}

fn main() -> io::Result<ExitCode> {
    let request = match Yam::parse() {
        Yam::Version => Request::new(1, Command::Version),
        Yam::Snapshot => Request::new(1, Command::Snapshot),
        Yam::Subscribe => Request::new(1, Command::Subscribe),
        Yam::TestAction { expected_revision } => Request {
            expected_revision,
            ..Request::new(1, Command::TestAction)
        },
    };
    Runtime::new()?.block_on(async {
        let mut client = Client::send(socket_path()?, request).await?;
        while let Some(reply) = client.next().await? {
            let mut stdout = io::stdout().lock();
            serde_json::to_writer(&mut stdout, &reply)?;
            writeln!(stdout)?;
            stdout.flush()?;
            if matches!(reply.result, Outcome::Error { .. }) {
                return Ok(ExitCode::FAILURE);
            }
        }
        Ok(ExitCode::SUCCESS)
    })
}
