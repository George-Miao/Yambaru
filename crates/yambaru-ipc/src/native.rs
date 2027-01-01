//! Point-in-time native state returned by explicit snapshot queries only.
//! These samples are not policy revisions or part of the subscription log.
//! Device IDs and output generations are local to the session epoch.

use serde::{Deserialize, Serialize};

/// A larger snapshot is rejected with `exhausted`, never truncated. Providers
/// can stop collecting after the first excess head (`take(MAX_OUTPUTS + 1)`).
pub const MAX_OUTPUTS: usize = 64;
pub const MAX_PADS: usize = 64;
pub const MAX_MICE: usize = 64;

const MAX_NAME: usize = 255;

/// State of the entire session, not a specific surface, credential or client.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Lock {
    /// Includes pending coverage, locker loss and the first desktop repaint.
    Covering,
    /// All active heads are covered and a confirmed locker UI has keyboard
    /// focus.
    Ready,
}

/// A single observation of seat activation, current scanout and input state.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Report {
    pub active: bool,
    /// Omitted when unlocked and on older providers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock: Option<Lock>,
    /// Connected heads in connection order, empty when none are active.
    /// Identify heads by generation within the epoch, not by list position.
    pub outputs: Vec<Output>,
    pub pads: Vec<Pad>,
    pub seat: Seat,
    /// Installed keyboard state, never a pending configuration.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keyboard: Option<Keyboard>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub switches: Option<Switches>,
    /// Absent on older providers; an empty list means no connected mice.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mice: Option<Vec<Mouse>>,
}

impl Report {
    /// Keep output and device lifecycle observable without disclosing locker
    /// input or redraw cadence. Never expose the last unlocked workspace.
    pub fn redact(&mut self, lock: Lock) {
        self.lock = Some(lock);
        self.keyboard = None;
        self.seat = Seat::default();
        for output in &mut self.outputs {
            output.direct_scanout = output
                .direct_scanout
                .map(|state| state.blocked(Some(DirectReason::Locked)));
            output.presented_frame = None;
            output.mirrored_frame = None;
            output.fps = None;
            output.last_frame_us = None;
            output.timing = None;
            output.workspace = None;
        }
    }

