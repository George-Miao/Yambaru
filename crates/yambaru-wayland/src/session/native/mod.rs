//! The seat and scanout share one owner. Dispatch every source each turn:
//! libinput can have queued work even after its descriptor stops being readable.

use std::io;
use std::rc::Rc;
use std::task::{Context, Poll};

use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
use smithay::wayland::pointer_gestures::PointerGesturesState;
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind;
use yambaru_color::Target as Destination;
use yambaru_kms::{Display, Encoding, Event, OutputId, SignalFailure, SignalState};
use yambaru_render::{DrmNode, Frame, Renderer};

use super::{Session, State, gpu::Pipeline, presentation::Stamp, server};
use crate::native::{Config, Input, Pad, Stats};

mod input;
mod present;

#[cfg(test)]
mod tests;

const SCALE: f64 = 1.0;

/// A borrowed observation of one connected native output.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NativeOutput<'a> {
    pub generation: u64,
    pub driver: &'a str,
    pub connector: &'a str,
    pub width: i32,
    pub height: i32,
    pub refresh_mhz: u32,
    pub scale: f64,
    pub signal: SignalState,
    pub white_nits: u16,

    /// Last confirmed flip in this generation, never a submitted frame.
    pub presented_frame: Option<u64>,
}

/// A point-in-time view of native devices and the shared Wayland seat.
pub struct NativeStatus<'a> {
    pub active: bool,
    screens: &'a [Screen],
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
    /// In connection order. The first connected head is primary.
    pub fn outputs(&self) -> impl Iterator<Item = NativeOutput<'_>> {
        self.screens.iter().map(|screen| NativeOutput {
            generation: screen.mode.id.get(),
            driver: &screen.mode.driver,
            connector: &screen.mode.connector,
            width: screen.mode.width,
            height: screen.mode.height,
            refresh_mhz: screen.mode.refresh_mhz,
            scale: SCALE,
            presented_frame: screen.presented,
            signal: screen.signal,
            white_nits: screen.white_nits,
        })
    }

    pub fn pads(&self) -> impl Iterator<Item = &Pad> {
        self.input.into_iter().flat_map(Input::pads)
    }
}

pub(super) struct Native {
    // Input closes its restricted descriptors through the still-live seat.
    input: Option<Input>,
    display: Display,
    seat: Activation,
    screens: Vec<Screen>,
    software: bool,
    started: bool,
    #[cfg(feature = "test-input")]
    vkms_fixture: bool,
    next_frame: u64,
    pending_config: Option<Config>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Activation {
    Disabled,
    Enabling,
    Ready,
}

struct Screen {
    mode: yambaru_kms::Output,
    head: Output,
    signal: SignalState,
    white_nits: u16,
    presented: Option<u64>,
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
            seat: Activation::Disabled,
            screens: Vec::new(),
            software: false,
            started: false,
            #[cfg(feature = "test-input")]
            vkms_fixture: false,
            next_frame: 1,
            pending_config: Some(config),
        }));
        Ok(session)
    }

    /// Exercise the native display controller with a pinned software GPU in
    /// an isolated VKMS guest. No render node or timeline capability is used.
    #[cfg(feature = "test-input")]
    pub fn bind_vkms(
        socket: &str,
        config: Config,
        renderer: Renderer,
        binding: impl FnMut() + 'static,
    ) -> io::Result<Self> {
        let icd = std::env::var("VK_DRIVER_FILES").map_err(io::Error::other)?;
        if std::env::var("YAMBARU_RENDER_KVM").as_deref() != Ok("1")
            || std::env::var("YAMBARU_RENDER_VKMS").as_deref() != Ok("1")
            || std::env::var("YAMBARU_LAVAPIPE").as_ref() != Ok(&icd)
            || icd.contains(':')
            || !icd.contains("lvp_icd")
            || !renderer.device_name().contains("llvmpipe")
        {
            return Err(io::Error::other("VKMS fixture requires isolated Lavapipe"));
        }
        let mut session = Self::bind_native(socket, Some("vkms"), config, binding)?;
        session.gpu = Some(Pipeline::new(&mut session.state, renderer, None)?);
        session.native.as_mut().unwrap().vkms_fixture = true;
        Ok(session)
    }

    /// Replace the requested pad profiles. The newest valid request wins if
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
        let pointer = state.pointer.current_location();
        let input = native.input.as_ref();
        Some(NativeStatus {
            active: native.seat != Activation::Disabled,
            screens: &native.screens,
            pointer: [pointer.x, pointer.y],
            focus: state.focus_id(),
            buttons_down: input.map_or(0, Input::buttons_down),
            keys_down: input.map_or(0, Input::keys_down),
            grabbed: state.grabbed(),
            drag: state.dragging(),
            stats: input.map(Input::stats).unwrap_or_default(),
            input,
        })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(native) = &mut self.native {
            native.suspend(&mut self.state, self.gpu.as_deref_mut());
        }
    }
}

