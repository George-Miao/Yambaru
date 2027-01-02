//! The seat and scanout share one owner. Dispatch every source each turn:
//! libinput can have queued work even after its descriptor stops being
//! readable.

use std::{
    io,
    task::{Context, Poll},
    time::{Duration, Instant},
};

use smithay::{
    backend::renderer::pixman::PixmanRenderer,
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::pixman::Image,
    reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind,
    wayland::pointer_gestures::PointerGesturesState,
};
use yambaru_color::{Target as Destination, Temperature};
use yambaru_kms::{Display, Encoding, Event, FlipMode, FrameRefresh, OutputId, SignalFailure, SignalState, TimingFallback, VrrState};
use yambaru_render::Frame;
#[cfg(feature = "test-input")]
use yambaru_render::Renderer;

use self::route::Route;

#[cfg(all(test, feature = "test-input"))]
pub(in crate::session) use rate::sample_fps;
pub(in crate::session) use rate::{fps, reset_fps};
pub use rate::{FrameCost, FrameTiming};

use super::{
    GrabOwner, GraphicsConfig, OutputConfig, Session, State, VrrMode, WorkspaceStatus, gpu::Pipeline, keyboard,
    presentation::Stamp, server,
};
use crate::native::{Config, Delivery, Input, Mouse, Pad, Stats, Switches};

mod input;
mod mirror;
mod power;
mod present;
mod primary;
mod rate;
pub(super) mod route;
mod scanout;
mod signal;
pub use primary::DirectReason;
pub(super) mod slot;
mod temperature;

#[cfg(test)]
mod tests;

/// A borrowed observation of one connected native output.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NativeOutput<'a> {
    pub generation: u64,
    pub driver: &'a str,

    /// DRM primary node (major, minor) for this output generation.
    pub drm_primary: (u32, u32),
    /// A requested, verified render node. Absent on the default or fallback
    /// route.
    pub drm_render: Option<(u32, u32)>,
    /// This renderer requires composition even for a fullscreen client.
    pub cross_device: bool,

    pub connector: &'a str,
    /// A display-only sink has no workspace, even if its source is unplugged.
    pub mirror_of: Option<&'a str>,
    /// Source generation and frame sampled by the last verified mirror flip.
    pub mirrored_frame: Option<(u64, u64)>,
    pub width: i32,
    pub height: i32,
    pub refresh_mhz: u32,
    pub timing_fallback: Option<TimingFallback>,
    /// Counterclockwise degrees, independent of the physical mode dimensions.
    pub rotation: u32,
    pub scale: f64,
    pub signal: SignalState,
    pub white_nits: u16,
    /// Requested display adjustment, not a panel measurement or flip receipt.
    pub temperature_kelvin: u16,
    /// Configuration only. A PQ signal bypasses even a configured profile.
    pub icc_configured: bool,
    pub vrr_mode: VrrMode,
    /// The current policy permits adaptive scanout on this output.
    pub vrr_eligible: bool,
    pub vrr: VrrState,
    /// Policy, verified primary and most recent obstacle are independent.
    pub direct_scanout: bool,
    pub allow_tearing: bool,
    pub direct_active: bool,
    pub async_active: bool,
    pub direct_reason: Option<DirectReason>,

    /// Last confirmed flip in this generation, never a submitted frame.
    pub presented_frame: Option<u64>,

    /// Measured over the latest 32 confirmed flips within one second.
    pub fps: Option<u32>,

    /// Microseconds between the two most recent flips in that sample.
    pub last_frame_us: Option<u32>,
    pub timing: Option<FrameTiming>,

    /// Workspace shown by that flip when workspace policy is enabled.
    pub workspace: Option<WorkspaceStatus>,
}

/// A point-in-time view of native devices and the shared Wayland seat.
pub struct NativeStatus<'a> {
    pub active: bool,

    /// The active composition pipeline is Vulkan rather than Pixman.
    pub vulkan: bool,

    route: &'a Route,
    screens: &'a [Screen],
    display: &'a Display,
    state: &'a State,
    pub pointer: [f64; 2],

    /// Session-local identity of the keyboard-focused toplevel.
    pub focus: Option<u64>,

    pub buttons_down: usize,
    pub keys_down: usize,
    pub grabbed: bool,
    pub drag: bool,
    pub stats: Stats,
    input: Option<&'a Input>,
}