    /// Bounds JSON cost independently of the transport's 1 MiB frame cap.
    /// Reject an incomplete report rather than silently hiding devices.
    pub(crate) fn fits(&self) -> bool {
        self.outputs.len() <= MAX_OUTPUTS
            && self.pads.len() <= MAX_PADS
            && self.mice.as_ref().is_none_or(|mice| {
                mice.len() <= MAX_MICE && mice.iter().all(|mouse| mouse.name.len() <= MAX_NAME)
            })
            && self.keyboard.as_ref().is_none_or(|keyboard| {
                keyboard.group < 4
                    && (1..=MAX_NAME).contains(&keyboard.layout.len())
                    && (1..=5000).contains(&keyboard.repeat_delay_ms)
                    && keyboard.repeat_rate_hz <= 100
                    && keyboard.vt_keys.is_none_or(|mask| {
                        mask < 1 << 12 && (mask == 0 || keyboard.sources != Some(0))
                    })
            })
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
                    && self.valid_renderer(output)
                    && self.valid_scanout(output)
                    && output.timing.as_ref().is_none_or(|t| {
                        t.flip_intervals_us.len() <= 31
                            && t.flip_intervals_us.last().copied() == output.last_frame_us
                    })
                    && ((self.active && self.lock.is_none())
                        || (output.fps.is_none()
                            && output.last_frame_us.is_none()
                            && output.timing.is_none()
                            && output.mirrored_frame.is_none()))
                    && self.valid_mirror(output)
            })
            && self.seat.pointer.iter().all(|v| v.is_finite())
    }

    fn valid_renderer(&self, output: &Output) -> bool {
        // One native session binds one renderer and one display card. A
        // primary and a render node have distinct numbers even on one GPU.
        let first = &self.outputs[0];
        if output.drm_render != first.drm_render || output.cross_device != first.cross_device {
            return false;
        }
        let Some(render) = output.drm_render else {
            return !output.cross_device;
        };
        output.backend == Some(Backend::Vulkan)
            && matches!(render, (226, 128..=191))
            && output.drm_primary == first.drm_primary
            && output
                .drm_primary
                .is_some_and(|primary| matches!(primary, (226, 0..=1_048_575)) && primary != render)
    }

    fn valid_scanout(&self, output: &Output) -> bool {
        let Some(state) = output.direct_scanout else {
            return true;
        };
        if self.lock.is_some() {
            return state == state.blocked(Some(DirectReason::Locked));
        }
        if output.cross_device {
            return state == state.blocked(None);
        }
        // A reload can revoke permission before the next flip.
        !state.async_active
            || (self.active
                && state.active
                && output.presented_frame.is_some_and(|frame| frame != 0))
    }

    fn valid_mirror(&self, output: &Output) -> bool {
        let Some(name) = output.mirror_of.as_deref() else {
            return output.mirrored_frame.is_none();
        };
        if !(1..=MAX_NAME).contains(&name.len())
            || name.trim() != name
            || name == output.connector
            || output.workspace.is_some()
            || output.direct_scanout.is_some_and(|state| state.active)
        {
            return false;
        }

        // The configured connector survives unplug or ambiguity. A receipt
        // requires exactly one controller, which may already be further ahead.
        let mut sources = self.outputs.iter().filter(|head| head.connector == name);
        let Some(sample) = output.mirrored_frame else {
            return sources.all(|source| source.mirror_of.is_none());
        };
        let Some(source) = sources.next() else {
            return false;
        };
        sources.next().is_none()
            && source.mirror_of.is_none()
            && output.presented_frame.is_some_and(|frame| frame != 0)
            && sample.generation != 0
            && sample.generation != output.generation
            && sample.generation == source.generation
            && sample.frame != 0
            && source
                .presented_frame
                .is_some_and(|frame| sample.frame <= frame)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Output {
    pub generation: u64,
    pub driver: String,

    /// Scanout DRM primary node (major, minor). Absent on older providers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drm_primary: Option<(u32, u32)>,

    /// DRM render node (major, minor) actually selected by an explicit
    /// preference. Absent for automatic selection, fallback and older senders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drm_render: Option<(u32, u32)>,

    /// Rendering uses a different device from scanout, requiring a copy.
    #[serde(default)]
    pub cross_device: bool,

    pub connector: String,

    /// Configured source connector of a display-only mirror, even when blank.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror_of: Option<String>,

    pub width: i32,
    pub height: i32,
    pub refresh_mhz: u32,
    /// Only present when an explicit startup timing fell back to the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing_fallback: Option<TimingFallback>,
    /// Desktop pixel rotation in counterclockwise degrees. Width and height
    /// always refer to the physical timing, including for portrait outputs.
    #[serde(default)]
    pub rotation: u32,
    pub scale: f64,
    /// Requested display temperature, not a measurement. Older providers
    /// omit this even on a neutral display.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature_kelvin: Option<u16>,
    /// Monitor profile requested for SDR, not proof of a calibrated flip.
    /// Neither the file name nor its contents are public.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icc_configured: Option<bool>,
    /// Omitted on providers predating adaptive refresh support.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vrr: Option<Vrr>,

    /// Omitted on providers predating direct scanout support.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_scanout: Option<DirectScanout>,

    pub signal: Signal,

    /// Last completed page flip, not the most recent submission. Cleared on
    /// output replacement, even if the connector name was reused.
    pub presented_frame: Option<u64>,

    /// Source copied by this output's confirmed flip. Absent for a blank
    /// mirror, while protected or when the source is no longer valid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirrored_frame: Option<MirroredFrame>,

    /// Confirmed flips per second. A new desktop animation starts a fresh
    /// sample. Absent while idle, protected or without two recent samples.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<u32>,

    /// Most recent confirmed flip interval in microseconds, not GPU time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_frame_us: Option<u32>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timing: Option<FrameTiming>,

    /// Composition backend, independent of the kernel display driver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<Backend>,

    /// Present only when the completed frame displayed a workspace.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<Workspace>,
}

/// Oldest to newest measured intervals, including gaps before animations,
/// plus the latest confirmed frame's costs. Missing costs are not zero.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct FrameTiming {
    pub flip_intervals_us: Vec<u32>,
    /// The last composition used one shared Vulkan and KMS buffer.
    #[serde(default)]
    pub gbm: bool,
    /// Command buffer time excluding the packed readback.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_us: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub readback_us: Option<u32>,
    /// CPU copy into a KMS dumb buffer, including rotation if required.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scanout_copy_us: Option<u32>,
}

/// The source output's generation and presented frame, not the mirror's.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct MirroredFrame {
    pub generation: u64,
    pub frame: u64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct DirectScanout {
    pub requested: bool,

    /// Configured permission for asynchronous direct flips, not a client hint.
    #[serde(default)]
    pub allow_tearing: bool,

    /// Last verified presentation, even after a policy change. Hidden as
    /// false while locked.
    pub active: bool,

    /// The displayed direct buffer latched asynchronously. Like `active`,
    /// this is independent of current policy and false while locked.
    #[serde(default)]
    pub async_active: bool,

    /// Obstacle to the next direct frame. A fallback may still be pending
    /// while the last direct frame is on screen.
    pub reason: Option<DirectReason>,
}

