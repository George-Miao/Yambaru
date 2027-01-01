//! Single-threaded Wayland session and trackpad motion for Yambaru.

pub mod native;
mod nested;
mod session;
mod trackpad;

#[cfg(feature = "test-input")]
pub use session::FrameMetrics;
pub use session::{
    Announcement, AppearanceRules, Background, DirectReason, Export, ExportPermit, Feedback,
    FrameCost, FrameTiming, GrabOwner, GraphicsConfig, InitialPlacement, NativeOutput,
    NativeStatus, OutputConfig, OutputRotation, OverviewCorners, Picked, PlacementEffect,
    PlacementOutput, PlacementRules, PlacementWorkspace, SceneProfile, Screenshot, Session, Target,
    TestInput, VirtualDisplay, VrrMode, WindowConfig, WorkspaceGroups, WorkspaceMode,
    WorkspaceStatus, keyboard,
};
pub use trackpad::{Trackpad, TrackpadError};
pub use yambaru_color::style::Style;
pub use yambaru_color::{Calibration, Temperature};
pub use yambaru_core::motion::Timing;
pub use yambaru_kms::{Encoding, SignalFailure, SignalPolicy, SignalState};
