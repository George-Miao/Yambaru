//! A private registry, not another client of the desktop. The only seat
//! capability is a copy of the approved keymap. No physical key, modifier,
//! pointer, output, selection or timing events are forwarded to the helper.

use std::cell::Cell;
use std::collections::VecDeque;
use std::ffi::CString;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use compio::runtime::fd::PollFd;
use rustix::event::{PollFlags, Timespec, poll};
use rustix::fs::{SealFlags, fcntl_get_seals, fstat};
use smithay::backend::input::Axis;
use smithay::reexports::wayland_protocols_misc::zwp_virtual_keyboard_v1::server::{
    zwp_virtual_keyboard_manager_v1 as keys, zwp_virtual_keyboard_v1 as keyboard,
};
use smithay::reexports::wayland_protocols_wlr::virtual_pointer::v1::server::{
    zwlr_virtual_pointer_manager_v1 as pointers, zwlr_virtual_pointer_v1 as pointer,
};
use smithay::utils::SealedFile;
use wayland_server::protocol::wl_keyboard::{self, KeymapFormat, WlKeyboard};
use wayland_server::protocol::wl_pointer::{
    Axis as Direction, AxisSource as ScrollSource, WlPointer,
};
use wayland_server::protocol::wl_seat::{self, WlSeat};
use wayland_server::protocol::wl_touch::WlTouch;
use wayland_server::{
    Client, DataInit, Dispatch, Display, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
};

use self::keyboard::ZwpVirtualKeyboardV1 as Keyboard;
use self::keys::ZwpVirtualKeyboardManagerV1 as Keyboards;
use self::pointer::ZwlrVirtualPointerV1 as Pointer;
use self::pointers::ZwlrVirtualPointerManagerV1 as Pointers;

const BATCH: usize = 32;
const PER_SECOND: usize = 240;
// A registry has no destructor. Limit even clients that only ask for
// globals, without binding any of the device interfaces.
const SEAT_OFFERS: usize = 8;

pub(super) enum Input {
    Key { code: u32, pressed: bool },
    Motion(f64, f64),
    Wheel { axis: Axis, value: f64, steps: i32 },
}

pub(super) struct Link {
    display: Display<Devices>,
    client: Client,
    offers: Arc<AtomicUsize>,
    ready: PollFd<OwnedFd>,
    process: PollFd<OwnedFd>,
    peer: OwnedFd,
    failed: Cell<bool>,
    devices: Devices,
}

impl Link {
    pub(super) fn new(stream: UnixStream, process: OwnedFd, keymap: &str) -> io::Result<Self> {
        let display = Display::new().map_err(io::Error::other)?;
        let mut handle = display.handle();
        let offers = Arc::new(AtomicUsize::new(0));
        handle.create_global::<Devices, WlSeat, _>(7, offers.clone());
        handle.create_global::<Devices, Keyboards, _>(1, ());
        handle.create_global::<Devices, Pointers, _>(1, ());
        let keymap = SealedFile::with_content(c"seat-keymap", &CString::new(keymap)?)?;
        let ready = PollFd::new(display.as_fd().try_clone_to_owned()?)?;
        let process = PollFd::new(process)?;
        let peer = stream.as_fd().try_clone_to_owned()?;
        let client = handle.insert_client(stream, Arc::new(()))?;
        Ok(Self {
            display,
            client,
            offers,
            ready,
            peer,
            process,
            failed: Cell::new(false),
            devices: Devices {
                keymap,
                seat: false,
                reader: false,
                keyboards: false,
                pointers: false,
                keyboard: false,
                pointer: false,
                mapped: false,
                failed: false,
                frame: None,
                inputs: VecDeque::new(),
                since: Instant::now(),
                budget: PER_SECOND,
            },
        })
    }