impl NativeStatus<'_> {
    /// In connection order. The first non-mirror head is primary.
    pub fn outputs(&self) -> impl Iterator<Item = NativeOutput<'_>> {
        let measure = self.active && !self.state.locked();
        self.screens.iter().map(move |screen| {
            let (fps, timing) = if measure && screen.ready() {
                rate::snapshot(&screen.head)
            } else {
                (None, None)
            };
            let config = self.state.graphics.outputs.get(&screen.mode.connector);
            // The last confirmed plane outlives the policy that admitted it.
            let primary = if measure && screen.receipt.frame().is_some() {
                self.display
                    .direct_mode(screen.mode.id)
                    .expect("live display generation")
            } else {
                None
            };
            NativeOutput {
                generation: screen.mode.id.get(),
                driver: &screen.mode.driver,
                drm_primary: screen.mode.primary,
                drm_render: self.route.render_device(),
                cross_device: self.route.cross_device(),
                connector: &screen.mode.connector,
                mirror_of: config.and_then(|output| output.mirror_of.as_deref()),
                mirrored_frame: self.mirrored_frame(screen),
                width: screen.mode.width,
                height: screen.mode.height,
                refresh_mhz: screen.mode.refresh_mhz,
                timing_fallback: screen.mode.timing_fallback,
                rotation: screen.head.current_transform().degrees(),
                scale: screen.head.current_scale().fractional_scale(),
                presented_frame: screen.receipt.frame(),
                fps,
                last_frame_us: timing
                    .as_ref()
                    .and_then(|t| t.flip_intervals_us().last().copied()),
                timing,
                workspace: self.state.workspace_status(screen.mode.id.get() as usize),
                signal: screen.reported_signal(),
                white_nits: screen.requested_white(),
                temperature_kelvin: screen.temperature.kelvin(),
                icc_configured: config.is_some_and(|o| o.calibration.is_some()),
                direct_scanout: screen.direct_scanout,
                allow_tearing: screen.allow_tearing,
                direct_active: primary.is_some(),
                async_active: primary == Some(FlipMode::Async),
                direct_reason: screen.direct_reason(self),
                vrr_mode: screen.vrr_mode,
                vrr_eligible: screen.vrr_eligible(self.state),
                vrr: self
                    .display
                    .vrr(screen.mode.id)
                    .expect("live display generation"),
            }
        })
    }

    pub fn pads(&self) -> impl Iterator<Item = &Pad> {
        self.input.into_iter().flat_map(Input::pads)
    }

    pub fn mice(&self) -> impl Iterator<Item = &Mouse> {
        self.input.into_iter().flat_map(Input::mice)
    }

    pub fn switches(&self) -> Switches {
        self.input.map(Input::switches).unwrap_or_default()
    }

    pub fn keyboard(&self) -> keyboard::Status<'_> {
        self.state.keys.status()
    }

    /// Includes compositor-owned interactions outside the wl_pointer grab.
    pub fn grab_owner(&self) -> Option<GrabOwner> {
        if self.active && self.state.keyboard_active && !self.state.locked() {
            self.state.grab_owner()
        } else {
            None
        }
    }

    /// Currently admitted keyboard devices, independent of keys held.
    pub fn keyboard_sources(&self) -> usize {
        self.input.map_or(0, Input::keyboard_sources)
    }

    /// Bit 0 through 11 indicate Ctrl+Alt+F1 through F12 on an admitted
    /// keyboard.
    pub fn keyboard_vt_keys(&self) -> u16 {
        self.input.map_or(0, Input::keyboard_vt_keys)
    }

    /// No native release command is awaiting its final source check.
    pub fn keyboard_settled(&self) -> bool {
        self.state.release_deadline().is_none()
    }
}

pub(super) struct Native {
    // Input closes its restricted descriptors through the still-live seat.
    input: Option<Input>,
    display: Display,
    standby: Option<power::Standby>,
    seat: Activation,
    screens: Vec<Screen>,
    route: Route,
    started: bool,
    next_frame: u64,
    pending_config: Option<Config>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Activation {
    Disabled,
    Enabling,
    Ready,
}

#[derive(Clone, Copy)]
enum Receipt {
    Absent,
    RecoveringRefresh,
    Presented(u64),
}

impl Receipt {
    // A verified CRTC can still have a withdrawn shell frame. It does
    // not restore this head's authority or revoke a sibling's grant.
    fn rejected(self, settled: bool) -> Self {
        match self {
            Self::RecoveringRefresh if settled => Self::RecoveringRefresh,
            _ => Self::Absent,
        }
    }

    fn preserves_grant(self, state: &State, id: usize) -> bool {
        matches!(self, Self::RecoveringRefresh) && state.sharing_elsewhere(id)
    }

    fn frame(self) -> Option<u64> {
        match self {
            Self::Presented(frame) => Some(frame),
            Self::Absent | Self::RecoveringRefresh => None,
        }
    }
}

struct Screen {
    mode: yambaru_kms::Output,
    head: Output,
    canvas: Option<Image<'static, 'static>>,
    signal: SignalState,
    white_nits: u16,
    pending_signal: Option<signal::Request>,
    temperature: Temperature,
    vrr_mode: VrrMode,
    direct_scanout: bool,
    allow_tearing: bool,
    direct_reason: Option<DirectReason>,
    // None forces reconciliation after a flip even if policy did not change.
    vrr_request: Option<bool>,
    filter: Option<temperature::Filter>,
    receipt: Receipt,
    pending_cost: Option<(u64, FrameCost)>,
    pool: scanout::Pool,
    mirror: Option<Box<mirror::Mirror>>,
    // Only a matching, confirmed flip lets the next alternating slot reuse
    // these pixels. The display never lends it before then.
    damage: Option<slot::Damage>,
    dirty: bool,
}

impl Session {
    /// Bind a native seat inside the owning Compio runtime. Dispatch once
    /// before waiting, just as for a nested session. `driver` restricts DRM
    /// selection by kernel driver name, not by device node.
    pub fn bind_native(
        socket: &str,
        driver: Option<&str>,
        config: Config,
        binding: impl FnMut() + 'static,
    ) -> io::Result<Self> {
        config.validate().map_err(io::Error::other)?;
        let listener = server::bind(socket)?;
        let display = Display::open(driver)?;
        let mut session = Self::create(listener, display.devices().name(), binding)?;
        let state = &mut session.state;
        PointerGesturesState::new::<State>(&state.display);
        state.native = true;
        state.pointer_inside = false;
        state.keyboard_active = false;
        session.native = Some(Box::new(Native {
            input: None,
            display,
            standby: None,
            seat: Activation::Disabled,
            screens: Vec::new(),
            route: Route::Pending,
            started: false,
            next_frame: 1,
            pending_config: Some(config),
        }));
        Ok(session)
    }

