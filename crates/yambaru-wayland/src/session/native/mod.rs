//! The seat and scanout share one owner. Dispatch every source each turn:
//! libinput can have queued work even after its descriptor stops being readable.

use std::io;
use std::task::{Context, Poll};

use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::output::{Mode, Output, PhysicalProperties, Subpixel};
use smithay::wayland::pointer_gestures::PointerGesturesState;
use yambaru_kms::{Display, Event};

use super::{Session, State, server};
use crate::native::{Config, Input, Pad, Stats};

mod input;
mod present;

#[cfg(test)]
mod tests;

const HEAD: usize = 0;
const SCALE: f64 = 1.0;

/// A borrowed observation of the single native SDR output.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NativeOutput<'a> {
    pub generation: u64,
    pub driver: &'a str,
    pub connector: &'a str,
    pub width: i32,
    pub height: i32,
    pub refresh_mhz: u32,
    pub scale: f64,

    /// Last confirmed flip in this generation, never a submitted frame.
    pub presented_frame: Option<u64>,
}

/// A point-in-time view of native devices and the shared Wayland seat.
pub struct NativeStatus<'a> {
    pub active: bool,
    pub output: Option<NativeOutput<'a>>,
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
    pub fn pads(&self) -> impl Iterator<Item = &Pad> {
        self.input.into_iter().flat_map(Input::pads)
    }
}

pub(super) struct Native {
    // Input closes its restricted descriptors through the still-live seat.
    input: Option<Input>,
    display: Display,
    seat: Activation,
    output: Option<Screen>,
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
    presented: Option<u64>,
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
            output: None,
            next_frame: 1,
            pending_config: Some(config),
        }));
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
            output: native.output.as_ref().map(|screen| NativeOutput {
                generation: screen.mode.id.get(),
                driver: &screen.mode.driver,
                connector: &screen.mode.connector,
                width: screen.mode.width,
                height: screen.mode.height,
                refresh_mhz: screen.mode.refresh_mhz,
                scale: SCALE,
                presented_frame: screen.presented,
            }),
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
            native.suspend(&mut self.state);
        }
    }
}

impl Native {
    pub(super) fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if let Poll::Ready(result) = self.display.poll_ready(cx) {
            return Poll::Ready(result);
        }
        if let Some(input) = &self.input {
            return input.poll_ready(cx);
        }
        Poll::Pending
    }

    pub(super) fn dispatch(
        &mut self,
        state: &mut State,
        renderer: &mut PixmanRenderer,
    ) -> io::Result<()> {
        for event in self.display.dispatch()? {
            match event {
                Event::Enabled => self.seat = Activation::Enabling,
                Event::Disabled => {
                    self.suspend(state);
                    self.display.acknowledge_disable()?;
                }
                Event::Added(mode) => self.add(state, mode)?,
                Event::Removed(id) => {
                    if self
                        .output
                        .as_ref()
                        .is_some_and(|screen| screen.mode.id == id)
                    {
                        self.remove(state);
                    }
                }
                Event::Flipped { id, frame } => {
                    if let Some(screen) = &mut self.output
                        && screen.mode.id == id
                        && state.flipped(id.get(), frame)
                    {
                        screen.presented = Some(frame);
                    }
                }
            }
        }
        let visible = self
            .output
            .as_ref()
            .is_some_and(|screen| screen.presented.is_some());
        // On startup with a connector, open input only when the first image
        // is visible. With no connectors the enabled seat still tracks pads.
        if self.seat == Activation::Enabling && (visible || self.output.is_none()) {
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
        self.apply_config(state)?;
        let Some(screen) = &self.output else {
            return Ok(());
        };
        if !state.dirty || state.queued.key.is_some() {
            return Ok(());
        }
        let id = screen.mode.id;
        let frame = self.next_frame;
        let result = self.display.present(id, frame, |bytes, w, h, stride| {
            state.draw_scanout(renderer, &screen.head, bytes, w, h, stride)
        });
        match state.submitted(id.get(), frame, result) {
            Ok(true) => self.next_frame += 1,
            Ok(false) => (),
            Err(error) if error.kind() == io::ErrorKind::NotFound => self.remove(state),
            Err(error) => return Err(error),
        }
        Ok(())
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

    fn suspend(&mut self, state: &mut State) {
        if let Some(input) = &mut self.input {
            input.suspend(|event| state.native_event(event));
        }
        self.seat = Activation::Disabled;
        self.remove(state);
    }

    fn add(&mut self, state: &mut State, mode: yambaru_kms::Output) -> io::Result<()> {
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
        let head = state.map_output(HEAD, output, (0, 0).into(), SCALE, timing);
        self.output = Some(Screen {
            mode,
            head,
            presented: None,
        });
        state.dirty = true;
        Ok(())
    }

    fn remove(&mut self, state: &mut State) {
        if self.output.take().is_none() {
            return;
        }
        // A hot-unplug revokes focus, not the seat. Keep draining libinput
        // and reporting live devices even if this was the last output.
        if self.seat == Activation::Ready
            && let Some(input) = &mut self.input
        {
            input.cancel(|event| state.native_event(event));
        }
        state.retire_scanout();
    }
}
