use std::cell::RefCell;
use std::ffi::OsString;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::rc::Rc;

use input::LibinputInterface;
use rustix::ioctl::{Getter, Opcode, ioctl, opcode};

pub(super) type Resolution = Result<u32, &'static str>;

// EVIOCGABS(ABS_MT_POSITION_X), on the very descriptor supplied by libseat.
// ABS_X can have different properties, and libinput may invent a resolution
// internally. Neither is a calibration for the raw multitouch coordinates.
fn resolution(fd: &OwnedFd) -> Resolution {
    const MT_X: Opcode = opcode::read::<libc::input_absinfo>(b'E', 0x40 + 0x35);
    // SAFETY: The evdev getter writes one complete input_absinfo on success.
    let axis = unsafe { ioctl(fd, Getter::<MT_X, libc::input_absinfo>::new()) }
        .map_err(|_| "EVIOCGABS(ABS_MT_POSITION_X) failed")?;
    if axis.resolution > 0 {
        Ok(axis.resolution as u32)
    } else {
        Err("ABS_MT_POSITION_X has no positive resolution")
    }
}

pub(super) struct Node {
    pub id: u64,
    pub resolution: Resolution,
    name: OsString,
    fd: RawFd,
}

#[derive(Default)]
pub(super) struct Nodes {
    next: u64,
    open: Vec<Node>,
    pub closed: bool,
}

impl Nodes {
    pub fn get(&self, name: &str) -> Option<&Node> {
        self.open.iter().find(|node| node.name == name)
    }

    pub fn contains(&self, id: u64) -> bool {
        self.open.iter().any(|node| node.id == id)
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
        let mut nodes = self.nodes.borrow_mut();
        nodes.next += 1;
        let id = nodes.next;
        nodes.open.push(Node {
            id,
            resolution: resolution(&fd),
            name: name.to_owned(),
            fd: fd.as_raw_fd(),
        });
        Ok(fd)
    }

    fn close_restricted(&mut self, fd: OwnedFd) {
        let mut nodes = self.nodes.borrow_mut();
        nodes.open.retain(|node| node.fd != fd.as_raw_fd());
        nodes.closed = true;
        drop(nodes);
        // Libinput has no error return for close_restricted. The seat consumes
        // the descriptor even if its release notification fails.
        if let Err(error) = (self.close)(fd) {
            let _ = writeln!(io::stderr(), "libinput device release failed: {error}");
        }
    }
}
