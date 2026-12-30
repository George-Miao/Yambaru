use std::cell::RefCell;
use std::io::{self, ErrorKind, Read as _, Write};
use std::os::unix::net::UnixStream;
use std::rc::Rc;

use yambaru_render::lease::{Commit, Flip, Lease, Output, Scanout, SyncFile, Timeline};

const COMMIT: Commit = Commit {
    epoch: 7,
    surface: 8,
    generation: 9,
    serial: 10,
};
const LEFT: Output = Output {
    epoch: COMMIT.epoch,
    connector: 11,
    generation: 12,
};
const RIGHT: Output = Output {
    connector: 13,
    ..LEFT
};

fn flip(output: Output, serial: u64) -> Flip {
    Flip { output, serial }
}

#[derive(Default)]
struct Releases(Rc<RefCell<Vec<Commit>>>);

impl Releases {
    fn record(&self) -> impl FnOnce(Commit, io::Result<()>) + 'static {
        let events = self.0.clone();
        move |commit, result| {
            result.unwrap();
            events.borrow_mut().push(commit);
        }
    }

    fn expect(&self, expected: &[Commit]) {
        assert_eq!(self.0.borrow().as_slice(), expected);
    }
}

#[test]
fn abandoned_scanout_cannot_be_redeemed_by_another_reader() -> io::Result<()> {
    let status = Rc::new(RefCell::new(Vec::new()));
    let events = status.clone();
    let lease = Lease::ready(COMMIT, move |id, result| {
        events.borrow_mut().push((id, result.unwrap_err().kind()));
    });
    let scanout = lease.read(COMMIT)?;
    let copy = scanout.clone();
    scanout.abandon();
    assert_eq!(
        lease.read(COMMIT).unwrap_err().kind(),
        ErrorKind::ConnectionAborted
    );
    drop(lease);
    assert!(status.borrow().is_empty());
    drop(copy);
    assert_eq!(&*status.borrow(), &[(COMMIT, ErrorKind::ConnectionAborted)]);
    Ok(())
}

