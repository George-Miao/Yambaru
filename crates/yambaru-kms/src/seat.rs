use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::path::Path;
use std::rc::Rc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use compio::runtime::fd::PollFd;
use libseat::{Device, SeatEvent};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::io::{FdFlags, fcntl_setfd};

#[derive(Debug, Default, PartialEq, Eq, Clone, Copy)]
enum Phase {
    #[default]
    Starting,
    Active,
    Revoking(Instant),
    Disabling,
    Inactive,
}

impl Phase {
    fn after(self, event: Option<&SeatEvent>, now: impl FnOnce() -> Instant) -> io::Result<Self> {
        match (self, event) {
            (_, Some(SeatEvent::Disable)) => Ok(Self::Disabling),
            (Self::Revoking(until), None) if now() < until => Ok(self),
            (Self::Revoking(_), _) => Err(rustix::io::Errno::ACCESS.into()),
            (_, Some(SeatEvent::Enable)) => Ok(Self::Active),
            (Self::Starting, None) => Ok(Self::Inactive),
            (_, None) => Ok(self),
        }
    }
}

fn transition(queue: &mut VecDeque<SeatEvent>) -> Option<SeatEvent> {
    // A delayed bus dispatch can deliver both events after a rapid VT
    // switch. Do not try to acquire devices on an already-revoked seat.
    while queue.len() > 1 && matches!(queue.front(), Some(SeatEvent::Enable)) {
        queue.pop_front();
    }
    queue.pop_front()
}

#[derive(Debug)]
struct Session {
    name: String,
    phase: Cell<Phase>,
    seat: RefCell<libseat::Seat>,
    devices: RefCell<HashMap<RawFd, Device>>,
}

/// Restricted open/close capability for a local libinput context. This does not
/// expose dispatch, seat transitions or DRM device access.
#[derive(Debug, Clone)]
pub struct Devices(Rc<Session>);

impl Devices {
    pub fn name(&self) -> &str {
        &self.0.name
    }

    /// Open a kernel event node. Pass the original descriptor back to `close`,
    /// not a duplicate. Libseat chooses the access mode; preserve O_NONBLOCK.
    pub fn open(&self, path: &Path, flags: i32) -> io::Result<OwnedFd> {
        if !event_node(path) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected an evdev node",
            ));
        }
        self.acquire(path, OFlags::from_bits_truncate(flags as u32))
    }

    /// Release the seat device while the original descriptor is still valid.
    pub fn close(&self, fd: OwnedFd) -> io::Result<()> {
        self.release(fd.as_fd())
    }

    pub(super) fn acquire(&self, path: &Path, flags: OFlags) -> io::Result<OwnedFd> {
        if self.0.phase.get() != Phase::Active {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let token = self
            .0
            .seat
            .borrow_mut()
            .open_device(&path)
            .map_err(|e| io::Error::from_raw_os_error(e.0))?;
        // libseat 0.2.4 returns a raw fd and a release token together. Neither
        // the token nor libseat_close_device closes the caller's descriptor.
        const { assert!(!std::mem::needs_drop::<Device>()) };
        let raw = token.as_fd().as_raw_fd();
        // SAFETY: This is a newly transferred fd. Only the OwnedFd closes it;
        // the token is never used to borrow it again, only to release the id.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        self.0.devices.borrow_mut().insert(raw, token);
        if let Err(e) = configure(&fd, flags) {
            let _ = self.close(fd);
            return Err(e);
        }
        Ok(fd)
    }

    pub(super) fn release(&self, fd: BorrowedFd<'_>) -> io::Result<()> {
        let device = self
            .0
            .devices
            .borrow_mut()
            .remove(&fd.as_raw_fd())
            .ok_or(io::ErrorKind::InvalidInput)?;
        self.0
            .seat
            .borrow_mut()
            .close_device(device)
            .map_err(|e| io::Error::from_raw_os_error(e.0))
    }
}

