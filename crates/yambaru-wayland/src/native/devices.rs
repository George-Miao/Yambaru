use std::cell::RefCell;
use std::ffi::OsString;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::rc::Rc;

use input::LibinputInterface;
use rustix::ioctl::{Getter, Opcode, ioctl, opcode};

use super::seat::{Control, Event, Seat};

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
    resolution: Resolution,
    name: OsString,
    fd: Option<RawFd>,
}

/// A device can outlive its restricted descriptor, e.g. on lid close.
pub(super) struct Binding {
    pub id: u64,
    generation: Option<u64>,
}

impl Binding {
    pub fn closing(&self, nodes: &Nodes) -> bool {
        self.generation.is_some_and(|generation| {
            nodes
                .records
                .iter()
                .any(|node| node.generation == generation && node.fd.is_none())
        })
    }

    pub fn button(
        &self,
        nodes: &RefCell<Nodes>,
        seat: &mut Seat,
        code: u32,
        down: bool,
        time_us: u64,
    ) -> Option<Event> {
        // Delivery, not the physical release time, is the commit boundary.
        // libinput_dispatch can queue both a genuine up and a restricted
        // close before returning. Its API gives that up the same fields as
        // one synthesized by suspension. Fail closed for any undelivered up
        // of that generation, at its queue position. Never undo a prior up.
        let control = Control::Button(code);
        if !down && self.closing(&nodes.borrow()) {
            seat.cancel_control(self.id, control, time_us)
        } else {
            seat.control(self.id, control, down, time_us)
        }
    }

    pub fn reconcile(&mut self, nodes: &Nodes, name: &str) -> Option<Change> {
        let node = nodes
            .records
            .iter()
            .find(|node| node.name == name && node.fd.is_some());
        let generation = node.map(|node| node.generation);
        if generation == self.generation {
            return None;
        }
        self.generation = generation;
        Some(match node {
            Some(node) => Change::Resumed(node.resolution),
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
    pub fn bind(&mut self, name: &str) -> Option<(Binding, Resolution)> {
        // DeviceAdded itself can be queued when a lid switch closes the fd.
        let node = self.records.iter().rfind(|node| node.name == name)?;
        self.next += 1;
        Some((
            Binding {
                id: self.next,
                generation: Some(node.generation),
            },
            node.resolution,
        ))
    }

    pub fn finish(&mut self) {
        self.records.retain(|node| node.fd.is_some());
        self.changed = false;
    }

    fn opened(&mut self, name: OsString, fd: RawFd, resolution: Resolution) {
        self.next += 1;
        self.records.push(Node {
            generation: self.next,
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
mod tests {
    use super::*;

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
    fn lid_close_keeps_queued_controls_ordered_and_reuses_the_device_on_resume() {
        let mut nodes = RefCell::new(Nodes::default());
        let mut seat = Seat::default();
        nodes.get_mut().opened("event3".into(), 11, Ok(31));
        let (mut pad, _) = nodes.get_mut().bind("event3").unwrap();
        nodes.get_mut().finish();
        let id = pad.id;
        assert!(matches!(
            pad.button(&nodes, &mut seat, 0x110, true, 10_000),
            Some(Event::Button { down: true, .. })
        ));
        let modifier = Control::Key(42);
        seat.control(id, modifier, true, 11_000);

        // close_restricted ran in dispatch(), but a full turn of input from
        // a surviving keyboard precedes the synthetic releases.
        nodes.get_mut().closed(11);
        for i in 0..super::super::BATCH {
            let down = i % 2 == 0;
            let event = seat.control(500, Control::Key(30), down, 12_000 + i as u64);
            assert!(matches!(event, Some(Event::Key { code: 30, .. })));
            assert_eq!(seat.count(false), 1 + usize::from(down));
            assert_eq!(seat.count(true), 1);
        }
        assert!(matches!(
            pad.button(&nodes, &mut seat, 0x110, false, 14_000),
            Some(Event::Button {
                down: false,
                cancelled: true,
                time: 14,
                ..
            })
        ));
        assert!(matches!(
            seat.control(id, modifier, false, 15_000),
            Some(Event::Key {
                code: 42,
                down: false,
                ..
            })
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
        nodes.get_mut().opened("event3".into(), 11, Ok(38));
        assert_eq!(
            pad.reconcile(nodes.get_mut(), "event3"),
            Some(Change::Resumed(Ok(38)))
        );
        nodes.get_mut().finish();
        assert_eq!(pad.id, id);
        assert!(matches!(
            pad.button(&nodes, &mut seat, 0x110, true, 20_000),
            Some(Event::Button { down: true, .. })
        ));
        assert!(matches!(
            pad.button(&nodes, &mut seat, 0x110, false, 21_000),
            Some(Event::Button {
                down: false,
                cancelled: false,
                ..
            })
        ));

        // Shutdown must balance the last grab even without a queued up.
        pad.button(&nodes, &mut seat, 0x110, true, 22_000);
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
    fn only_a_release_delivered_before_device_loss_can_commit() {
        for delivered_before_close in [true, false] {
            let mut nodes = RefCell::new(Nodes::default());
            let mut seat = Seat::default();
            nodes.get_mut().opened("event8".into(), 3, Ok(35));
            let (pad, _) = nodes.get_mut().bind("event8").unwrap();
            nodes.get_mut().opened("event9".into(), 4, Ok(38));
            let (other, _) = nodes.get_mut().bind("event9").unwrap();
            pad.button(&nodes, &mut seat, 0x110, true, 1_000);
            other.button(&nodes, &mut seat, 0x111, true, 1_100);
            if !delivered_before_close {
                nodes.get_mut().closed(3);
            }
            let release = pad.button(&nodes, &mut seat, 0x110, false, 2_000);
            if delivered_before_close {
                nodes.get_mut().closed(3);
            }
            assert!(
                matches!(release, Some(Event::Button { down: false, cancelled, .. })
                if cancelled != delivered_before_close)
            );
            assert!(matches!(
                other.button(&nodes, &mut seat, 0x111, false, 2_100),
                Some(Event::Button {
                    down: false,
                    cancelled: false,
                    ..
                })
            ));
            let mut later = Vec::new();
            seat.cancel(pad.id, 3_000, &mut |event| later.push(event));
            assert!(later.is_empty());
            assert_eq!((seat.stats.presses, seat.stats.releases), (1, 1));
        }
    }

    #[test]
    fn suspend_and_reopen_in_one_queue_does_not_hide_the_lost_grab() {
        let mut nodes = RefCell::new(Nodes::default());
        let mut seat = Seat::default();
        nodes.get_mut().opened("event1".into(), 8, Ok(40));
        let (mut pad, _) = nodes.get_mut().bind("event1").unwrap();
        pad.button(&nodes, &mut seat, 0x110, true, 500);
        nodes.get_mut().closed(8);
        nodes.get_mut().opened("event1".into(), 8, Ok(40));
        assert!(matches!(
            pad.button(&nodes, &mut seat, 0x110, false, 0),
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
        assert!(pad.button(&nodes, &mut seat, 0x110, false, 0).is_none());
        assert!(!pad.closing(nodes.get_mut()));
    }
}