    /// Bind a native desktop with workspace navigation and XDG activation.
    /// Configure any preferred render node before the first dispatch.
    /// Install the configured keyboard profile before dispatching. F12 is a
    /// client key here, not a reserved callback.
    pub fn bind_desktop(
        socket: &str,
        driver: Option<&str>,
        config: Config,
        binding: impl FnMut() + 'static,
    ) -> io::Result<Self> {
        let mut session = Self::bind_native(socket, driver, config, binding)?;
        session.state.enable_desktop()?;
        Ok(session)
    }

    /// Exercise the workspace policy on real VKMS scanouts in the isolated
    /// guest. Keep Pixman ownership even across output loss and VT switches.
    #[cfg(feature = "test-input")]
    pub fn bind_vkms_workspaces(
        socket: &str,
        config: Config,
        binding: impl FnMut() + 'static,
    ) -> io::Result<Self> {
        let mut session = Self::bind_native(socket, Some("vkms"), config, binding)?;
        session.native.as_mut().unwrap().route = Route::Pixman;
        session.state.enable_workspaces()?;
        Ok(session)
    }

    /// Exercise the native display controller with a pinned software GPU in
    /// an isolated VKMS guest. No render node or timeline capability is used.
    #[cfg(feature = "test-input")]
    pub fn bind_vkms(
        socket: &str,
        config: Config,
        binding: impl FnMut() + 'static,
    ) -> io::Result<Self> {
        let icd = std::env::var("VK_DRIVER_FILES").map_err(io::Error::other)?;
        if std::env::var("YAMBARU_RENDER_KVM").as_deref() != Ok("1")
            || std::env::var("YAMBARU_RENDER_VKMS").as_deref() != Ok("1")
            || std::env::var("YAMBARU_LAVAPIPE").as_ref() != Ok(&icd)
            || icd.contains(':')
            || !icd.contains("lvp_icd")
        {
            return Err(io::Error::other("VKMS fixture requires isolated Lavapipe"));
        }
        let renderer = Renderer::new(None).map_err(io::Error::other)?;
        if !renderer.device_name().contains("llvmpipe") {
            return Err(io::Error::other("VKMS fixture requires isolated Lavapipe"));
        }
        let mut session = Self::bind_native(socket, Some("vkms"), config, binding)?;
        session.gpu = Some(Pipeline::new(&mut session.state, renderer, None)?);
        session.native.as_mut().unwrap().route = Route::Lavapipe;
        Ok(session)
    }

    /// Exercise the real desktop and primary plane in the isolated VKMS guest.
    #[cfg(feature = "test-input")]
    pub fn bind_vkms_desktop(
        socket: &str,
        config: Config,
        binding: impl FnMut() + 'static,
    ) -> io::Result<Self> {
        let mut session = Self::bind_vkms(socket, config, binding)?;
        session.state.enable_desktop()?;
        Ok(session)
    }

    /// Stock VKMS has no non-desktop property control. Only its isolated
    /// Vulkan desktop may supply that classification for a guest connector.
    #[cfg(feature = "test-input")]
    pub fn designate_vkms_lease(&mut self, connector: &str) -> io::Result<()> {
        let native = self
            .native
            .as_mut()
            .filter(|native| {
                matches!(native.route, Route::Lavapipe) && !native.started && self.state.desktop()
            })
            .ok_or(io::ErrorKind::Unsupported)?;
        native.display.designate_vkms_lease(connector)
    }

    /// Isolated Vulkan workspace fixture, with the same VKMS and ICD checks
    /// as the ordinary render fixture. No input-method provider is exposed.
    #[cfg(feature = "test-input")]
    pub fn bind_vkms_scene(
        socket: &str,
        config: Config,
        binding: impl FnMut() + 'static,
    ) -> io::Result<Self> {
        let mut session = Self::bind_vkms(socket, config, binding)?;
        session.state.enable_render_workspaces()?;
        Ok(session)
    }

    /// Replace the requested pointer profiles. The newest valid request wins if
    /// the seat is inactive or an interaction still owns the pointer.
    pub fn reload_native(&mut self, config: Config) -> io::Result<()> {
        let native = self
            .native
            .as_mut()
            .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "not a native session"))?;
        config.validate().map_err(io::Error::other)?;
        native.pending_config = Some(config);
        native.apply_config(&self.state)
    }

    pub fn native_status(&self) -> Option<NativeStatus<'_>> {
        let native = self.native.as_ref()?;
        let state = &self.state;
        let locked = state.locked();
        let pointer = if locked {
            [0.; 2]
        } else {
            let location = state.pointer.current_location();
            [location.x, location.y]
        };
        let input = native.input.as_ref();
        let visible = input.filter(|_| !locked);
        Some(NativeStatus {
            active: native.seat != Activation::Disabled,
            vulkan: self.gpu.is_some(),
            route: &native.route,
            screens: &native.screens,
            display: &native.display,
            state,
            pointer,
            focus: if locked { None } else { state.focus_id() },
            buttons_down: visible.map_or(0, Input::buttons_down),
            keys_down: visible.map_or(0, Input::keys_down),
            grabbed: !locked && state.grabbed(),
            drag: !locked && state.dragging(),
            stats: visible.map(Input::stats).unwrap_or_default(),
            input,
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(native) = &mut self.native {
            native.suspend(&mut self.state, self.gpu.as_deref_mut());
        } else {
            self.state.stop_sharing();
        }
    }
}

impl Native {
    pub(super) fn export_source(&self, connector: &str) -> io::Result<u64> {
        let screen = self
            .screens
            .iter()
            .find(|s| s.mirror.is_none() && s.mode.connector == connector && !s.parked())
            .ok_or(io::ErrorKind::NotFound)?;
        if self.seat != Activation::Ready || !screen.ready() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        Ok(screen.mode.id.get())
    }

