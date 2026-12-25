//! Point-in-time native state returned by explicit snapshot queries only.
//! These samples are not policy revisions or part of the subscription log.
//! Device IDs and output generations are local to the session epoch.

use serde::{Deserialize, Serialize};

/// A larger snapshot is rejected with `exhausted`, never truncated. Providers
/// can stop collecting after the first excess head (`take(MAX_OUTPUTS + 1)`).
pub const MAX_OUTPUTS: usize = 64;

/// A single observation of seat activation, current scanout and input state.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Report {
    pub active: bool,
    /// Connected heads in connection order, empty when none are active.
    /// Identify heads by generation within the epoch, not by list position.
    pub outputs: Vec<Output>,
    pub pads: Vec<Pad>,
    pub seat: Seat,
}

impl Report {
    /// Bounds JSON cost independently of the transport's 1 MiB frame cap.
    /// Reject an incomplete report rather than silently hiding devices.
    pub(crate) fn fits(&self) -> bool {
        const MAX_NAME: usize = 255;
        const MAX_PADS: usize = 64;
        self.outputs.len() <= MAX_OUTPUTS
            && self.pads.len() <= MAX_PADS
            && self.pads.iter().all(|pad| {
                pad.name.len() <= MAX_NAME
                    && pad.speed.is_finite()
                    && pad
                        .fallback_reason
                        .as_ref()
                        .is_none_or(|reason| reason.len() <= MAX_NAME)
            })
            && self.outputs.iter().all(|output| {
                output.driver.len() <= MAX_NAME
                    && output.connector.len() <= MAX_NAME
                    && output.scale.is_finite()
            })
            && self.seat.pointer.iter().all(|v| v.is_finite())
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Output {
    pub generation: u64,
    pub driver: String,
    pub connector: String,
    pub width: i32,
    pub height: i32,
    pub refresh_mhz: u32,
    pub scale: f64,
    pub signal: Signal,

    /// Last completed page flip, not the most recent submission. Cleared on
    /// output replacement, even if the connector name was reused.
    pub presented_frame: Option<u64>,
}

/// Signal state for this output generation. A requested policy and even a
/// successful atomic test are not evidence of what the display is showing.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Signal {
    pub requested: SignalPolicy,

    /// Encoding selected for rendering, including an in-progress fallback.
    pub target: Encoding,

    /// Last flip with verified connector properties. Unknown before the
    /// first presentation or when property readback fails.
    pub presented: Option<Encoding>,

    /// FourCC of that presentation, not a measurement of the display link.
    pub format: Option<Format>,

    pub sdr_white_nits: u16,
    pub peak_nits: Option<u16>,

    /// Only independently verified physical depth. Neither the framebuffer
    /// format nor the connector's max bpc constraint establishes this.
    pub link_bpc: Option<u8>,

    pub fallback_reason: Option<SignalFailure>,
    pub errno: Option<i32>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SignalPolicy {
    Sdr,
    Auto,
    Hdr,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Encoding {
    Sdr,
    Pq,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Format {
    Xr24,
    Xr30,
}

/// The specific failed requirement or transaction stage. Never include a
/// device path, client description or arbitrary driver diagnostic.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SignalFailure {
    Edid,
    Pq,
    Metadata,
    Colorimetry,
    Luminance,
    Renderer,
    Plane,
    Colorspace,
    HdrMetadata,
    MaxBpc,
    Allocation,
    Test,
    Commit,
    Verification,
    Restore,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Pad {
    pub id: u64,
    pub name: String,
    pub drag_requested: bool,
    pub native_drag: bool,
    pub tap_requested: bool,
    pub tap: bool,
    pub tap_drag: bool,
    pub drag_lock: bool,
    pub acceleration: Acceleration,
    pub speed: f64,
    /// X-axis units per mm used for both axes, absent on libinput fallback.
    pub resolution_x: Option<u32>,
    pub resolution_source: ResolutionSource,
    /// Calibration failure summary, never a device path or raw input data.
    pub fallback_reason: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Acceleration {
    Yambaru,
    Libinput,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResolutionSource {
    Device,
    Override,
    Unavailable,
}

/// Session totals, current seat state and monotonic libinput timestamps.
/// Do not expose key identities, application names or transferred data.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Seat {
    pub pointer: [f64; 2],
    /// Session-local identity of the keyboard-focused toplevel, if any.
    pub focus: Option<u64>,
    pub buttons_down: usize,
    pub keys_down: usize,
    pub grabbed: bool,
    /// Whether a data-device drag is active.
    pub drag: bool,
    pub motions: u64,
    pub pad_motions: u64,
    pub gain_applications: u64,
    /// Logical left-button transitions, including balanced cancellations.
    pub presses: u64,
    pub releases: u64,
    pub swipes_3: u64,
    pub swipes_4: u64,
    pub last_press_us: Option<u64>,
    /// First nonzero motion after that press, retained across release.
    pub first_motion_after_press_us: Option<u64>,
}
