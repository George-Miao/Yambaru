use std::io::{Read, Write};
use std::os::unix::fs::FileExt;
use std::os::unix::net::UnixStream;

use super::*;
use crate::Format;
use crate::dmabuf::snapshot::staging;

#[test]
fn streaming_lease() {
    if !is_x86_feature_detected!("sse4.1") {
        return;
    }
    if std::env::var_os("YAMBARU_COPY_CHILD").is_some() {
        reader::run().unwrap();
        return;
    }

    // Unaligned destination rows with a vector tail, source padding and no
    // trailing padding on the last row. Neither prefix nor holes are pixels.
    let layout = Layout {
        size: [131, 512],
        offset: 16,
        stride: 544,
        format: Format::Xrgb8888,
    };
    let mut source = staging().unwrap();
    let mut reference = Vec::new();
    source.write_all(&[0xff; 16]).unwrap();
    for y in 0..512 {
        let row: [u8; 524] = std::array::from_fn(|x| (x + y) as u8);
        if y != 0 {
            source.write_all(&[0xff; 20]).unwrap();
        }
        source.write_all(&row).unwrap();
        reference.extend_from_slice(&row);
    }
    let pool = Pool::default();
    let copy = || {
        let mut slot = pool.checkout(layout).unwrap();
        let reader = slot.prepare()?.unwrap();
        let plane = Source::new(source.as_fd().try_clone_to_owned().unwrap());
        let (_, complete) = slot.transfer(reader, plane, layout)?;
        Ok::<_, io::Error>(complete.unwrap())
    };
    let first = copy().unwrap();
    assert!(first.bytes() == reference);
    source.write_all_at(&[0x32; 524], 16).unwrap();
    let second = copy().unwrap();
    assert!(pool.checkout(layout).is_none());
    assert!(first.bytes() == reference);
    reference[..524].fill(0x32);
    assert!(second.bytes() == reference);
    drop(first);

    // A dead socket before handoff leaves the original, readable descriptor
    // for the kernel copy. No previous staging bytes are published instead.
    let mut slot = pool.checkout(layout).unwrap();
    let reader = slot.prepare().unwrap().unwrap();
    rustix::net::shutdown(&reader.control, rustix::net::Shutdown::Both).unwrap();
    let plane = Source::new(source.as_fd().try_clone_to_owned().unwrap());
    let (plane, completed) = slot.transfer(reader, plane, layout).unwrap();
    assert!(completed.is_none());
    let mut row = [0; 524];
    std::fs::File::from(plane.fd.try_clone().unwrap())
        .read_exact_at(&mut row, 16)
        .unwrap();
    assert_eq!(row, [0x32; 524]);
    drop(copy().unwrap());

    // The first staging area is warm. A truncated later row must not
    // publish the old tail, crash the compositor or poison the next copy.
    source.set_len(4096).unwrap();
    assert!(copy().is_err());
    assert!(second.bytes() == reference);
    source.set_len(16 + 511 * 544 + 524).unwrap();
    let retry = copy().unwrap();
    assert_eq!(&retry.bytes()[..524], &[0x32; 524]);
    assert!(retry.bytes()[524 * 8..].iter().all(|&x| x == 0));
    assert!(second.bytes() == reference);

    // Neither snapshot keeps a reader alive, even when both slots are warm.
    drop(retry);
    drop(pool);
    assert_eq!(second.entry.strong_count(), 0);
    assert!(second.bytes() == reference);
}

#[test]
fn stopped_reader_cannot_hold_the_source_or_publish_a_frame() {
    if std::env::var_os("YAMBARU_STOP_READER").is_some() {
        let _source = reader::receive(&io::stdin(), &mut [0; 16]).unwrap();
        // SAFETY: Stop just this disposable helper after accepting the fd.
        unsafe { libc::raise(libc::SIGSTOP) };
        return;
    }
    let layout = Layout {
        size: [256, 256],
        offset: 0,
        stride: 1024,
        format: Format::Xrgb8888,
    };
    let pool = Pool::default();
    let slot = pool.checkout(layout).unwrap();
    let (control, child) = socketpair(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )
    .unwrap();
    let mut command = Command::new("/proc/self/exe");
    command.env_clear().env("YAMBARU_STOP_READER", "1").stdin(child)
        .stdout(Stdio::null()).stderr(Stdio::null())
        .args(["--exact", "dmabuf::snapshot::stream::tests::stopped_reader_cannot_hold_the_source_or_publish_a_frame"]);
    let stage = staging().unwrap();
    stage.set_len(slot.length as _).unwrap();
    let reader = Reader {
        process: Process::start(command).unwrap(),
        control,
        data: Arc::new(super::super::map(stage.as_fd(), slot.length).unwrap()),
    };
    // EOF proves both the reaper and the stopped child lost their copies.
    let (mut observer, fd) = UnixStream::pair().unwrap();
    observer
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let error = slot
        .transfer(reader, Source::new(fd.into()), layout)
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert_eq!(observer.read(&mut [0]).unwrap(), 0);
}

#[test]
fn cancelling_the_pool_interrupts_a_pending_reply() {
    let pool = Pool::default();
    let layout = Layout {
        size: [256, 256],
        offset: 0,
        stride: 1024,
        format: Format::Xrgb8888,
    };
    let slot = pool.checkout(layout).unwrap();
    let (control, _peer) = socketpair(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )
    .unwrap();
    drop(pool);
    assert_eq!(
        slot.wait(&control).unwrap_err().kind(),
        io::ErrorKind::Interrupted
    );
}

#[test]
fn auto_reaped_children_use_the_kernel_copy() {
    if std::env::var_os("YAMBARU_REAP_TEST").is_none() {
        let child = Command::new("/proc/self/exe")
            .args([
                "--exact",
                "dmabuf::snapshot::stream::tests::auto_reaped_children_use_the_kernel_copy",
            ])
            .env("YAMBARU_REAP_TEST", "1")
            .status()
            .unwrap();
        assert!(child.success());
        return;
    }

    // SAFETY: Only this one-test subprocess changes the global disposition.
    // Each action specifies a special handler, an empty mask and valid flags.
    for (handler, flags) in [(libc::SIG_IGN, 0), (libc::SIG_DFL, libc::SA_NOCLDWAIT)] {
        unsafe {
            let mut action = std::mem::zeroed::<libc::sigaction>();
            action.sa_sigaction = handler;
            action.sa_flags = flags;
            assert_eq!(libc::sigemptyset(&mut action.sa_mask), 0);
            assert_eq!(
                libc::sigaction(libc::SIGCHLD, &action, std::ptr::null_mut()),
                0
            );
        }
        let mut command = Command::new("/proc/self/exe");
        command.arg("--help").stdout(Stdio::null());
        assert_eq!(
            Process::start(command).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
        let pool = Pool::default();
        let layout = Layout {
            size: [256, 256],
            offset: 0,
            stride: 1024,
            format: Format::Xrgb8888,
        };
        let mut slot = pool.checkout(layout).unwrap();
        assert!(slot.prepare().unwrap().is_none());
    }
}