    // A chooser can expose any monitor. A requested policy is not evidence
    // that activation or fallback has reached a verified scanout.
    pub(super) fn portal_ready(&self, state: &State) -> bool {
        self.seat == Activation::Ready
            && self.screens.iter().any(|screen| screen.mirror.is_none())
            && self.screens.iter().all(|screen| {
                screen.mirror.is_some()
                    || screen.ready()
                    || (screen.settled()
                        && screen
                            .receipt
                            .preserves_grant(state, screen.mode.id.get() as usize))
            })
    }

    pub(super) fn sync_outputs(
        &mut self,
        state: &mut State,
        mut gpu: Option<&mut Pipeline>,
    ) -> io::Result<()> {
        if self.seat == Activation::Disabled || self.paused() {
            return Ok(());
        }
        for screen in &mut self.screens {
            // A reload can arrive during acquisition. Reconcile it before
            // waiting for a settled screen to admit input on that seat.
            screen.sync_signal(&mut self.display, state, gpu.as_deref_mut())?;
            // A withheld receipt is not a policy change. Keep any failure
            // latched until the recovery frame itself has been verified.
            if self.seat != Activation::Ready || !screen.ready() {
                continue;
            }
            let enable = screen.vrr_eligible(state);
            if screen.vrr_request != Some(enable) {
                // Only request a new composition for a CRTC change which can
                // proceed now. A pending flip supplies its own next wake.
                if self.display.request_vrr(screen.mode.id, enable)? {
                    screen.request_scanout(state, gpu.as_deref_mut());
                }
                screen.vrr_request = Some(enable);
            }
        }
        Ok(())
    }

    pub(super) fn update_outputs(
        &mut self,
        state: &mut State,
        mut gpu: Option<&mut Pipeline>,
        config: &GraphicsConfig,
    ) {
        state.reload_mirror_privacy(config);
        let mut switching = false;
        let fallback = OutputConfig::default();
        for screen in &mut self.screens {
            let output = config
                .outputs
                .get(&screen.mode.connector)
                .unwrap_or(&fallback);
            if screen.stage_signal(output) && screen.mirror.is_none() {
                switching = true;
                if let Some(gpu) = gpu.as_deref_mut() {
                    gpu.revoke(Some(screen.mode.id.get() as usize));
                }
            }
            screen.vrr_mode = output.vrr;
            if screen.direct_scanout != output.direct_scanout
                || screen.allow_tearing != output.allow_tearing
            {
                screen.direct_scanout = output.direct_scanout;
                screen.allow_tearing = output.allow_tearing;
                screen.direct_reason = Some(DirectReason::NoBuffer);
                if screen.mirror.is_none()
                    && let Some(gpu) = gpu.as_deref_mut()
                {
                    // Re-evaluate even an unchanged fullscreen surface. On
                    // disable, an in-flight primary also needs a successor.
                    gpu.request_scanout(state, screen.mode.id.get() as usize);
                }
            }
            let tint_changed = screen.temperature != output.temperature;
            let previous = state
                .graphics
                .outputs
                .get(&screen.mode.connector)
                .and_then(|o| o.calibration.as_ref());
            if !tint_changed && previous == output.calibration.as_ref() {
                continue;
            }
            screen.temperature = output.temperature;
            screen.damage = None;
            if screen.mirror.is_some() {
                screen.request_scanout(state, gpu.as_deref_mut());
            }
            if let Some(gpu) = gpu.as_deref_mut() {
                if tint_changed && screen.mirror.is_none() {
                    gpu.set_temperature(state, screen.mode.id.get() as usize, output.temperature);
                }
            } else {
                screen.filter =
                    temperature::Filter::new(output.temperature, output.calibration.as_ref());
                screen.dirty = true;
            }
        }
        if switching {
            // A chooser may name any display. Revoke it at acceptance, not
            // after an old flip or GPU fence eventually finishes.
            state.stop_sharing();
            state.dirty = true;
        }
    }

    pub(super) fn sync_leases(&mut self, state: &mut State) -> io::Result<()> {
        let allowed = self.seat == Activation::Ready
            && !state.locked()
            && !self.paused()
            && self.display.disable_deadline().is_none()
            && self.screens.iter().any(Screen::ready_for_input);
        state.leases.sync(
            &state.display,
            &mut self.display,
            allowed,
            &mut state.retired,
        )
    }

    pub(super) fn started(&self) -> bool {
        self.started
    }