    pub(super) fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        // A dead child or a poll failure retires just this grant. Do not
        // turn a helper failure into a desktop shutdown.
        if self.process.poll_read_ready(cx).is_ready() {
            self.failed.set(true);
            return Poll::Ready(Ok(()));
        }
        match self.ready.poll_read_ready(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(result) => {
                if result.is_err() {
                    self.failed.set(true);
                }
                Poll::Ready(Ok(()))
            }
        }
    }

    pub(super) fn live(&self) -> bool {
        // EOF alone is insufficient: another process may still have a
        // duplicate of the socket after the approved child exits.
        let mut watch = [
            rustix::event::PollFd::new(&self.process, PollFlags::IN),
            rustix::event::PollFd::new(&self.peer, PollFlags::RDHUP),
        ];
        !self.failed.get()
            && !self.devices.failed
            && self.offers.load(Ordering::Relaxed) <= SEAT_OFFERS
            && matches!(poll(&mut watch, Some(&Timespec::default())), Ok(0))
            && self
                .display
                .handle()
                .backend_handle()
                .get_client_data(self.client.id())
                .is_ok()
    }

    pub(super) fn dispatch(&mut self) -> bool {
        if self.devices.since.elapsed() >= Duration::from_secs(1) {
            self.devices.since = Instant::now();
            self.devices.budget = PER_SECOND;
        }
        self.display.dispatch_clients(&mut self.devices).is_ok()
            && self.display.flush_clients().is_ok()
            && self.live()
    }

    pub(super) fn next(&mut self) -> Option<Input> {
        self.devices.inputs.pop_front()
    }
}

// Parsing cannot access the desktop. Only a complete, bounded batch from
// the same live helper reaches the per-event authorization check.
struct Devices {
    keymap: SealedFile,
    seat: bool,
    reader: bool,
    keyboards: bool,
    pointers: bool,
    keyboard: bool,
    pointer: bool,
    mapped: bool,
    failed: bool,
    frame: Option<Input>,
    inputs: VecDeque<Input>,
    since: Instant,
    budget: usize,
}

impl Devices {
    fn debit(&mut self) -> bool {
        if self.failed || self.budget == 0 {
            self.failed = true;
            return false;
        }
        self.budget -= 1;
        true
    }

    fn push(&mut self, input: Input) {
        if self.inputs.len() == BATCH {
            self.failed = true;
        } else {
            self.inputs.push_back(input);
        }
    }

    // Return the exact sealed file supplied on this connection. Never map,
    // parse, or replace the seat layout with a helper-supplied descriptor.
    fn same_map(&self, fd: &OwnedFd, size: u32) -> bool {
        let expected = SealFlags::SEAL | SealFlags::GROW | SealFlags::SHRINK | SealFlags::WRITE;
        if size as usize != self.keymap.size()
            || !fcntl_get_seals(fd).is_ok_and(|flags| flags.contains(expected))
        {
            return false;
        }
        let (Ok(a), Ok(b)) = (fstat(fd), fstat(&self.keymap)) else {
            return false;
        };
        a.st_dev == b.st_dev && a.st_ino == b.st_ino
    }
}

impl GlobalDispatch<WlSeat, Arc<AtomicUsize>> for Devices {
    // Libwayland handles get_registry itself. Its global filter runs for
    // every registry (and on bind), including objects outside Rust's map.
    // This display has one client and never changes its globals.
    fn can_view(_: Client, offers: &Arc<AtomicUsize>) -> bool {
        offers.fetch_add(1, Ordering::Relaxed) < SEAT_OFFERS
    }

    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        id: New<WlSeat>,
        _: &Arc<AtomicUsize>,
        init: &mut DataInit<'_, Self>,
    ) {
        if state.seat {
            state.failed = true;
            init.post_error(id, 0u32, "seat already bound");
            return;
        }
        state.seat = true;
        let seat = init.init(id, ());
        seat.capabilities(wl_seat::Capability::Keyboard);
        if seat.version() >= 2 {
            seat.name("navigation".into());
        }
    }
}

impl Dispatch<WlSeat, ()> for Devices {
    fn request(
        state: &mut Self,
        _: &Client,
        seat: &WlSeat,
        request: wl_seat::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_seat::Request::GetKeyboard { id } => {
                let reader: WlKeyboard = init.init(id, ());
                if state.reader {
                    state.failed = true;
                    return;
                }
                state.reader = true;
                reader.keymap(
                    KeymapFormat::XkbV1,
                    state.keymap.as_fd(),
                    state.keymap.size() as u32,
                );
                if reader.version() >= 4 {
                    reader.repeat_info(0, 0);
                }
            }
            wl_seat::Request::Release => {}
            wl_seat::Request::GetPointer { id } => {
                init.init(id, ());
                seat.post_error(wl_seat::Error::MissingCapability, "no desktop pointer");
                state.failed = true;
            }
            wl_seat::Request::GetTouch { id } => {
                init.init(id, ());
                seat.post_error(wl_seat::Error::MissingCapability, "no desktop touch");
                state.failed = true;
            }
            _ => state.failed = true,
        }
    }
}

