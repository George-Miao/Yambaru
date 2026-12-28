//! Pure desktop policy. The session supplies a fresh epoch and owns one
//! [`Desktop`]. IDs supplied by callers are checked against that desktop on
//! each mutation.

pub mod control;
pub mod drag;
pub mod geometry;
mod id;
pub mod layout;
pub mod motion;
pub mod navigation;
pub mod presented;
pub mod scene;
mod workspace;

pub use id::{OutputId, Placement, WindowId, WorkspaceId};
pub use workspace::{Desktop, Error, SavedOutput, Subscription};