    pub(super) fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        super::any_ready([
            self.display.poll_ready(cx),
            self.input
                .as_ref()
                .map_or(Poll::Pending, |input| input.poll_ready(cx)),
        ])
    }

    pub(super) fn dispatch(
        &mut self,
        state: &mut State,
        gpu: &mut Option<Box<Pipeline>>,
    ) -> io::Result<()> {
        if !self.started && state.graphics.drm_lease {
            self.display.enable_leasing();
        }
        self.started = true;
        let mut topology = false;
        for event in self
            .display
            .dispatch(|name| state.graphics.outputs.get(name)?.timing)?
        {
            match event {
                Event::Enabled => self.seat = Activation::Enabling,
                Event::Disabled => {
                    self.suspend(state, gpu.as_deref_mut());
                    self.display.acknowledge_disable()?;
                }
                Event::Added(mode) => {
                    self.add(state, gpu, mode)?;
                    topology = true;
                }
                Event::Removed(id) => {
                    self.remove(state, gpu.as_deref_mut(), id);
                    topology = true;
                }
                Event::Waking(id) => {
                    let screen = self
                        .screens
                        .iter_mut()
                        .find(|s| s.mode.id == id)
                        .expect("retained native display");
                    reset_fps(&screen.head);
                    if screen.mirror.is_none() {
                        state.head(id.get() as usize).clock.reset();
                    }
                    screen.damage = None;
                    screen.signal = self.display.signal(id)?;
                    screen.receipt = Receipt::Absent;
                    screen.vrr_request = None;
                    screen.dirty = true;
                    state.invalidate_lock_output(id.get() as usize);
                    if let Some(mirror) = &mut screen.mirror {
                        mirror.discard(state, id.get() as usize);
                        screen.request_scanout(state, gpu.as_deref_mut());
                    }
                }
                Event::Discarded {
                    id,
                    frame,
                    refresh_only,
                } => {
                    let Some(screen) = self.screens.iter_mut().find(|s| s.mode.id == id) else {
                        continue;
                    };
                    // The CRTC latched a buffer, but its contents no longer
                    // have a publishable receipt. Never reuse the old one.
                    reset_fps(&screen.head);
                    screen.damage = None;
                    screen.pending_cost = None;
                    screen.receipt = if refresh_only {
                        Receipt::RecoveringRefresh
                    } else {
                        Receipt::Absent
                    };
                    screen.vrr_request = None;
                    let head = id.get() as usize;
                    state.invalidate_lock_output(head);
                    screen.signal = self.display.signal(id)?;
                    if let Some(mirror) = &mut screen.mirror {
                        mirror.discard(state, head);
                        screen.request_scanout(state, gpu.as_deref_mut());
                        continue;
                    }
                    state.head(head).clock.reset();
                    state.discard_capture(head, refresh_only);
                    let discarded = match gpu {
                        Some(pipeline) => pipeline.discarded(state, id.get(), frame),
                        None => state.discard_scanout(id.get(), frame),
                    };
                    state.withdraw_scanout(head);
                    if discarded || refresh_only {
                        if let Some(pipeline) = gpu.as_mut() {
                            pipeline.retarget(state, head, screen.destination()?);
                            if !screen.parked() {
                                // Refresh recovery and a failed SDR readback
                                // need a new flip even if the target is
                                // unchanged.
                                pipeline.request_scanout(state, head);
                            }
                        } else {
                            screen.retry_software(state);
                        }
                    }
                }
                Event::Flipped { id, frame, stamp } => {
                    let Some(screen) = self.screens.iter_mut().find(|s| s.mode.id == id) else {
                        continue;
                    };
                    let mut flags = Kind::empty();
                    flags.set(Kind::Vsync, stamp.vsync);
                    flags.set(Kind::HwClock, stamp.hardware_clock);
                    flags.set(Kind::HwCompletion, stamp.hardware_completion);
                    let signal = self.display.signal(id)?;
                    let variable = screen.mirror.is_none() && self.display.vrr(id)?.active;
                    let confirmed = if let Some(mirror) = &mut screen.mirror {
                        mirror.confirm(state, id.get() as usize, frame, signal.settled)
                    } else if let Some(gpu) = gpu {
                        gpu.flipped(
                            state,
                            id.get(),
                            frame,
                            Stamp {
                                time: stamp.time,
                                sequence: stamp.sequence,
                                flags,
                                variable,
                            },
                            !stamp.estimated,
                        )
                    } else {
                        state.flipped(id.get(), frame, stamp.time)
                    };
                    if screen.mirror.is_none() {
                        let fixed = confirmed
                            && signal.settled
                            && !stamp.estimated
                            && !variable
                            && !state.locked();
                        let clock = &mut state.head(id.get() as usize).clock;
                        if fixed {
                            clock.presented(stamp.time);
                        } else {
                            clock.reset();
                        }
                    }
                    // Settle a submitted change or revisit a request that
                    // had to wait for this flip, including after wake.
                    screen.vrr_request = None;
                    // A revoked desktop receipt can still have completed a
                    // KMS transition. Render the next cover for the actual
                    // signal without granting access on that stale flip.
                    let cost = screen.pending_cost.take();
                    if confirmed {
                        screen.receipt = Receipt::Presented(frame);
                        if !state.locked() {
                            rate::record(
                                &screen.head,
                                (!stamp.estimated).then_some(stamp.time),
                                cost.filter(|(pending, _)| *pending == frame)
                                    .map(|(_, cost)| cost)
                                    .unwrap_or_default(),
                                state.shown_motion(id.get() as usize),
                            );
                        }
                    } else {
                        reset_fps(&screen.head);
                        screen.damage = None;
                        // A matching KMS event replaced the previous picture
                        // even if its shell, lock or sharing receipt expired.
                        screen.receipt = screen.receipt.rejected(signal.settled);
                        if screen.mirror.is_none() {
                            state.withdraw_scanout(id.get() as usize);
                        }
                        screen.request_scanout(state, gpu.as_deref_mut());
                    }
                    if signal != screen.signal {
                        screen.signal = signal;
                        if screen.mirror.is_some() {
                            if !signal.settled {
                                screen.request_scanout(state, gpu.as_deref_mut());
                            }
                        } else if let Some(pipeline) = gpu.as_mut() {
                            pipeline.retarget(state, id.get() as usize, screen.destination()?);
                        }
                    }
                }
            }
        }
        // A VT transition retires all heads together. Do not push every
        // window onto a transient survivor while the batch is still changing.
        if topology {
            if state.workspaces.is_none() {
                state.rehome_scanouts();
            }
            state.sync_mirrors();
        }
        let visible = self.screens.iter().any(Screen::ready_for_input);
        // A seat with no connector still owns input and tracks device changes.
        if self.seat == Activation::Enabling
            && (visible
                || self
                    .screens
                    .iter()
                    .all(|s| s.mirror.is_some() || s.parked()))
        {
            self.enable()?;
        } else if visible && !state.keyboard_active {
            // Replug on a continuously enabled seat. Revoke any input queued
            // during the outputless interval before restoring client focus.
            self.input
                .as_mut()
                .expect("enabled seat")
                .cancel(|event| state.native_event(event));
        }
        if visible && !state.keyboard_active {
            state.enter_scanout();
            state.sync_seat();
        } else if topology {
            state.sync_seat();
        }
        if let Some(input) = &mut self.input {
            let locked = state.locked();
            let sleeping = self.display.sleeping();
            let waking = state.waking_keyboard();
            input.measure(!locked);
            // A lock shortcut can revoke this very batch. Leave the tail
            // for reset_lock_input rather than measuring or forwarding it.
            input.dispatch_while(|delivery| {
                let Delivery::Routed(event, sources) = delivery else {
                    state.interrupt_assistance();
                    return true;
                };
                if sleeping && !waking {
                    // Unplug still retires the advertised objects. It must
                    // not wake the display or deliver any queued input.
                    state.retire_device(&event);
                    // Consume the wake edge. Subsequent keys can complete a
                    // physical console chord, but have no client focus.
                    if input::activity(&event) {
                        self.display.wake();
                        return false;
                    }
                    return true;
                }
                if locked
                    && let Some(timer) = &mut self.standby
                    && input::activity(&event)
                {
                    state.dirty |= timer.reset();
                }
                state.device_event(event, sources, |vt| self.display.switch_vt(vt))
                    && (locked || !state.locked())
            })?;
            // Standby starts with a drained seat and no held keys. Only a
            // fresh physical down can start a keyboard wake.
            if sleeping || waking {
                state.sync_key_wake(input.keys_down() != 0);
            }
            if state.assistance.armed() && input.pointer_busy() {
                state.interrupt_assistance();
            }
            state.touch_capability(input.has_touchscreen());
            if state.desktop() {
                let pointer = input.has_pointer();
                // The isolated KMS renderer has a separate virtual pointer.
                #[cfg(feature = "test-input")]
                let pointer = pointer || matches!(self.route, Route::Lavapipe);
                state.pointer_device(pointer);
            }
        }
        self.apply_config(state)
    }

    // A budgeted batch owns the next wake until libinput has drained.
    // Don't commit in front of queued device loss or rearm an overdue timer.
    pub(super) fn drained_input(&self) -> Option<&Input> {
        self.input.as_ref().filter(|input| input.drained())
    }

    // A busy head already has a KMS wake. Never arm a layout timer for an
    // outputless seat or a generation parked after signal verification.
    pub(super) fn paint_deadline(&self, state: &State) -> Option<Instant> {
        if self.paused() {
            return None;
        }
        self.screens
            .iter()
            .filter(|screen| screen.mirror.is_none() && screen.idle(state))
            .filter_map(|screen| {
                // A lock request or newly granted UI after paint hasn't yet
                // propagated to screen.dirty. Busy heads have their own wake.
                if state.dirty {
                    return Some(state.started);
                }
                let id = screen.mode.id.get() as usize;
                if screen.dirty {
                    // A rejected modeset has no flip to wake Pixman, even
                    // in a basic session with no workspaces or layout timer.
                    Some(state.workspace_barrier_for(id).unwrap_or(state.started))
                } else if state.covering() || state.workspaces.is_none() {
                    None
                } else {
                    state.scene_deadline(id)
                }
            })
            .min()
    }

    pub(super) fn paint(
        &mut self,
        state: &mut State,
        renderer: &mut PixmanRenderer,
    ) -> io::Result<()> {
        if self.paused() {
            state.dirty = false;
            return Ok(());
        }
        let workspace = state.workspaces.is_some();
        if workspace {
            state.prepare_workspaces()?;
        }
        if std::mem::take(&mut state.dirty) {
            if !workspace {
                state.refresh();
            }
            for screen in &mut self.screens {
                if screen.mirror.is_none() {
                    screen.dirty = true;
                }
            }
        }
        let now = Instant::now();
        for screen in &mut self.screens {
            let id = screen.mode.id;
            let index = id.get() as usize;
            if screen.mirror.is_some() || !screen.idle(state) {
                continue;
            }
            let ready = if screen.dirty {
                state
                    .workspace_barrier_for(index)
                    .is_none_or(|cap| cap <= now)
            } else {
                !state.covering() && state.scene_due(index, now)
            };
            if !ready {
                continue;
            }
            let frame = self.next_frame;
            let result = self
                .display
                .present(id, frame, Encoding::Sdr, |bytes, w, h, stride| {
                    screen.damage = None;
                    slot::Slot::new(bytes, w, h, stride)?.draw(
                        state,
                        renderer,
                        index,
                        &screen.head,
                        &mut screen.canvas,
                    )?;
                    // Pixman's complete display copy, including overlays and
                    // rotation, is independent of the retained canvas and
                    // exports.
                    if let Some(filter) = &screen.filter {
                        filter.apply(&mut bytes[..stride * h as usize], w as usize, stride);
                    }
                    Ok(screen.frame_refresh(state))
                });
            if state.submitted(index, id.get(), frame, result)? {
                screen.dirty = false;
                self.next_frame += 1;
            } else {
                screen.signal = self.display.signal(id)?;
                screen.retry_software(state);
            }
        }
        if workspace
            && !self
                .screens
                .iter()
                .any(|s| s.mirror.is_none() && s.dirty && !s.parked())
        {
            state.workspace_admitted();
        }
        Ok(())
    }

    pub(super) fn reject_hdr(&mut self, head: usize) -> io::Result<Option<Destination>> {
        let screen = self
            .screens
            .iter_mut()
            .find(|s| s.mode.id.get() as usize == head)
            .ok_or(io::ErrorKind::NotFound)?;
        screen.signal = self.display.reject_hdr(screen.mode.id)?;
        screen.destination()
    }

    pub(super) fn can_overlap(&self, head: usize) -> bool {
        !self.paused()
            && self
                .screens
                .iter()
                .any(|screen| screen.mode.id.get() as usize == head && screen.ready_for_input())
    }

    pub(super) fn present(&mut self, state: &State, frame: &Frame) -> io::Result<Submission> {
        let screen = self
            .screens
            .iter_mut()
            .find(|s| s.mode.id.get() == frame.target.output)
            .ok_or(io::ErrorKind::NotFound)?;
        if let Some(out) = frame.scanout() {
            return screen.present_scanout(&mut self.display, state, frame, out);
        }
        let id = screen.mode.id;
        let encoding = screen.signal.target;
        let mut damage = None;
        let mut copy = None;
        let accepted =
            self.display
                .present(id, frame.target.frame, encoding, |dst, w, h, stride| {
                    // A rejected commit may already have overwritten the back
                    // buffer. Drop its history unless this draw is accepted.
                    let slot = slot::Slot::new(dst, w, h, stride)?;
                    let start = Instant::now();
                    damage = slot.resolve(
                        frame,
                        encoding,
                        screen.head.current_transform(),
                        screen.damage.take(),
                    )?;
                    copy = Some(start.elapsed());
                    Ok(screen.frame_refresh(state))
                })?;
        if accepted {
            let at = super::render::clock::now();
            screen.damage = damage;
            screen.pending_cost = Some((frame.target.frame, FrameCost::measured(frame, copy)));
            return Ok(Submission::Accepted(at));
        }
        screen.signal = self.display.signal(id)?;
        if screen.signal.target != encoding || screen.parked() {
            return Ok(Submission::Repaint(screen.destination()?));
        }
        Ok(Submission::Busy)
    }

    fn apply_config(&mut self, state: &State) -> io::Result<()> {
        if self.seat == Activation::Ready
            && !state.grabbed()
            && let Some(input) = &mut self.input
            && let Some(config) = self.pending_config.take()
        {
            input.reload(config).map_err(io::Error::other)?;
        }
        Ok(())
    }

    fn enable(&mut self) -> io::Result<()> {
        if let Some(input) = &mut self.input {
            if let Some(config) = self.pending_config.take() {
                input.reload(config).map_err(io::Error::other)?;
            }
            input.resume()?;
        } else {
            let devices = self.display.devices();
            let opener = devices.clone();
            let closer = devices.clone();
            self.input = Some(Input::new(
                devices.name(),
                move |path, flags| opener.open(path, flags),
                move |fd| closer.close(fd),
                self.pending_config.take().expect("initial native profile"),
            )?);
        }
        self.seat = Activation::Ready;
        Ok(())
    }

    // A page flip can lose DRM master before libseat notifies us. Retire
    // every output before the next input batch or capture delivery. Only
    // Event::Disabled releases the seat acknowledgement.
    pub(super) fn suspend_if_revoked(&mut self, state: &mut State, gpu: Option<&mut Pipeline>) {
        if self.seat != Activation::Disabled && self.display.disable_deadline().is_some() {
            self.suspend(state, gpu);
            state.sync_seat();
        }
    }

    pub(super) fn suspend(&mut self, state: &mut State, mut gpu: Option<&mut Pipeline>) {
        state.stop_sharing();
        if let Some(input) = &mut self.input {
            input.suspend(|event| state.native_event(event));
        }
        state.touch_capability(false);
        state.pointer_device(false);
        self.seat = Activation::Disabled;
        while let Some(screen) = self.screens.last() {
            self.remove(state, gpu.as_deref_mut(), screen.mode.id);
        }
        state.lock_outputs();
    }

    fn add(
        &mut self,
        state: &mut State,
        gpu: &mut Option<Box<Pipeline>>,
        mode: yambaru_kms::Output,
    ) -> io::Result<()> {
        self.connect_renderer(state, gpu, &mode)?;
        let config = state
            .graphics
            .outputs
            .get(&mode.connector)
            .cloned()
            .unwrap_or_default();
        let renderer_pq = gpu.is_some() && state.buffers.renderer().supports_hdr();
        let signal =
            self.display
                .configure_signal(mode.id, config.mode, config.white_nits, renderer_pq)?;
        let timing = Mode {
            size: (mode.width, mode.height).into(),
            refresh: i32::try_from(mode.refresh_mhz).map_err(io::Error::other)?,
        };
        let id = mode.id.get() as usize;
        let head = state.map_scanout(id, &mode.driver, &mode.connector, timing, &config)?;
        let mirror = config.mirror_of.map(|source| {
            state.add_mirror(id, head.clone(), source, config.mirror_private_apps);
            Box::default()
        });
        let mut screen = Screen {
            mode,
            head,
            canvas: None,
            signal,
            white_nits: config.white_nits,
            pending_signal: None,
            temperature: config.temperature,
            vrr_mode: config.vrr,
            direct_scanout: config.direct_scanout,
            allow_tearing: config.allow_tearing,
            direct_reason: Some(DirectReason::NoBuffer),
            vrr_request: Some(false),
            filter: if gpu.is_none() {
                temperature::Filter::new(config.temperature, config.calibration.as_ref())
            } else {
                None
            },
            receipt: Receipt::Absent,
            pending_cost: None,
            pool: scanout::Pool::default(),
            mirror,
            damage: None,
            dirty: true,
        };
        if screen.mirror.is_none() {
            if let Some(gpu) = gpu {
                gpu.add(id, screen.head.clone())?;
                gpu.retarget(state, id, screen.destination()?);
            } else {
                screen.retry_software(state);
            }
        }
        self.screens.push(screen);
        state.dirty = true;
        Ok(())
    }

    fn remove(&mut self, state: &mut State, gpu: Option<&mut Pipeline>, id: OutputId) {
        let Some(index) = self.screens.iter().position(|s| s.mode.id == id) else {
            return;
        };
        let removed = self.screens.remove(index);
        reset_fps(&removed.head);
        let head = id.get() as usize;
        if let Some(gpu) = gpu {
            if removed.mirror.is_some() {
                gpu.cancel_mirror(head);
            } else {
                gpu.remove(head);
            }
            if self.screens.is_empty() {
                self.route.disconnected(state);
            }
        }
        if removed.mirror.is_some() {
            state.remove_mirror(head);
            return;
        }
        if !state.mirrors.is_empty() {
            state.clear_mirror_paint(Some(head));
        }
        if self.screens.iter().any(Screen::ready_for_input) {
            state.remove_output(head);
            return;
        }
        // A hot-unplug revokes focus, not the seat. Keep draining libinput
        // and reporting live devices even if this was the last output.
        if self.seat == Activation::Ready
            && let Some(input) = &mut self.input
        {
            input.cancel(|event| state.native_event(event));
        }
        state.retire_scanout(head);
    }
}

