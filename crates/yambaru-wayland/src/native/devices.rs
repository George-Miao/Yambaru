use std::cell::RefCell;
use std::ffi::OsString;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use input::LibinputInterface;
use rustix::ioctl::{Getter, Opcode, ioctl, opcode};

use super::seat::{Control, Event, Seat};
use super::{Tablet, TabletInfo, Tip, Touch};

pub(super) type Resolution = Result<u32, &'static str>;

const ABS_X: u8 = 0;
const ABS_MT_SLOT: u8 = 0x2f;
const ABS_MT_POSITION_X: u8 = 0x35;
const ABS_MT_POSITION_Y: u8 = 0x36;

fn multitouch(axes: u64) -> bool {
    // As in libevdev, an ABS_MT_SLOT advertised alongside ABS_RESERVED
    // isn't a real MT slot. Libinput uses ABS_X for these devices.
    let has = |code| axes & (1u64 << code) != 0;
    has(ABS_MT_POSITION_X) && has(ABS_MT_POSITION_Y) && !(has(ABS_MT_SLOT) && has(ABS_MT_SLOT - 1))
}

fn resolution(fd: &OwnedFd) -> Resolution {
    const AXES: Opcode = opcode::read::<u64>(b'E', 0x20 + 0x03); // EVIOCGBIT(EV_ABS)
    const X: Opcode = opcode::read::<libc::input_absinfo>(b'E', 0x40 + ABS_X);
    const MT_X: Opcode = opcode::read::<libc::input_absinfo>(b'E', 0x40 + ABS_MT_POSITION_X);
    // SAFETY: Linux evdev has 64 ABS codes. EVIOCGBIT(EV_ABS, 8) writes
    // their complete bitmap, and EVIOCGABS writes one input_absinfo.
    let axes =
        unsafe { ioctl(fd, Getter::<AXES, u64>::new()) }.map_err(|_| "EVIOCGBIT(EV_ABS) failed")?;
    let (axis, missing) = if multitouch(axes) {
        // SAFETY: As above. Never substitute ABS_X for an uncalibrated MT axis.
        let axis = unsafe { ioctl(fd, Getter::<MT_X, libc::input_absinfo>::new()) }
            .map_err(|_| "EVIOCGABS(ABS_MT_POSITION_X) failed")?;
        (axis, "ABS_MT_POSITION_X has no positive resolution")
    } else if axes & (1 << ABS_X) != 0 {
        // SAFETY: As above, for the single-touch axis.
        let axis = unsafe { ioctl(fd, Getter::<X, libc::input_absinfo>::new()) }
            .map_err(|_| "EVIOCGABS(ABS_X) failed")?;
        (axis, "ABS_X has no positive resolution")
    } else {
        return Err("no absolute X axis");
    };
    if axis.resolution > 0 {
        Ok(axis.resolution as u32)
    } else {
        Err(missing)
    }
}

struct Node {
    generation: u64,
    connection: Option<u64>,
    resolution: Resolution,
    name: OsString,
    fd: Option<RawFd>,
}

impl Node {
    // evdev can report a disconnect before libinput observes ENODEV.
    // This is evidence at command commit, not provenance of the kernel up.
    fn live(&self) -> bool {
        let Some(fd) = self.fd else { return false };
        let mut status = libc::pollfd {
            fd,
            events: 0,
            revents: 0,
        };
        // SAFETY: one writable pollfd. The single-threaded restricted
        // callbacks cannot close or replace this generation while Nodes
        // is borrowed. No read, ownership transfer or borrowed fd escapes.
        let result = unsafe { libc::poll(&mut status, 1, 0) };
        result >= 0 && status.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) == 0
    }
}

/// Restricted generations only. Does not own or prolong either descriptor.
#[derive(Clone, Copy, Debug)]
pub struct Release {
    terminal: u64,
    origin: u64,
}

#[derive(Clone, Copy)]
pub(super) enum Source<'a> {
    Other,
    Vt { target: u8, live: bool },
    Release(Release),
    Touch(Option<&'a str>),
    Tablet(TabletInfo<'a>),
}

/// Borrowed for one callback. Only an uncancelled logical up carries a
/// release; a later down can validate earlier releases before its own action.
#[derive(Clone, Copy)]
pub struct Sources<'a> {
    nodes: &'a Nodes,
    pub(super) source: Source<'a>,
}

impl<'a> Sources<'a> {
    pub(super) fn new(nodes: &'a Nodes) -> Self {
        Self {
            nodes,
            source: Source::Other,
        }
    }

    /// Exact connector for this touch source. Only an unassigned device may
    /// use the sole available output; a missing named connector stays missing.
    pub fn touch_output(self) -> Option<&'a str> {
        match self.source {
            Source::Touch(output) => output,
            _ => None,
        }
    }

    /// Only tablet events carry this mapping. Resolve it at proximity-in;
    /// changes to the applied profile must not retarget an active tool.
    pub fn tablet(self) -> Option<TabletInfo<'a>> {
        match self.source {
            Source::Tablet(info) => Some(info),
            _ => None,
        }
    }

    pub fn release(self) -> Option<Release> {
        match self.source {
            Source::Release(release) => Some(release),
            _ => None,
        }
    }

    pub fn live(self, release: Release) -> bool {
        self.nodes.live(release)
    }

    // A stale or denied chord is still reserved. Never reinterpret its F key
    // as a client press or a desktop shortcut.
    pub(crate) fn reserve_vt(self, switch: impl FnOnce(u8) -> io::Result<()>) -> bool {
        let Source::Vt { target, live } = self.source else {
            return false;
        };
        if live && let Err(error) = switch(target) {
            let _ = writeln!(io::stderr(), "Could not switch to VT {target}: {error}");
        }
        true
    }
}