impl Dispatch<WlKeyboard, ()> for Devices {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &WlKeyboard,
        _: wl_keyboard::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

// Even requests rejected for a missing capability carry a mandatory new
// object ID. The backend requires it to be initialized before disconnect.
impl Dispatch<WlPointer, ()> for Devices {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &WlPointer,
        _: <WlPointer as Resource>::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<WlTouch, ()> for Devices {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &WlTouch,
        _: <WlTouch as Resource>::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

impl GlobalDispatch<Keyboards, ()> for Devices {
    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        id: New<Keyboards>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        if state.keyboards {
            state.failed = true;
            init.post_error(id, 0u32, "manager already bound");
            return;
        }
        state.keyboards = true;
        init.init(id, ());
    }
}

impl Dispatch<Keyboards, ()> for Devices {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &Keyboards,
        request: keys::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let keys::Request::CreateVirtualKeyboard { id, .. } = request {
            init.init(id, ());
            if state.keyboard {
                state.failed = true;
            }
            state.keyboard = true;
        }
    }
}

impl Dispatch<Keyboard, ()> for Devices {
    fn request(
        state: &mut Self,
        _: &Client,
        device: &Keyboard,
        request: keyboard::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if !state.debit() {
            return;
        }
        match request {
            keyboard::Request::Keymap { format, fd, size }
                if !state.mapped
                    && format == KeymapFormat::XkbV1 as u32
                    && state.same_map(&fd, size) =>
            {
                state.mapped = true
            }
            keyboard::Request::Key { .. } | keyboard::Request::Modifiers { .. }
                if !state.mapped =>
            {
                device.post_error(keyboard::Error::NoKeymap, "return the seat keymap first");
                state.failed = true;
            }
            keyboard::Request::Key {
                key,
                state: value @ 0..=1,
                ..
            } => state.push(Input::Key {
                code: key,
                pressed: value == 1,
            }),
            keyboard::Request::Modifiers {
                mods_depressed: 0,
                mods_latched: 0,
                mods_locked: 0,
                group: 0,
            } => {}
            _ => state.failed = true,
        }
    }
}

impl GlobalDispatch<Pointers, ()> for Devices {
    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        id: New<Pointers>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        if state.pointers {
            state.failed = true;
            init.post_error(id, 0u32, "manager already bound");
            return;
        }
        state.pointers = true;
        init.init(id, ());
    }
}

impl Dispatch<Pointers, ()> for Devices {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &Pointers,
        request: pointers::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let pointers::Request::CreateVirtualPointer { id, .. } = request {
            init.init(id, ());
            if state.pointer {
                state.failed = true;
            }
            state.pointer = true;
        }
    }
}

impl Dispatch<Pointer, ()> for Devices {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &Pointer,
        request: pointer::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if !state.debit() {
            return;
        }
        use self::pointer::Request::{Axis, AxisDiscrete, AxisSource, Frame, Motion};
        let event = match request {
            Frame => {
                if let Some(input) = state.frame.take() {
                    state.push(input);
                }
                return;
            }
            AxisSource {
                axis_source: WEnum::Value(ScrollSource::Wheel),
            } => return,
            Motion { dx, dy, .. } if dx.abs() <= 64. && dy.abs() <= 64. => {
                Some(Input::Motion(dx, dy))
            }
            Axis { axis, value, .. } => wheel(axis, value, 0),
            AxisDiscrete {
                axis,
                value,
                discrete,
                ..
            } if (1..=4).contains(&discrete.unsigned_abs()) && (value > 0.) == (discrete > 0) => {
                wheel(axis, value, discrete)
            }
            _ => None,
        };
        // One motion or one wheel axis per frame. Never partially commit
        // a frame containing an invalid target, button or touch sequence.
        if state.frame.is_some() || event.is_none() {
            state.failed = true;
        }
        state.frame = event;
    }
}

fn wheel(direction: WEnum<Direction>, value: f64, steps: i32) -> Option<Input> {
    let axis = match direction {
        WEnum::Value(Direction::VerticalScroll) => Axis::Vertical,
        WEnum::Value(Direction::HorizontalScroll) => Axis::Horizontal,
        _ => return None,
    };
    (value != 0. && value.abs() <= 120.).then_some(Input::Wheel { axis, value, steps })
}