#[test]
fn delayed_acquire_never_grants_a_stale_read() -> io::Result<()> {
    let releases = Releases::default();
    let (wait, mut producer) = UnixStream::pair()?;
    let lease = Lease::after(COMMIT, wait.into(), releases.record());
    assert_eq!(
        lease.read(COMMIT).unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
    assert!(lease.acquire_fd().is_some());
    producer.write_all(&[1])?;
    for stale in [
        Commit { epoch: 6, ..COMMIT },
        Commit {
            surface: 7,
            ..COMMIT
        },
        Commit {
            generation: 8,
            ..COMMIT
        },
        Commit {
            serial: 9,
            ..COMMIT
        },
    ] {
        assert_eq!(
            lease.read(stale).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
    }
    let read = lease.read(COMMIT)?;
    assert!(read.dmabuf().is_none());
    assert!(lease.acquire_fd().is_none());
    let capture = read.clone();
    drop(read);
    drop(lease);
    releases.expect(&[]);
    drop(capture);
    releases.expect(&[COMMIT]);
    Ok(())
}

#[test]
fn supersession_and_shutdown_close_pending_waits_without_producer_progress() -> io::Result<()> {
    let releases = Releases::default();
    let (old, mut old_producer) = UnixStream::pair()?;
    let (new, mut new_producer) = UnixStream::pair()?;
    old_producer.set_nonblocking(true)?;
    new_producer.set_nonblocking(true)?;
    let next = Commit {
        serial: 11,
        ..COMMIT
    };
    let mut current = Lease::after(COMMIT, old.into(), releases.record());
    assert_eq!(
        current.read(COMMIT).unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
    current = Lease::after(next, new.into(), releases.record());
    assert_eq!(old_producer.read(&mut [0])?, 0);
    releases.expect(&[COMMIT]);
    assert_eq!(
        current.read(next).unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
    drop(current);
    assert_eq!(new_producer.read(&mut [0])?, 0);
    releases.expect(&[COMMIT, next]);
    Ok(())
}

#[test]
fn producer_write_half_close_is_not_an_acquire() -> io::Result<()> {
    let releases = Releases::default();
    let (wait, producer) = UnixStream::pair()?;
    let lease = Lease::after(COMMIT, wait.into(), releases.record());
    producer.shutdown(std::net::Shutdown::Write)?;
    assert_eq!(
        lease.read(COMMIT).unwrap_err().kind(),
        ErrorKind::BrokenPipe
    );
    drop(lease);
    releases.expect(&[COMMIT]);
    Ok(())
}

#[test]
fn producer_hangup_is_not_an_acquire() -> io::Result<()> {
    let releases = Releases::default();
    let (wait, producer) = UnixStream::pair()?;
    let lease = Lease::after(COMMIT, wait.into(), releases.record());
    drop(producer);
    assert_eq!(
        lease.read(COMMIT).unwrap_err().kind(),
        ErrorKind::BrokenPipe
    );
    drop(lease);
    releases.expect(&[COMMIT]);
    Ok(())
}

#[test]
fn disconnect_waits_for_both_replacements_and_capture() -> io::Result<()> {
    let releases = Releases::default();
    let lease = Lease::ready(COMMIT, releases.record());
    let mut left = Scanout::new(LEFT);
    let mut right = Scanout::new(RIGHT);
    let texture = lease.read(COMMIT)?;
    let gpu = texture.clone();
    let capture = lease.read(COMMIT)?;
    left.submit(flip(LEFT, 1), Some(lease.read(COMMIT)?))?;
    right.submit(flip(RIGHT, 1), Some(lease.read(COMMIT)?))?;
    drop((texture, lease));
    left.flipped(flip(LEFT, 1))?;
    right.flipped(flip(RIGHT, 1))?;
    drop(gpu);
    left.submit(flip(LEFT, 2), None)?;
    left.flipped(flip(LEFT, 2))?;
    right.submit(flip(RIGHT, 2), None)?;
    releases.expect(&[]);
    drop(capture);
    releases.expect(&[]);
    right.flipped(flip(RIGHT, 2))?;
    assert!(right.flipped(flip(RIGHT, 2)).is_err());
    releases.expect(&[COMMIT]);
    Ok(())
}

#[test]
fn reuse_across_flips_preserves_the_last_gpu_read() -> io::Result<()> {
    let releases = Releases::default();
    let mut output = Scanout::new(LEFT);
    let lease = Lease::ready(COMMIT, releases.record());
    let scanout = lease.read(COMMIT)?;
    let gpu = lease.read(COMMIT)?;
    output.submit(flip(LEFT, 1), Some(scanout.clone()))?;
    output.flipped(flip(LEFT, 1))?;
    output.submit(flip(LEFT, 2), Some(scanout))?;
    drop(lease);
    output.flipped(flip(LEFT, 2))?;
    output.submit(flip(LEFT, 3), None)?;
    output.flipped(flip(LEFT, 3))?;
    releases.expect(&[]);
    drop(gpu);
    releases.expect(&[COMMIT]);
    Ok(())
}

#[test]
fn failed_and_stale_flips_cannot_retire_the_active_buffer() -> io::Result<()> {
    let releases = Releases::default();
    let mut output = Scanout::new(LEFT);
    let first = Lease::ready(COMMIT, releases.record());
    let next = Commit {
        serial: 11,
        ..COMMIT
    };
    let second = Lease::ready(next, releases.record());
    let old = Output {
        generation: 11,
        ..LEFT
    };
    output.submit(flip(LEFT, 1), Some(first.read(COMMIT)?))?;
    output.flipped(flip(LEFT, 1))?;
    assert!(
        output
            .submit(flip(old, 2), Some(first.read(COMMIT)?))
            .is_err()
    );
    drop(first);
    output.submit(flip(LEFT, 2), Some(second.read(next)?))?;
    drop(second);
    assert!(output.failed(flip(RIGHT, 2)).is_err());
    assert!(output.flipped(flip(old, 2)).is_err());
    assert!(output.flipped(flip(LEFT, 1)).is_err());
    assert!(output.submit(flip(LEFT, 3), None).is_err());
    releases.expect(&[]);
    output.failed(flip(LEFT, 2))?;
    releases.expect(&[next]);
    assert!(output.submit(flip(LEFT, 2), None).is_err());
    output.submit(flip(LEFT, 3), None)?;
    output.flipped(flip(LEFT, 3))?;
    releases.expect(&[next, COMMIT]);
    Ok(())
}

#[test]
fn rejected_submission_drops_only_its_reservation() -> io::Result<()> {
    let releases = Releases::default();
    let stale = Commit { epoch: 6, ..COMMIT };
    let lease = Lease::ready(stale, releases.record());
    let gpu = lease.read(stale)?;
    let mut output = Scanout::new(LEFT);
    assert!(
        output
            .submit(flip(LEFT, 1), Some(lease.read(stale)?))
            .is_err()
    );
    drop(lease);
    releases.expect(&[]);
    drop(gpu);
    releases.expect(&[stale]);
    Ok(())
}

#[test]
fn explicit_import_rejects_non_fences_before_a_buffer_is_attached() -> io::Result<()> {
    let (receiver, producer) = UnixStream::pair()?;
    assert!(SyncFile::import(receiver.try_clone()?.into()).is_err());
    producer.shutdown(std::net::Shutdown::Write)?;
    assert!(SyncFile::import(receiver.into()).is_err());

    let (receiver, mut producer) = UnixStream::pair()?;
    producer.write_all(&[1])?;
    assert!(SyncFile::import(receiver.into()).is_err());
    Ok(())
}

#[test]
fn ordinary_readable_files_are_not_dma_bufs_sync_files_or_timelines() -> io::Result<()> {
    let (socket, mut peer) = UnixStream::pair()?;
    peer.write_all(&[1])?;
    let device = Rc::new(std::os::fd::OwnedFd::from(socket.try_clone()?));
    assert!(Timeline::import(device.clone(), socket.try_clone()?.into()).is_err());
    assert!(Lease::implicit(COMMIT, socket.try_clone()?.into(), |_, _| panic!()).is_err());
    let result = Lease::sync_file(
        COMMIT,
        socket.try_clone()?.into(),
        socket.into(),
        device,
        |_, _| panic!(),
    );
    assert!(result.is_err());
    Ok(())
}
