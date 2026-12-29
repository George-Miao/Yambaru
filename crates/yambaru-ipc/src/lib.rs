//! Yambaru session IPC. Each frame is a big-endian u32 length and at most
//! 1 MiB of JSON. Request IDs are connection-local. A subscription occupies
//! its connection and begins with a snapshot; subsequent snapshots supersede
//! earlier history when the reader falls behind.

mod client;
pub mod desktop;
mod endpoint;
pub mod native;
mod protocol;
mod server;
mod session;

pub use client::Client;
pub use endpoint::socket_path;
pub use protocol::{
    Change, Color, Command, Failure, Outcome, PickKind, Reply, Request, Snapshot, Source, VERSION,
};
pub use server::Server;
pub use session::{Handle, Pick, Reload, Stats};