impl Native {
    pub(super) fn export_source(&self, connector: &str) -> io::Result<u64> {
        let screen = self
            .screens
            .iter()
            .find(|s| s.mode.connector == connector && !s.parked())
            .ok_or(io::ErrorKind::NotFound)?;
        if self.seat != Activation::Ready
            || screen.presented.is_none()
            || screen.signal.presented.is_none()
        {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        Ok(screen.mode.id.get())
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
        self.started = true;
        let mut topology = false;
        for event in self.display.dispatch()? {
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
                Event::Discarded { id, frame } => {
                    let Some(screen) = self.screens.iter_mut().find(|s| s.mode.id == id) else {
                        continue;
                    };
                    let discarded = match gpu {
                        Some(pipeline) => pipeline.discarded(state, id.get(), frame),
                        None => state.discard_scanout(id.get(), frame),
                    };
                    if discarded {
                        screen.signal = self.display.signal(id)?;
                        if let Some(pipeline) = gpu.as_mut() {
                            pipeline.retarget(state, id.get() as usize, screen.destination()?);
                        } else {
                            screen.dirty = !screen.parked();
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
                    let confirmed = match gpu {
                        Some(gpu) => gpu.flipped(
                            state,
                            id.get(),
                            frame,
                            Stamp {
                                time: stamp.time,
                                sequence: stamp.sequence,
                                flags,
                            },
                        ),
                        None => state.flipped(id.get(), frame, stamp.time.as_millis() as u32),
                    };
                    if confirmed {
                        screen.presented = Some(frame);
                        screen.signal = self.display.signal(id)?;
                        if let Some(pipeline) = gpu.as_mut() {
                            pipeline.retarget(state, id.get() as usize, screen.destination()?);
                        }
                    }
                }
            }
        }
        // A VT transition retires all heads together. Do not push every
        // window onto a transient survivor while the batch is still changing.
        if topology {
            state.rehome_scanouts();
        }
        let visible = self.screens.iter().any(|screen| screen.presented.is_some());
        // A seat with no connector still owns input and tracks device changes.
        if self.seat == Activation::Enabling && (visible || self.screens.iter().all(Screen::parked))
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
        }
        if let Some(input) = &mut self.input {
            input.dispatch(|event| state.native_event(event))?;
        }
        self.apply_config(state)
    }

    pub(super) fn paint(
        &mut self,
        state: &mut State,
        renderer: &mut PixmanRenderer,
    ) -> io::Result<()> {
        if std::mem::take(&mut state.dirty) {
            state.refresh();
            for screen in &mut self.screens {
                screen.dirty = true;
            }
        }
        for screen in &mut self.screens {
            let id = screen.mode.id;
            let index = id.get() as usize;
            if screen.parked() || !screen.dirty || state.head(index).queued.key.is_some() {
                continue;
            }
            let frame = self.next_frame;
            let result = self.display.present(id, frame, |bytes, w, h, stride| {
                state.draw_scanout(renderer, &screen.head, bytes, w, h, stride)
            });
            if state.submitted(index, id.get(), frame, result)? {
                screen.dirty = false;
                self.next_frame += 1;
            } else {
                screen.signal = self.display.signal(id)?;
            }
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

    pub(super) fn present(&mut self, frame: &Frame) -> io::Result<Submission> {
        let screen = self
            .screens
            .iter_mut()
            .find(|s| s.mode.id.get() == frame.target.output)
            .ok_or(io::ErrorKind::NotFound)?;
        let id = screen.mode.id;
        let encoding = screen.signal.target;
        let accepted = self.display.present_encoded(
            id,
            frame.target.frame,
            encoding,
            |dst, w, h, stride| {
                if frame.size() != [w as u32, h as u32] {
                    return Err(io::Error::other("frame and scanout have different sizes"));
                }
                let stride = u32::try_from(stride).map_err(io::Error::other)?;
                let copied = match encoding {
                    Encoding::Sdr => frame.copy_xrgb8888(dst, stride),
                    Encoding::Pq => frame.copy_xrgb2101010(dst, stride),
                };
                if !copied.map_err(io::Error::other)? {
                    return Err(io::Error::other("incomplete frame at scanout"));
                }
                Ok(())
            },
        )?;
        if accepted {
            return Ok(Submission::Accepted);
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

    pub(super) fn suspend(&mut self, state: &mut State, mut gpu: Option<&mut Pipeline>) {
        if let Some(input) = &mut self.input {
            input.suspend(|event| state.native_event(event));
        }
        self.seat = Activation::Disabled;
        while let Some(screen) = self.screens.last() {
            self.remove(state, gpu.as_deref_mut(), screen.mode.id);
        }
    }

    fn add(
        &mut self,
        state: &mut State,
        gpu: &mut Option<Box<Pipeline>>,
        mode: yambaru_kms::Output,
    ) -> io::Result<()> {
        let (major, minor) = mode.primary;
        let node = DrmNode { major, minor };
        #[cfg(feature = "test-input")]
        let software_fixture = self.vkms_fixture && mode.driver == "vkms";
        #[cfg(not(feature = "test-input"))]
        let software_fixture = false;
        if gpu.is_some() && !software_fixture {
            // UUIDs as well as device numbers must match after a reprobe.
            // Never migrate live client resources to a different device.
            if !state
                .buffers
                .renderer()
                .matches_node(node)
                .map_err(io::Error::other)?
            {
                return Err(io::Error::other(
                    "DRM device changed; restart the graphics session",
                ));
            }
            if self.screens.is_empty() {
                let device = self.display.open_render(mode.id)?.map(Rc::new);
                state.buffers.set_device(&state.display, device);
            }
        } else if gpu.is_none() && !self.software {
            // A zero-output session may already own Smithay SHM attachments.
            // Never mix buffer owners or change the backend underneath them.
            if !state.committed && mode.driver != "vkms" {
                match Renderer::new(Some(node)) {
                    Ok(renderer) => {
                        // Released client buffers will live on this renderer.
                        // A connector outage must not select a different card.
                        self.display.pin_primary(mode.id)?;
                        let device = self.display.open_render(mode.id)?.map(Rc::new);
                        *gpu = Some(Pipeline::new(state, renderer, device)?);
                    }
                    Err(error) => eprintln!(
                        "Vulkan unavailable for DRM {major}:{minor}: {error}; using Pixman"
                    ),
                }
            }
            self.software = gpu.is_none();
        }
        let config = state
            .graphics
            .outputs
            .get(&mode.connector)
            .copied()
            .unwrap_or_default();
        let renderer_pq = gpu.is_some() && state.buffers.renderer().supports_hdr();
        let signal =
            self.display
                .configure_signal(mode.id, config.mode, config.white_nits, renderer_pq)?;
        let output = Output::new(
            mode.connector.clone(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: mode.driver.clone(),
                model: mode.connector.clone(),
            },
        );
        let timing = Mode {
            size: (mode.width, mode.height).into(),
            refresh: i32::try_from(mode.refresh_mhz).map_err(io::Error::other)?,
        };
        let id = mode.id.get() as usize;
        // Reuse gaps left by departed heads without shifting any live output.
        let mut x = 0_i32;
        while let Some(screen) = self.screens.iter().find(|screen| {
            let left = screen.head.current_location().x;
            left < x.saturating_add(mode.width) && left + screen.mode.width > x
        }) {
            x = screen.head.current_location().x + screen.mode.width;
        }
        x.checked_add(mode.width)
            .ok_or(io::ErrorKind::InvalidInput)?;
        let head = state.map_output(id, output, (x, 0).into(), SCALE, timing);
        let screen = Screen {
            mode,
            head,
            signal,
            white_nits: config.white_nits,
            presented: None,
            dirty: true,
        };
        if let Some(gpu) = gpu {
            gpu.add(id, screen.head.clone())?;
            gpu.retarget(state, id, screen.destination()?);
        }
        self.screens.push(screen);
        state.dirty = true;
        Ok(())
    }

    fn remove(&mut self, state: &mut State, gpu: Option<&mut Pipeline>, id: OutputId) {
        let Some(index) = self.screens.iter().position(|s| s.mode.id == id) else {
            return;
        };
        self.screens.remove(index);
        let head = id.get() as usize;
        if let Some(gpu) = gpu {
            gpu.remove(head);
            if self.screens.is_empty() {
                state.buffers.set_device(&state.display, None);
            }
        }
        if self.screens.iter().any(|screen| screen.presented.is_some()) {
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

pub(super) enum Submission {
    Accepted,
    Busy,
    Repaint(Option<Destination>),
}

impl Screen {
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
        .map(Some)
        .map_err(io::Error::other)
    }
}