/// A device can outlive its restricted descriptor, e.g. on lid close.
pub(super) struct Binding {
    pub id: u64,
    generation: Option<u64>,

    // One bit per admitted tool kind on this restricted open, not a serial.
    proximity: u8,
}

impl Binding {
    pub fn active(&self) -> bool {
        self.generation.is_some()
    }

    fn node<'a>(&self, nodes: &'a Nodes) -> Option<&'a Node> {
        let generation = self.generation?;
        nodes
            .records
            .iter()
            .find(|node| node.generation == generation)
    }

    pub fn closing(&self, nodes: &Nodes) -> bool {
        self.node(nodes).is_some_and(|node| node.fd.is_none())
    }

    pub fn sources<'a>(&self, nodes: &'a Nodes, seat: &Seat, event: &Event) -> Sources<'a> {
        let mut sources = Sources::new(nodes);
        let Event::Key {
            device,
            code,
            down,
            cancelled: false,
            ..
        } = event
        else {
            return sources;
        };
        if *down {
            sources.source = seat.key_source(*device, *code, nodes);
        } else if let Some(terminal) = self.generation {
            let origin = if *device == self.id {
                terminal
            } else {
                let Some(origin) = nodes.connected(*device) else {
                    return sources;
                };
                origin.generation
            };
            sources.source = Source::Release(Release { terminal, origin });
        }
        sources
    }

    pub fn retire(&self, nodes: &mut Nodes) {
        if let Some(node) = nodes
            .records
            .iter_mut()
            .find(|node| node.connection == Some(self.id))
        {
            node.connection = None;
        }
    }

    pub fn touch(&self, nodes: &Nodes, phase: Touch) -> Option<Event> {
        let node = self.node(nodes)?;
        // Unplug can queue a synthetic lift before DeviceRemoved. Check the
        // original descriptor at both edges, not on every motion sample.
        let phase = match phase {
            Touch::Down { .. } if !node.live() => return None,
            Touch::Up { .. } if !node.live() => Touch::Cancel,
            Touch::Motion { .. } | Touch::Frame if node.fd.is_none() => return None,
            _ => phase,
        };
        Some(Event::Touch {
            device: self.id,
            phase,
        })
    }

    pub fn tablet(&mut self, nodes: &Nodes, mut sample: Tablet) -> Option<Event> {
        let bit = 1 << sample.tool as u8;
        let near = self.proximity & bit != 0;
        if !near && sample.phase != Tip::In {
            return None;
        }
        // Even a hover can enter another client. Do not use queued axes or
        // synthetic lifts after unplug, including before close_restricted.
        let node = self.node(nodes)?;
        if !node.live() || node.connection != Some(self.id) || (near && sample.phase == Tip::In) {
            sample = sample.cancel();
        }
        match sample.phase {
            Tip::In => self.proximity |= bit,
            Tip::Out | Tip::Cancel if !near => return None,
            Tip::Out | Tip::Cancel => self.proximity &= !bit,
            _ => {}
        }
        Some(Event::Tablet {
            device: self.id,
            sample,
        })
    }

    pub fn control(
        &self,
        nodes: &RefCell<Nodes>,
        seat: &mut Seat,
        control: Control,
        down: bool,
        time_us: u64,
    ) -> Option<Event> {
        if down {
            return seat.control(self.id, control, true, time_us);
        }
        self.release(nodes, seat, control, time_us, false)
    }

    pub fn release(
        &self,
        nodes: &RefCell<Nodes>,
        seat: &mut Seat,
        control: Control,
        time_us: u64,
        reset: bool,
    ) -> Option<Event> {
        // A kernel reset can precede any evidence of descriptor loss. Revoke
        // the claim before the seat can pass it to another physical holder.
        // A restricted close still cancels undelivered ups of this generation
        // at their queue position, including on stock libinput.
        let nodes = nodes.borrow();
        let cancelled = reset
            || match control {
                // A synthetic up can precede close_restricted. A button
                // release, unlike a deferred key action, commits immediately.
                Control::Button(_) => !self.node(&nodes).is_some_and(Node::live),
                Control::Key(_) => self.closing(&nodes),
            };
        let mut event = seat.release(self.id, control, time_us, cancelled)?;
        // Only a terminal logical key-up can commit a release action.
        // A second keyboard can deliver it ahead of the origin's removal.
        if let Event::Key {
            device, cancelled, ..
        } = &mut event
            && !*cancelled
        {
            *cancelled =
                !self.active() || (*device != self.id && nodes.connected(*device).is_none());
        }
        Some(event)
    }

    pub fn reconcile(&mut self, nodes: &mut Nodes, name: &str) -> Option<Change> {
        let node = nodes
            .records
            .iter_mut()
            .find(|node| node.name == name && node.fd.is_some());
        let generation = node.as_ref().map(|node| node.generation);
        if generation == self.generation {
            return None;
        }
        self.generation = generation;
        self.proximity = 0;
        Some(match node {
            Some(node) => {
                node.connection = Some(self.id);
                Change::Resumed(node.resolution)
            }
            None => Change::Suspended,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Change {
    Suspended,
    Resumed(Resolution),
}

#[derive(Default)]
pub(super) struct Nodes {
    next: u64,
    records: Vec<Node>,
    pub changed: bool,
}

impl Nodes {
    fn connected(&self, id: u64) -> Option<&Node> {
        self.records
            .iter()
            .find(|node| node.connection == Some(id) && node.fd.is_some())
    }

    pub(super) fn device_live(&self, id: u64) -> bool {
        self.connected(id).is_some_and(Node::live)
    }

    // A restricted close or HUP can precede the queued DeviceRemoved.
    // Don't renew a trial on a source that cannot authorize the shortcut.
    pub(super) fn vt_keys(&self, keyboards: impl Iterator<Item = (u64, u16)>) -> u16 {
        keyboards.fold(0, |mask, (id, keys)| {
            if keys & !mask != 0 && self.device_live(id) {
                mask | keys
            } else {
                mask
            }
        })
    }

    pub fn live(&self, release: Release) -> bool {
        let live = |generation| {
            self.records
                .iter()
                .find(|node| node.generation == generation && node.connection.is_some())
                .is_some_and(Node::live)
        };
        live(release.terminal) && (release.origin == release.terminal || live(release.origin))
    }

    pub fn bind(&mut self, name: &str) -> Option<(Binding, Resolution)> {
        // DeviceAdded itself can be queued when a lid switch closes the fd.
        let node = self.records.iter_mut().rfind(|node| node.name == name)?;
        self.next += 1;
        node.connection = Some(self.next);
        Some((
            Binding {
                id: self.next,
                generation: Some(node.generation),
                proximity: 0,
            },
            node.resolution,
        ))
    }

    pub fn finish(&mut self) {
        self.records.retain(|node| node.fd.is_some());
        self.changed = false;
    }

    fn opened(&mut self, name: OsString, fd: RawFd, resolution: Resolution) {
        // A replacement context must not authorize its predecessor's work.
        static NEXT: AtomicU64 = AtomicU64::new(1);
        self.records.push(Node {
            generation: NEXT.fetch_add(1, Ordering::Relaxed),
            connection: None,
            resolution,
            name,
            fd: Some(fd),
        });
        self.changed = true;
    }

    fn closed(&mut self, fd: RawFd) {
        if let Some(node) = self.records.iter_mut().find(|node| node.fd == Some(fd)) {
            node.fd = None;
            self.changed = true;
        }
    }
}

pub(super) struct Restricted<Open, Close> {
    pub nodes: Rc<RefCell<Nodes>>,
    pub open: Open,
    pub close: Close,
}

impl<Open, Close> LibinputInterface for Restricted<Open, Close>
where
    Open: Fn(&Path, i32) -> io::Result<OwnedFd>,
    Close: Fn(OwnedFd) -> io::Result<()>,
{
    fn open_restricted(&mut self, path: &Path, flags: i32) -> Result<OwnedFd, i32> {
        let name = path.file_name().ok_or(libc::EINVAL)?;
        let fd = (self.open)(path, flags).map_err(|e| e.raw_os_error().unwrap_or(libc::EIO))?;
        self.nodes
            .borrow_mut()
            .opened(name.to_owned(), fd.as_raw_fd(), resolution(&fd));
        Ok(fd)
    }

    fn close_restricted(&mut self, fd: OwnedFd) {
        self.nodes.borrow_mut().closed(fd.as_raw_fd());
        // Libinput has no error return for close_restricted. The seat consumes
        // the descriptor even if its release notification fails.
        if let Err(error) = (self.close)(fd) {
            let _ = writeln!(io::stderr(), "libinput device release failed: {error}");
        }
    }
}

#[cfg(test)]
pub(crate) fn replay_keys(edges: &[(u32, bool)], mut emit: impl FnMut(Event, Sources<'_>)) {
    let (socket, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
    let mut nodes = RefCell::new(Nodes::default());
    nodes
        .get_mut()
        .opened("event1".into(), socket.as_raw_fd(), Err("keyboard"));
    let (keyboard, _) = nodes.get_mut().bind("event1").unwrap();
    let mut seat = Seat::default();
    for (i, &(code, down)) in edges.iter().enumerate() {
        let time = (i as u64 + 1) * 1_000;
        if let Some(event) = keyboard.control(&nodes, &mut seat, Control::Key(code), down, time) {
            emit(event, keyboard.sources(nodes.get_mut(), &seat, &event));
        }
    }
}

#[cfg(test)]
pub(crate) fn with_release<T>(
    test: impl FnOnce(Sources<'_>, std::os::unix::net::UnixStream) -> T,
) -> T {
    let (socket, peer) = std::os::unix::net::UnixStream::pair().unwrap();
    let mut nodes = RefCell::new(Nodes::default());
    nodes
        .get_mut()
        .opened("event1".into(), socket.as_raw_fd(), Err("keyboard"));
    let (keyboard, _) = nodes.get_mut().bind("event1").unwrap();
    let mut seat = Seat::default();
    let key = Control::Key(33);
    keyboard.control(&nodes, &mut seat, key, true, 1_000);
    let up = keyboard
        .control(&nodes, &mut seat, key, false, 2_000)
        .unwrap();
    test(keyboard.sources(nodes.get_mut(), &seat, &up), peer)
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::os::unix::net::UnixStream;

    use super::*;
    use crate::native::Tool;

    const LEFT: Control = Control::Button(0x110);
    const RIGHT: Control = Control::Button(0x111);

    #[test]
    fn real_mt_wins_over_abs_x_but_fake_slots_do_not() {
        let single = 1 << ABS_X;
        let positions = (1 << ABS_MT_POSITION_X) | (1 << ABS_MT_POSITION_Y);
        let slots = 1 << ABS_MT_SLOT;
        let reserved = 1 << (ABS_MT_SLOT - 1);
        assert!(multitouch(single | positions | slots));
        assert!(multitouch(single | positions));
        assert!(!multitouch(single | positions | slots | reserved));
        assert!(!multitouch(single));
        assert!(!multitouch(single | slots | (1 << ABS_MT_POSITION_X)));
    }

    #[test]
    fn unplug_cannot_start_a_contact_or_turn_a_held_contact_into_a_tap() {
        let mut nodes = Nodes::default();
        let (reader, writer) = UnixStream::pair().unwrap();
        let fd = reader.as_raw_fd();
        nodes.opened("event1".into(), fd, Ok(10));
        let (mut screen, _) = nodes.bind("event1").unwrap();
        let down = Touch::Down {
            slot: 3,
            position: (0.2, 0.7),
            time: 15,
        };
        let up = Touch::Up { slot: 3, time: 0 };
        assert!(matches!(
            screen.touch(&nodes, down),
            Some(Event::Touch { device, phase }) if device == screen.id && phase == down
        ));

        drop(writer);
        assert!(screen.touch(&nodes, down).is_none());
        assert!(matches!(
            screen.touch(&nodes, up),
            Some(Event::Touch {
                phase: Touch::Cancel,
                ..
            })
        ));

        nodes.closed(fd);
        assert!(screen.touch(&nodes, Touch::Frame).is_none());
        assert!(screen.touch(&nodes, down).is_none());
        assert!(matches!(
            screen.touch(&nodes, up),
            Some(Event::Touch {
                phase: Touch::Cancel,
                ..
            })
        ));
        assert_eq!(
            screen.reconcile(&mut nodes, "event1"),
            Some(Change::Suspended)
        );
        assert!(screen.touch(&nodes, up).is_none());
    }

    fn report(tool: Tool, phase: Tip) -> Tablet {
        Tablet {
            tool,
            phase,
            position: (0.25, 0.5),
            time: 12,
            pressure: Some(0.75),
            distance: None,
            tilt: None,
            rotation: None,
            slider: None,
            wheel: None,
        }
    }

    #[test]
    fn tablet_unplug_cancels_before_close_and_drops_queued_lifts() {
        let (reader, writer) = UnixStream::pair().unwrap();
        let mut nodes = Nodes::default();
        nodes.opened("tablet".into(), reader.as_raw_fd(), Ok(10));
        let (mut binding, _) = nodes.bind("tablet").unwrap();
        for phase in [
            Tip::In,
            Tip::Down,
            Tip::Button {
                code: 0x14b,
                down: true,
            },
        ] {
            let edge = report(Tool::Pen, phase);
            assert!(matches!(
                binding.tablet(&nodes, edge),
                Some(Event::Tablet { device, sample }) if device == binding.id && sample == edge
            ));
        }
        drop(writer);
        assert!(matches!(
            binding.tablet(&nodes, report(Tool::Pen, Tip::Motion)),
            Some(Event::Tablet { sample, .. })
                if sample.phase == Tip::Cancel && sample.pressure.is_none()
        ));
        for phase in [Tip::Up, Tip::Out, Tip::In] {
            assert!(binding.tablet(&nodes, report(Tool::Pen, phase)).is_none());
        }
    }

    #[test]
    fn tablet_collision_is_local_to_the_tool_and_reopen_needs_fresh_proximity() {
        let (reader, _writer) = UnixStream::pair().unwrap();
        let fd = reader.as_raw_fd();
        let mut nodes = Nodes::default();
        nodes.opened("tablet".into(), fd, Ok(10));
        let (mut binding, _) = nodes.bind("tablet").unwrap();
        let pen = report(Tool::Pen, Tip::In);
        let eraser = report(Tool::Eraser, Tip::In);
        binding.tablet(&nodes, pen).unwrap();
        binding.tablet(&nodes, eraser).unwrap();
        assert!(matches!(
            binding.tablet(&nodes, pen),
            Some(Event::Tablet { sample, .. })
                if sample.tool == Tool::Pen && sample.phase == Tip::Cancel
        ));
        assert!(
            binding
                .tablet(&nodes, report(Tool::Pen, Tip::Down))
                .is_none()
        );
        let edge = report(Tool::Eraser, Tip::Down);
        assert!(matches!(
            binding.tablet(&nodes, edge),
            Some(Event::Tablet { sample, .. }) if sample == edge
        ));

        // A restricted reopen can reuse both the device and fd without an
        // intervening proximity-out. DeviceLost retires that old sequence.
        nodes.closed(fd);
        nodes.opened("tablet".into(), fd, Ok(10));
        assert_eq!(
            binding.reconcile(&mut nodes, "tablet"),
            Some(Change::Resumed(Ok(10)))
        );
        nodes.finish();
        assert!(
            binding
                .tablet(&nodes, report(Tool::Eraser, Tip::Motion))
                .is_none()
        );
        binding.tablet(&nodes, eraser).unwrap();
        binding
            .tablet(&nodes, report(Tool::Eraser, Tip::Out))
            .unwrap();
        assert!(binding.tablet(&nodes, edge).is_none());
        assert!(matches!(
            binding.tablet(&nodes, eraser),
            Some(Event::Tablet { sample, .. }) if sample == eraser
        ));
    }

    #[test]
    fn lid_close_keeps_queued_controls_ordered_and_reuses_the_device_on_resume() {
        let mut nodes = RefCell::new(Nodes::default());
        let mut seat = Seat::default();
        let (socket, _peer) = UnixStream::pair().unwrap();
        let fd = socket.as_raw_fd();
        nodes.get_mut().opened("event3".into(), fd, Ok(31));
        let (mut pad, _) = nodes.get_mut().bind("event3").unwrap();
        nodes.get_mut().finish();
        let id = pad.id;
        assert!(matches!(
            pad.control(&nodes, &mut seat, LEFT, true, 10_000),
            Some(Event::Button { down: true, .. })
        ));
        let modifier = Control::Key(42);
        seat.control(id, modifier, true, 11_000);

        // close_restricted ran in dispatch(), but a full turn of input from
        // a surviving keyboard precedes the synthetic releases.
        nodes.get_mut().closed(fd);
        for i in 0..super::super::BATCH {
            let down = i % 2 == 0;
            let event = seat.control(500, Control::Key(30), down, 12_000 + i as u64);
            assert!(matches!(event, Some(Event::Key { code: 30, .. })));
            assert_eq!(seat.count(false), 1 + usize::from(down));
            assert_eq!(seat.count(true), 1);
        }
        assert!(matches!(
            pad.control(&nodes, &mut seat, LEFT, false, 14_000),
            Some(Event::Button {
                down: false,
                cancelled: true,
                time: 14,
                ..
            })
        ));
        assert!(matches!(
            pad.control(&nodes, &mut seat, modifier, false, 15_000),
            Some(Event::Key {
                device,
                code: 42,
                down: false,
                cancelled: true,
                time: 15,
            }) if device == id
        ));
        assert_eq!(
            pad.reconcile(nodes.get_mut(), "event3"),
            Some(Change::Suspended)
        );
        nodes.get_mut().finish();
        let mut events = Vec::new();
        seat.cancel(id, 16_000, &mut |event| events.push(event));
        assert!(events.is_empty());

        // No DeviceAdded, and the kernel can reuse an fd number.
        nodes.get_mut().opened("event3".into(), fd, Ok(38));
        assert_eq!(
            pad.reconcile(nodes.get_mut(), "event3"),
            Some(Change::Resumed(Ok(38)))
        );
        nodes.get_mut().finish();
        assert_eq!(pad.id, id);
        assert!(matches!(
            pad.control(&nodes, &mut seat, LEFT, true, 20_000),
            Some(Event::Button { down: true, .. })
        ));
        assert!(matches!(
            pad.control(&nodes, &mut seat, LEFT, false, 21_000),
            Some(Event::Button {
                down: false,
                cancelled: false,
                ..
            })
        ));

        // Shutdown must balance the last grab even without a queued up.
        pad.control(&nodes, &mut seat, LEFT, true, 22_000);
        seat.cancel(id, 23_000, &mut |event| events.push(event));
        assert!(matches!(
            events.as_slice(),
            [Event::Button {
                cancelled: true,
                down: false,
                ..
            }]
        ));
        assert_eq!(seat.stats.presses, seat.stats.releases);
    }

    #[test]
    fn unplug_before_restricted_close_cancels_the_secondary_release() {
        let mut nodes = RefCell::new(Nodes::default());
        let mut seat = Seat::default();
        let (socket, peer) = UnixStream::pair().unwrap();
        nodes
            .get_mut()
            .opened("event1".into(), socket.as_raw_fd(), Ok(35));
        let (mouse, _) = nodes.get_mut().bind("event1").unwrap();
        assert!(matches!(
            mouse.control(&nodes, &mut seat, RIGHT, true, 1_000),
            Some(Event::Button { device, down: true, .. }) if device == mouse.id
        ));
        drop(peer);
        assert!(matches!(
            mouse.control(&nodes, &mut seat, RIGHT, false, 2_000),
            Some(Event::Button { device, down: false, cancelled: true, .. }) if device == mouse.id
        ));
        seat.cancel(mouse.id, 3_000, &mut |_| panic!("duplicate release"));
        assert!(!seat.busy());
    }

    #[test]
    fn only_a_release_delivered_before_device_loss_can_commit() {
        for delivered_before_close in [true, false] {
            let mut nodes = RefCell::new(Nodes::default());
            let mut seat = Seat::default();
            let (first, _peer) = UnixStream::pair().unwrap();
            let (second, _other_peer) = UnixStream::pair().unwrap();
            let fd = first.as_raw_fd();
            nodes.get_mut().opened("event8".into(), fd, Ok(35));
            let (pad, _) = nodes.get_mut().bind("event8").unwrap();
            nodes
                .get_mut()
                .opened("event9".into(), second.as_raw_fd(), Ok(38));
            let (other, _) = nodes.get_mut().bind("event9").unwrap();
            pad.control(&nodes, &mut seat, LEFT, true, 1_000);
            other.control(&nodes, &mut seat, RIGHT, true, 1_100);
            if !delivered_before_close {
                nodes.get_mut().closed(fd);
            }
            let release = pad.control(&nodes, &mut seat, LEFT, false, 2_000);
            if delivered_before_close {
                nodes.get_mut().closed(fd);
            }
            assert!(
                matches!(release, Some(Event::Button { device, down: false, cancelled, .. })
                if device == pad.id && cancelled != delivered_before_close)
            );
            assert!(matches!(
                other.control(&nodes, &mut seat, RIGHT, false, 2_100),
                Some(Event::Button {
                    device,
                    down: false,
                    cancelled: false,
                    ..
                }) if device == other.id
            ));
            let mut later = Vec::new();
            seat.cancel(pad.id, 3_000, &mut |event| later.push(event));
            assert!(later.is_empty());
            assert_eq!((seat.stats.presses, seat.stats.releases), (1, 1));
        }
    }

    #[test]
    fn vt_targets_use_exact_physical_modifiers_and_skip_the_keypad_gap() {
        for (ctrl, alt) in [(29, 56), (97, 100), (29, 100), (97, 56)] {
            let mut edges = vec![(ctrl, true), (alt, true)];
            for code in 58..=89 {
                edges.extend([(code, true), (code, false)]);
            }
            for extra in [42, 54, 125, 126] {
                edges.extend([(extra, true), (65, true), (65, false), (extra, false)]);
            }
            edges.extend([
                (alt, false),
                (59, true),
                (59, false),
                (ctrl, false),
                (alt, true),
                (88, true),
                (88, false),
                (alt, false),
            ]);
            let mut switches = Vec::new();
            replay_keys(&edges, |event, sources| {
                sources.reserve_vt(|target| {
                    let Event::Key {
                        code, down: true, ..
                    } = event
                    else {
                        panic!("switch on a release");
                    };
                    switches.push((code, target));
                    Ok(())
                });
            });
            assert_eq!(
                switches,
                [
                    (59, 1),
                    (60, 2),
                    (61, 3),
                    (62, 4),
                    (63, 5),
                    (64, 6),
                    (65, 7),
                    (66, 8),
                    (67, 9),
                    (68, 10),
                    (87, 11),
                    (88, 12),
                ]
            );
        }
    }

    #[test]
    fn vt_keys_disappear_on_hangup_and_close_before_queued_removal() {
        let mut nodes = Nodes::default();
        let (first, peer) = UnixStream::pair().unwrap();
        let (second, _peer) = UnixStream::pair().unwrap();
        nodes.opened("event1".into(), first.as_raw_fd(), Err("keyboard"));
        nodes.opened("event2".into(), second.as_raw_fd(), Err("keyboard"));
        let (a, _) = nodes.bind("event1").unwrap();
        let (b, _) = nodes.bind("event2").unwrap();
        let admitted = [(a.id, 0x041), (b.id, 0x801)];
        assert_eq!(nodes.vt_keys(admitted.into_iter()), 0x841);
        drop(peer);
        assert_eq!(nodes.vt_keys(admitted.into_iter()), 0x801);
        nodes.closed(second.as_raw_fd());
        assert_eq!(nodes.vt_keys(admitted.into_iter()), 0);
    }

    #[test]
    fn vt_switch_rejects_stale_sources_and_revoked_shared_modifiers() {
        let mut nodes = Nodes::default();
        let (first, sender) = UnixStream::pair().unwrap();
        let (second, peer) = UnixStream::pair().unwrap();
        nodes.opened("event1".into(), first.as_raw_fd(), Err("keyboard"));
        nodes.opened("event2".into(), second.as_raw_fd(), Err("keyboard"));
        let (origin, _) = nodes.bind("event1").unwrap();
        let (usb, _) = nodes.bind("event2").unwrap();
        let mut seat = Seat::default();
        let ctrl = Control::Key(29);
        let f7 = Control::Key(65);
        seat.control(origin.id, ctrl, true, 1_000);
        seat.control(usb.id, Control::Key(56), true, 2_000);
        let attempt = |seat: &mut Seat| {
            let event = seat.control(usb.id, f7, true, 3_000).unwrap();
            let mut target = None;
            assert!(usb.sources(&nodes, seat, &event).reserve_vt(|vt| {
                target = Some(vt);
                Ok(())
            }));
            seat.control(usb.id, f7, false, 4_000);
            target
        };
        assert_eq!(attempt(&mut seat), Some(7));
        drop(sender);
        assert_eq!(attempt(&mut seat), None);
        seat.control(usb.id, ctrl, true, 5_000);
        seat.cancel(origin.id, 6_000, &mut drop);
        assert_eq!(attempt(&mut seat), None);
        seat.control(usb.id, ctrl, false, 7_000);
        seat.control(usb.id, ctrl, true, 8_000);
        assert_eq!(attempt(&mut seat), Some(7));
        drop(peer);
        assert_eq!(attempt(&mut seat), None);
        seat.cancel(usb.id, 9_000, &mut drop);
        assert_eq!(seat.count(false), 0);
    }

    #[test]
    fn close_revokes_the_key_only_at_its_queued_up_and_only_once() {
        let mut nodes = RefCell::new(Nodes::default());
        let mut seat = Seat::default();
        nodes.get_mut().opened("event1".into(), 3, Err("keyboard"));
        let (first, _) = nodes.get_mut().bind("event1").unwrap();
        let key = Control::Key(30);
        let id = first.id;
        first.control(&nodes, &mut seat, key, true, 1_000);
        for other in [10, 20] {
            assert!(seat.control(other, key, true, 1_100).is_none());
        }
        nodes.get_mut().closed(3);
        for index in 0..super::super::BATCH {
            assert!(matches!(
                seat.control(10, Control::Key(42), index % 2 == 0, 2_000),
                Some(Event::Key {
                    device: 10,
                    code: 42,
                    cancelled: false,
                    ..
                })
            ));
        }
        assert!(matches!(
            first.control(&nodes, &mut seat, key, false, 3_000),
            Some(Event::KeyRevoked { device, code: 30 }) if device == id
        ));
        for device in [id, 10] {
            seat.cancel(device, 4_000, &mut |_| panic!("second revocation"));
        }
        assert_eq!(seat.count(false), 1);
        assert!(matches!(
            seat.control(20, key, false, 5_000),
            Some(Event::Key { device, code: 30, time: 5, down: false, cancelled: true }) if device == id
        ));
    }

    #[test]
    fn reset_balances_live_keys_and_revokes_only_the_shared_press() {
        let mut nodes = RefCell::new(Nodes::default());
        let mut seat = Seat::default();
        let (origin, _origin_peer) = UnixStream::pair().unwrap();
        let (usb, _usb_peer) = UnixStream::pair().unwrap();
        nodes
            .get_mut()
            .opened("event1".into(), origin.as_raw_fd(), Err("keyboard"));
        let (first, _) = nodes.get_mut().bind("event1").unwrap();
        nodes
            .get_mut()
            .opened("event2".into(), usb.as_raw_fd(), Err("keyboard"));
        let (last, _) = nodes.get_mut().bind("event2").unwrap();
        let letter = Control::Key(32);
        let action = Control::Key(33);
        first.control(&nodes, &mut seat, letter, true, 1_000);
        first.control(&nodes, &mut seat, action, true, 1_000);
        assert!(
            last.control(&nodes, &mut seat, action, true, 2_000)
                .is_none()
        );

        // Both descriptors are still live when the reset frame arrives.
        let up = first
            .release(&nodes, &mut seat, letter, 3_000, true)
            .unwrap();
        assert!(matches!(up, Event::Key {
            device, code: 32, down: false, time: 3, cancelled: true
        } if device == first.id));
        assert!(
            first
                .sources(nodes.get_mut(), &seat, &up)
                .release()
                .is_none()
        );
        assert!(matches!(
            first.release(&nodes, &mut seat, action, 3_000, true),
            Some(Event::KeyRevoked { device, code: 33 }) if device == first.id
        ));
        assert_eq!(seat.count(false), 1);
        let up = last
            .release(&nodes, &mut seat, action, 4_000, false)
            .unwrap();
        assert!(matches!(up, Event::Key {
            device, code: 33, down: false, time: 4, cancelled: true
        } if device == first.id));
        assert!(
            last.sources(nodes.get_mut(), &seat, &up)
                .release()
                .is_none()
        );
        assert_eq!(seat.count(false), 0);

        last.control(&nodes, &mut seat, action, true, 5_000);
        let up = last
            .release(&nodes, &mut seat, action, 6_000, false)
            .unwrap();
        let sources = last.sources(nodes.get_mut(), &seat, &up);
        assert!(sources.live(sources.release().unwrap()));
    }

    #[test]
    fn key_up_preserves_unread_data_and_balances_even_after_hangup() {
        let mut nodes = RefCell::new(Nodes::default());
        let mut seat = Seat::default();
        let (mut reader, mut writer) = UnixStream::pair().unwrap();
        reader.set_nonblocking(true).unwrap();
        nodes
            .get_mut()
            .opened("event1".into(), reader.as_raw_fd(), Err("keyboard"));
        let (keyboard, _) = nodes.get_mut().bind("event1").unwrap();
        nodes.get_mut().finish();
        let key = Control::Key(33);

        keyboard.control(&nodes, &mut seat, key, true, 1_000);
        writer.write_all(b"ab").unwrap();
        let up = keyboard
            .control(&nodes, &mut seat, key, false, 2_000)
            .unwrap();
        let release = keyboard
            .sources(nodes.get_mut(), &seat, &up)
            .release()
            .unwrap();
        let down = keyboard
            .control(&nodes, &mut seat, key, true, 3_000)
            .unwrap();
        let sources = keyboard.sources(nodes.get_mut(), &seat, &down);
        assert!(sources.release().is_none());
        assert!(sources.live(release));
        let up = keyboard
            .control(&nodes, &mut seat, key, false, 4_000)
            .unwrap();
        assert!(
            matches!(up, Event::Key {device, code:33, down:false, time:4, ..} if device == keyboard.id)
        );
        let second = keyboard
            .sources(nodes.get_mut(), &seat, &up)
            .release()
            .unwrap();
        drop(writer);
        assert!(!nodes.get_mut().live(second));
        let mut bytes = [0; 2];
        reader.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"ab");
        assert_eq!(seat.count(false), 0);
        seat.cancel(keyboard.id, 5_000, &mut |_| panic!("duplicate logical up"));
    }

    #[test]
    fn inherited_key_up_requires_both_the_origin_and_the_releasing_keyboard() {
        for lost in [None, Some(0), Some(1)] {
            let mut nodes = RefCell::new(Nodes::default());
            let mut seat = Seat::default();
            let (origin, first_writer) = UnixStream::pair().unwrap();
            let (usb, usb_writer) = UnixStream::pair().unwrap();
            let mut writers = [Some(first_writer), Some(usb_writer)];
            nodes
                .get_mut()
                .opened("event1".into(), origin.as_raw_fd(), Err("keyboard"));
            let (first, _) = nodes.get_mut().bind("event1").unwrap();
            nodes
                .get_mut()
                .opened("event2".into(), usb.as_raw_fd(), Err("keyboard"));
            let (last, _) = nodes.get_mut().bind("event2").unwrap();
            let key = Control::Key(33);
            first.control(&nodes, &mut seat, key, true, 1_000);
            last.control(&nodes, &mut seat, key, true, 2_000);
            assert!(
                first
                    .control(&nodes, &mut seat, key, false, 3_000)
                    .is_none()
            );
            let up = last.control(&nodes, &mut seat, key, false, 4_000).unwrap();
            assert!(
                matches!(up, Event::Key {device, code:33, time:4, down:false, ..} if device == first.id)
            );
            let release = last.sources(nodes.get_mut(), &seat, &up).release().unwrap();
            if let Some(index) = lost {
                writers[index] = None;
            }
            assert_eq!(nodes.get_mut().live(release), lost.is_none());
        }
    }

    #[test]
    fn final_usb_release_cannot_commit_for_a_closed_origin_before_device_removed() {
        for closing in [false, true] {
            let mut nodes = RefCell::new(Nodes::default());
            let mut seat = Seat::default();
            let (origin, _origin_writer) = UnixStream::pair().unwrap();
            let mut origin = OwnedFd::from(origin);
            let (reader, _writer) = UnixStream::pair().unwrap();
            nodes
                .get_mut()
                .opened("event1".into(), origin.as_raw_fd(), Err("keyboard"));
            let (first, _) = nodes.get_mut().bind("event1").unwrap();
            nodes
                .get_mut()
                .opened("event2".into(), reader.as_raw_fd(), Err("keyboard"));
            let (usb, _) = nodes.get_mut().bind("event2").unwrap();
            nodes.get_mut().finish();
            let key = Control::Key(33);
            first.control(&nodes, &mut seat, key, true, 1_000);
            usb.control(&nodes, &mut seat, key, true, 2_000);
            assert!(
                first
                    .control(&nodes, &mut seat, key, false, 3_000)
                    .is_none()
            );
            if closing {
                let fd = origin.as_raw_fd();
                nodes.get_mut().closed(fd);
                // Atomically replace our test descriptor with a live one at
                // the same number. No other thread can race to allocate it.
                rustix::io::dup2(&reader, &mut origin).unwrap();
                nodes.get_mut().opened("event1".into(), fd, Err("keyboard"));
            }
            assert!(matches!(usb.control(&nodes, &mut seat, key, false, 4_000),
                Some(Event::Key { device, code: 33, time: 4, down: false, cancelled }) if device == first.id && cancelled == closing
            ));
            seat.cancel(first.id, 5_000, &mut |_| panic!("revoked completed key"));
        }
    }

    #[test]
    fn pending_release_cannot_follow_a_replacement_context_or_generation() {
        super::super::with_release(|sources, _peer| {
            let release = sources.release().unwrap();
            assert!(sources.live(release));
            super::super::with_release(|replacement, _peer| {
                assert!(!replacement.live(release));
            });
        });

        let (reader, _writer) = UnixStream::pair().unwrap();
        let mut reader = OwnedFd::from(reader);
        let fd = reader.as_raw_fd();
        let mut nodes = RefCell::new(Nodes::default());
        nodes.get_mut().opened("event1".into(), fd, Err("keyboard"));
        let (mut keyboard, _) = nodes.get_mut().bind("event1").unwrap();
        let mut seat = Seat::default();
        let key = Control::Key(33);
        keyboard.control(&nodes, &mut seat, key, true, 1_000);
        let up = keyboard
            .control(&nodes, &mut seat, key, false, 2_000)
            .unwrap();
        let old = keyboard
            .sources(nodes.get_mut(), &seat, &up)
            .release()
            .unwrap();
        nodes.get_mut().closed(fd);
        let (replacement, _peer) = UnixStream::pair().unwrap();
        rustix::io::dup2(&replacement, &mut reader).unwrap();
        nodes.get_mut().opened("event1".into(), fd, Err("keyboard"));
        keyboard.reconcile(nodes.get_mut(), "event1").unwrap();
        nodes.get_mut().finish();
        assert!(!nodes.get_mut().live(old));
        keyboard.control(&nodes, &mut seat, key, true, 3_000);
        let up = keyboard
            .control(&nodes, &mut seat, key, false, 4_000)
            .unwrap();
        let new = keyboard
            .sources(nodes.get_mut(), &seat, &up)
            .release()
            .unwrap();
        assert!(nodes.get_mut().live(new));
        keyboard.retire(nodes.get_mut());
        assert!(!nodes.get_mut().live(new));
    }

    #[test]
    fn suspend_and_reopen_in_one_queue_does_not_hide_the_lost_grab() {
        let mut nodes = RefCell::new(Nodes::default());
        let mut seat = Seat::default();
        let (socket, _peer) = UnixStream::pair().unwrap();
        let fd = socket.as_raw_fd();
        nodes.get_mut().opened("event1".into(), fd, Ok(40));
        let (mut pad, _) = nodes.get_mut().bind("event1").unwrap();
        pad.control(&nodes, &mut seat, LEFT, true, 500);
        nodes.get_mut().closed(fd);
        nodes.get_mut().opened("event1".into(), fd, Ok(40));
        assert!(matches!(
            pad.control(&nodes, &mut seat, LEFT, false, 0),
            Some(Event::Button {
                cancelled: true,
                ..
            })
        ));
        assert_eq!(
            pad.reconcile(nodes.get_mut(), "event1"),
            Some(Change::Resumed(Ok(40)))
        );
        nodes.get_mut().finish();
        assert!(pad.control(&nodes, &mut seat, LEFT, false, 0).is_none());
        assert!(!pad.closing(nodes.get_mut()));
    }
}