impl State {
    pub(super) fn map_scanout(
        &mut self,
        id: usize,
        driver: &str,
        connector: &str,
        timing: Mode,
        config: &OutputConfig,
    ) -> io::Result<Output> {
        let output = Output::new(
            connector.to_owned(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: driver.to_owned(),
                model: connector.to_owned(),
            },
        );
        if config.mirror_of.is_some() {
            // Retain timing for the physical controller and lock fence, but
            // publish no Wayland global, layer target or input coordinates.
            output.change_current_state(Some(timing), Some(config.rotation.0), None, None);
            output.set_preferred(timing);
            return Ok(output);
        }
        // Match Space::output_geometry, including the partial last logical
        // column. Reuse gaps on unplug without moving any surviving output.
        let scale = f64::from(config.scale.units()) / 120.;
        let transform = config.rotation.0;
        let width = transform
            .transform_size(timing.size)
            .to_f64()
            .to_logical(scale)
            .to_i32_ceil::<i32>()
            .w;
        let mut x = 0_i32;
        loop {
            let end = x.checked_add(width).ok_or(io::ErrorKind::InvalidInput)?;
            let Some(bounds) = self
                .space
                .outputs()
                .filter_map(|head| self.space.output_geometry(head))
                .find(|bounds| bounds.loc.x < end && bounds.loc.x + bounds.size.w > x)
            else {
                break;
            };
            x = bounds.loc.x + bounds.size.w;
        }
        let head = self.map_output(id, output, (x, 0).into(), scale, timing, transform);
        if self.workspaces.is_some() {
            self.connect_workspace(id, &head, connector)?;
        }
        Ok(head)
    }
}