fn event_node(path: &Path) -> bool {
    path.to_str()
        .and_then(|s| s.strip_prefix("/dev/input/event"))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn configure(fd: &OwnedFd, flags: OFlags) -> io::Result<()> {
    fcntl_setfd(fd, FdFlags::CLOEXEC)?;
    let mut status = fcntl_getfl(fd)?;
    status.set(OFlags::NONBLOCK, flags.contains(OFlags::NONBLOCK));
    fcntl_setfl(fd, status)?;
    Ok(())
}

pub(super) struct Seat {
    watch: PollFd<OwnedFd>,
    queue: Rc<RefCell<VecDeque<SeatEvent>>>,
    pub devices: Devices,
}

impl Seat {
    pub fn open() -> io::Result<Self> {
        let queue = Rc::new(RefCell::new(VecDeque::new()));
        let events = queue.clone();
        let mut seat = libseat::Seat::open(move |_, event| events.borrow_mut().push_back(event))
            .map_err(|e| io::Error::from_raw_os_error(e.0))?;
        let fd = seat
            .get_fd()
            .map_err(|e| io::Error::from_raw_os_error(e.0))?
            .try_clone_to_owned()?;
        Ok(Self {
            watch: PollFd::new(fd)?,
            queue,
            devices: Devices(Rc::new(Session {
                name: seat.name().to_owned(),
                seat: RefCell::new(seat),
                devices: RefCell::default(),
                phase: Cell::default(),
            })),
        })
    }

    pub fn starting(&self) -> bool {
        self.devices.0.phase.get() == Phase::Starting
    }

    pub fn active(&self) -> bool {
        self.devices.0.phase.get() == Phase::Active
    }

    pub fn switch_session(&mut self, session: i32) -> io::Result<()> {
        if !self.active() || !self.queue.borrow().is_empty() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        self.devices
            .0
            .seat
            .borrow_mut()
            .switch_session(session)
            .map_err(|e| io::Error::from_raw_os_error(e.0))
    }

    // Logind can drop DRM master before delivering PauseDevice. Stop
    // admitting work, but never acknowledge a disable we haven't received.
    pub fn revoke(&mut self) {
        debug_assert!(self.active());
        self.devices
            .0
            .phase
            .set(Phase::Revoking(Instant::now() + Duration::from_secs(1)));
    }

    pub fn disable_deadline(&self) -> Option<Instant> {
        match self.devices.0.phase.get() {
            Phase::Revoking(until) => Some(until),
            _ => None,
        }
    }

    pub fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.devices.0.phase.get() == Phase::Starting || !self.queue.borrow().is_empty() {
            return Poll::Ready(Ok(()));
        }
        self.watch.poll_read_ready(cx)
    }

    pub fn dispatch(&mut self) -> io::Result<Option<SeatEvent>> {
        let session = &self.devices.0;
        if session.phase.get() == Phase::Disabling {
            return Err(io::Error::other("seat disable not acknowledged"));
        }
        if self.queue.borrow().is_empty() {
            session
                .seat
                .borrow_mut()
                .dispatch(0)
                .map_err(|e| io::Error::from_raw_os_error(e.0))?;
        }
        // Never resume in the same batch that asks the caller to suspend.
        let event = transition(&mut self.queue.borrow_mut());
        session
            .phase
            .set(session.phase.get().after(event.as_ref(), Instant::now)?);
        Ok(event)
    }

    pub fn acknowledge_disable(&mut self) -> io::Result<()> {
        let session = &self.devices.0;
        if session.phase.get() != Phase::Disabling {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        session
            .seat
            .borrow_mut()
            .disable()
            .map_err(|e| io::Error::from_raw_os_error(e.0))?;
        session.phase.set(Phase::Inactive);
        Ok(())
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        if self.devices.0.phase.get() == Phase::Disabling {
            let _ = self.acknowledge_disable();
        }
        self.devices.0.phase.set(Phase::Inactive);
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixStream;

    use rustix::io::fcntl_getfd;

    use super::*;

    #[test]
    fn rapid_vt_switch_defers_resume_until_after_disable() {
        use SeatEvent::{Disable, Enable};

        let mut queue = VecDeque::from([Enable, Disable, Enable]);
        assert!(matches!(transition(&mut queue), Some(Disable)));
        assert!(matches!(transition(&mut queue), Some(Enable)));
        assert!(queue.is_empty());
    }

    #[test]
    fn atomic_denial_needs_a_real_disable_before_the_seat_can_resume() {
        let now = Instant::now();
        let until = now + Duration::from_secs(1);
        let pending = Phase::Revoking(until);
        assert_eq!(pending.after(None, || now).unwrap(), pending);
        for event in [None, Some(&SeatEvent::Enable)] {
            let e = pending.after(event, || until).unwrap_err();
            assert_eq!(
                e.raw_os_error(),
                Some(rustix::io::Errno::ACCESS.raw_os_error())
            );
        }
        let mut queue = VecDeque::from([SeatEvent::Disable, SeatEvent::Enable]);
        let next = transition(&mut queue);
        assert_eq!(
            pending.after(next.as_ref(), || until).unwrap(),
            Phase::Disabling
        );
        let next = transition(&mut queue);
        assert_eq!(
            Phase::Inactive.after(next.as_ref(), || until).unwrap(),
            Phase::Active
        );
    }

    #[test]
    fn input_cannot_open_drm_or_escape_event_nodes() {
        assert!(event_node(Path::new("/dev/input/event42")));
        for path in [
            "/dev/dri/card1",
            "/dev/input/event",
            "/dev/input/event1/../js0",
        ] {
            assert!(!event_node(Path::new(path)));
        }
    }

    #[test]
    fn restricted_flags_apply_to_the_returned_description() {
        let (reader, _writer) = UnixStream::pair().unwrap();
        let fd = OwnedFd::from(reader);
        fcntl_setfd(&fd, FdFlags::empty()).unwrap();
        configure(&fd, OFlags::NONBLOCK).unwrap();
        assert!(fcntl_getfd(&fd).unwrap().contains(FdFlags::CLOEXEC));
        assert!(fcntl_getfl(&fd).unwrap().contains(OFlags::NONBLOCK));
        configure(&fd, OFlags::empty()).unwrap();
        assert!(!fcntl_getfl(&fd).unwrap().contains(OFlags::NONBLOCK));
    }
}
