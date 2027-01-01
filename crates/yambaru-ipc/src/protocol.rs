use std::io;

use compio::buf::{BufResult, IntoInner, IoBufExt};
use compio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use compio::net::UnixStream;
use serde::{Deserialize, Serialize};

use crate::desktop;
use crate::native::Report;

pub const VERSION: u32 = 1;
const MAX_FRAME: usize = 1 << 20;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Command {
    Version,
    Snapshot,
    Subscribe,
    TestAction,
    Desktop,
    WatchDesktop,
    Lock,
    Reload,
    PickWindow,
    PickColor,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PickKind {
    Window,
    Color,
}

impl Command {
    pub(crate) fn pick_kind(self) -> Option<PickKind> {
        match self {
            Self::PickWindow => Some(PickKind::Window),
            Self::PickColor => Some(PickKind::Color),
            _ => None,
        }
    }
}

/// The authenticated peer is deliberately not part of this schema. If omitted,
/// the target epoch is the session this connection belongs to.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub version: u32,
    pub id: u64,
    pub command: Command,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u64>,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<u64>,
}

impl Request {
    pub fn new(id: u64, command: Command) -> Self {
        Self {
            version: VERSION,
            id,
            command,
            epoch: None,
            expected_revision: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Snapshot {
    pub epoch: u64,
    pub revision: u64,
    pub counter: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Source {
    Binding,
    Ipc { pid: u32, request_id: u64 },
}

/// An immutable action receipt, also used for the matching subscription event.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Change {
    #[serde(flatten)]
    pub state: Snapshot,

    pub source: Source,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Failure {
    Busy,
    Cancelled,
    UnsupportedVersion,
    StaleEpoch,
    StaleRevision,
    Exhausted,
    Unavailable,

    /// The requested profile was rejected without changing live settings.
    Rejected,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "space",
    content = "rgb",
    rename_all = "lowercase",
    deny_unknown_fields
)]
pub enum Color {
    Srgb([u8; 3]),
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum Outcome {
    Version {
        server: String,
    },
    Snapshot(Snapshot),
    Applied(Change),
    Delta(Change),
    Desktop(desktop::Snapshot),
    Locked {
        epoch: u64,
    },
    Reloaded {
        epoch: u64,
    },
    PickedWindow {
        epoch: u64,
        output: desktop::Key,
        workspace: desktop::Key,
        window: desktop::Key,
    },
    PickedColor {
        epoch: u64,

        #[serde(flatten)]
        color: Color,
    },
    Error {
        error: Failure,
    },
}

impl Outcome {
    pub(crate) fn is_pick(&self) -> bool {
        matches!(self, Self::PickedWindow { .. } | Self::PickedColor { .. })
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Reply {
    pub version: u32,
    pub id: u64,

    #[serde(flatten)]
    pub result: Outcome,

    /// Present on successful native snapshot queries only. Subscription
    /// baselines and replacement snapshots always carry policy state alone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<Box<Report>>,
}

impl Reply {
    pub(crate) fn new(id: u64, result: Outcome) -> Self {
        Self {
            version: VERSION,
            id,
            result,
            native: None,
        }
    }

    pub(crate) fn error(id: u64, error: Failure) -> Self {
        Self::new(id, Outcome::Error { error })
    }
}

#[derive(Deserialize)]
struct Envelope {
    version: u32,
    id: u64,
}

pub(crate) enum Incoming {
    Request(Request),
    Unsupported(u64),
}

pub(crate) async fn incoming(stream: &UnixStream) -> io::Result<Option<Incoming>> {
    let Some(body) = frame(stream).await? else {
        return Ok(None);
    };
    // Version negotiation only relies on the stable envelope. Never apply
    // version 1's payload schema to an incompatible client's command.
    let envelope: Envelope = serde_json::from_slice(&body)?;
    if envelope.version != VERSION {
        return Ok(Some(Incoming::Unsupported(envelope.id)));
    }
    Ok(Some(Incoming::Request(serde_json::from_slice(&body)?)))
}

pub(crate) async fn receive(stream: &UnixStream) -> io::Result<Option<Reply>> {
    let Some(body) = frame(stream).await? else {
        return Ok(None);
    };
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid IPC reply"))
}

async fn frame(mut stream: &UnixStream) -> io::Result<Option<Vec<u8>>> {
    let BufResult(n, mut header) = stream.read([0_u8; 4]).await;
    let n = n?;
    if n == 0 {
        return Ok(None);
    }
    if n < header.len() {
        let BufResult(result, rest) = stream.read_exact(header.slice(n..)).await;
        result?;
        header = rest.into_inner();
    }
    let len = u32::from_be_bytes(header) as usize;
    if !(1..=MAX_FRAME).contains(&len) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid IPC frame length",
        ));
    }
    let body = Vec::<u8>::with_capacity(len).slice(..len);
    let BufResult(result, body) = stream.read_exact(body).await;
    result?;
    Ok(Some(body.into_inner()))
}

pub(crate) async fn send(mut stream: &UnixStream, value: &impl Serialize) -> io::Result<()> {
    let mut frame = Vec::with_capacity(256);
    frame.resize(4, 0);
    serde_json::to_writer(&mut frame, value)?;
    let len = frame.len() - 4;
    if len > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "IPC frame too large",
        ));
    }
    frame[..4].copy_from_slice(&(len as u32).to_be_bytes());
    stream.write_all(frame).await.0
}