pub(super) enum Submission {
    Accepted(Duration),
    Busy,
    Repaint(Option<Destination>),
}

impl Screen {
    fn retry_software(&mut self, state: &mut State) {
        self.dirty = !self.parked();
        if !self.dirty {
            state.park_workspace(self.mode.id.get() as usize);
        }
    }

    fn ready(&self) -> bool {
        self.receipt.frame().is_some() && self.settled()
    }

    fn ready_for_input(&self) -> bool {
        self.mirror.is_none() && self.ready()
    }

    fn vrr_eligible(&self, state: &State) -> bool {
        self.ready()
            && !state.locked()
            && match self.vrr_mode {
                VrrMode::Off => false,
                VrrMode::Always => true,
                VrrMode::Fullscreen => state.fullscreen_presented(self.mode.id.get() as usize),
            }
    }

    // A deferred upload, a configure or the composition itself may have
    // withdrawn the fullscreen tree after the policy pass. Only the real
    // scene and its still-live owner can let an enable reach this CRTC.
    fn frame_refresh(&self, state: &State) -> FrameRefresh {
        if self.vrr_request == Some(true) && self.vrr_eligible(state) {
            FrameRefresh::Requested
        } else {
            FrameRefresh::Fixed
        }
    }

    fn idle(&self, state: &State) -> bool {
        if let Some(mirror) = &self.mirror {
            return !self.parked() && mirror.idle();
        }
        !self.parked()
            && state
                .heads
                .iter()
                .any(|head| head.id == self.mode.id.get() as usize && head.queued.key.is_none())
    }

    fn parked(&self) -> bool {
        self.signal.failure == Some(SignalFailure::Restore)
    }

    fn destination(&self) -> io::Result<Option<Destination>> {
        if self.parked() {
            // Failed rollback: stop sending pixels until the next generation.
            return Ok(None);
        }
        match self.signal.target {
            Encoding::Sdr => Destination::sdr(self.white_nits),
            Encoding::Pq => Destination::hdr10(
                self.white_nits,
                self.signal
                    .peak_nits
                    .ok_or_else(|| io::Error::other("missing PQ peak"))?,
            ),
        }
        .map(|target| Some(target.with_temperature(self.temperature)))
        .map_err(io::Error::other)
    }
}