impl DirectScanout {
    fn blocked(self, reason: Option<DirectReason>) -> Self {
        Self {
            requested: self.requested,
            allow_tearing: self.allow_tearing,
            active: false,
            async_active: false,
            reason: if self.requested {
                reason
            } else {
                Some(DirectReason::Disabled)
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DirectReason {
    Disabled,
    Software,
    Unsettled,
    Locked,
    NotFullscreen,
    Geometry,
    Color,
    Effects,
    Capture,
    Cursor,
    Layers,
    Private,
    NoBuffer,
    Layout,
    Import,
    Framebuffer,
    Test,
    Commit,
}

/// Adaptive refresh on this connector. `active` describes a confirmed
/// CRTC property, not the physical frequency of the display panel.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Vrr {
    pub requested: VrrPolicy,
    pub capable: bool,
    pub active: bool,
    pub pending: bool,
    /// Failure takes precedence over eligibility. After a rejected disable,
    /// active remains the last verified value until fixed refresh is proven.
    pub inactive_reason: Option<VrrReason>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum VrrPolicy {
    Off,
    Always,
    Fullscreen,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum VrrReason {
    Disabled,
    Unsupported,
    Locked,
    Unsettled,
    NoFullscreen,
    Pending,
    Test,
    Commit,
    Verification,
    Restore,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    Pixman,
    Vulkan,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum TimingFallback {
    Unavailable,
    Rejected,
    Presentation,
}

/// The displayed workspace, identified by `(slot, generation)` within the
/// session epoch. Neither pending flips nor unpresented gestures count.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Workspace {
    pub slot: u32,
    pub generation: u32,

    /// Changes of workspace since this head's first workspace presentation.
    pub switches: u64,

    pub mode: WorkspaceMode,

    /// Signed displacement in logical pixels along the navigation axis.
    pub offset: i32,

    /// One-based highlighted card on a presented, unobscured overview.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overview_number: Option<u32>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorkspaceMode {
    Idle,
    Pan,
    Switch,
    Overview,
    Help,
    KeyMode,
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

    /// A verified signal with no activation or rollback pending. Older
    /// providers expose only the last flip, which may predate a rejection.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settled: Option<bool>,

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

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Keyboard {
    /// Zero-based index of the active XKB group.
    pub group: u32,
    /// Display name of that group, not the keymap or a list of bindings.
    pub layout: String,
    pub memory: LayoutMemory,
    pub repeat_delay_ms: u32,
    /// Zero disables client repeat.
    pub repeat_rate_hz: u32,
    /// Count of admitted keyboards. Older providers omit this count.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sources: Option<usize>,

    /// Bits 0 through 11 correspond to F1 through F12. Each set bit requires
    /// one admitted keyboard reporting Ctrl, Alt and that physical key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vt_keys: Option<u16>,

    /// True when no release command awaits a decision, regardless of held keys.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settled: Option<bool>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LayoutMemory {
    Global,
    PerWindow,
}

/// A switch is on if any connected reporter has it on. No reporter is
/// distinct from a reported off state.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Switches {
    pub lid_closed: Option<bool>,
    pub tablet_mode: Option<bool>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Setting {
    /// None selects the device default.
    pub requested: Option<bool>,
    /// Device readback. None means unsupported, not disabled.
    pub effective: Option<bool>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Mouse {
    pub id: u64,
    pub name: String,
    pub natural_scroll: Setting,
    pub left_handed: Setting,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disable_while_typing: Option<Setting>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub natural_scroll: Option<Setting>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub left_handed: Option<Setting>,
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

/// Applied behavior only. No selector or stable reference to the matching rule.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PlacementEffect {
    pub output: PlacementOutput,
    pub workspace: PlacementWorkspace,
    pub floating: bool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlacementOutput {
    Default,
    Matched,
    /// The preferred output was absent; ordinary placement applied.
    Unavailable,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlacementWorkspace {
    Current,
    ReusedEmpty,
    /// Placed on the previously inactive tail, not necessarily followed.
    New,
}

/// Classification at gesture begin. The route does not imply delivery to
/// a client or a completed navigation action.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Gesture {
    pub kind: GestureKind,
    pub fingers: u32,
    pub route: GestureRoute,
    pub state: GestureState,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GestureKind {
    Swipe,
    Pinch,
    Hold,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GestureRoute {
    Client,
    Navigation,
    Reserved,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GestureState {
    Active,
    Ended,
    Cancelled,
}

/// Pointer routing only. Never names the client or the pressed surface.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GrabOwner {
    Implicit,
    Popup,
    DataDevice,
    Window,
    Workspace,
    Draining,
}

/// Session totals, current seat state and monotonic libinput timestamps.
/// Do not expose key identities, application names or transferred data.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Seat {
    pub pointer: [f64; 2],
    /// Session-local identity of the keyboard-focused toplevel, if any.
    pub focus: Option<u64>,
    /// First-map result for a confirmed focused root. Omitted without a
    /// publishable rule receipt, even if the seat still has a focus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_placement: Option<PlacementEffect>,
    pub buttons_down: usize,
    pub keys_down: usize,
    pub grabbed: bool,
    /// Includes compositor grabs that consume the initiating press before
    /// the pointer protocol sees it. Absent if idle or unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grab_owner: Option<GrabOwner>,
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
    /// Most recently started sequence, including cancellation on unplug.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_gesture: Option<Gesture>,
    pub last_press_us: Option<u64>,
    /// First nonzero motion after that press, retained across release.
    pub first_motion_after_press_us: Option<u64>,
}
