use std::io::{self, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use memmap2::MmapOptions;
use rustix::fs::fcntl_add_seals;
use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, recv, recvmsg, send, sendmsg,
};
use rustix::process::{Signal, set_parent_process_death_signal};

use super::{CAPACITY, SEALS, Slot};
use crate::dmabuf::client::MAX_BUFFER;
use crate::dmabuf::snapshot::{map, staging};
use crate::{Format, Layout};

fn transfer(control: &impl AsFd, fd: BorrowedFd<'_>, data: &[u8]) -> io::Result<()> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut message = SendAncillaryBuffer::new(&mut space);
    let rights = [fd];
    assert!(message.push(SendAncillaryMessage::ScmRights(&rights)));
    if sendmsg(
        control,
        &[IoSlice::new(data)],
        &mut message,
        SendFlags::NOSIGNAL | SendFlags::DONTWAIT,
    )? != data.len()
    {
        return Err(io::ErrorKind::WriteZero.into());
    }
    Ok(())
}

pub(super) fn receive(control: &impl AsFd, data: &mut [u8]) -> io::Result<OwnedFd> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut message = RecvAncillaryBuffer::new(&mut space);
    let result = recvmsg(
        control,
        &mut [IoSliceMut::new(data)],
        &mut message,
        RecvFlags::CMSG_CLOEXEC,
    )?;
    if result.bytes != data.len() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let Some(RecvAncillaryMessage::ScmRights(mut fds)) = message.drain().next() else {
        return Err(io::ErrorKind::InvalidData.into());
    };
    fds.next().ok_or(io::ErrorKind::InvalidData.into())
}

pub(super) fn request(control: &OwnedFd, fd: BorrowedFd<'_>, layout: Layout) -> io::Result<()> {
    let [w, h] = layout.size;
    let header = [w, h, layout.offset, layout.stride].map(u32::to_ne_bytes);
    transfer(control, fd, header.as_flattened())
}

pub(super) fn completed(slot: &Slot, control: &OwnedFd) -> io::Result<()> {
    slot.wait(control)?;
    let mut reply = [0];
    let (_, n) = recv(control, &mut reply[..], RecvFlags::empty())?;
    if n != 1 || reply != [1] {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(())
}

extern "C" fn fault(_: libc::c_int) {
    // SAFETY: Only the isolated reader handles SIGBUS. No unwinding, core
    // dump, or completion message if the exporter revokes a page.
    unsafe { libc::_exit(1) }
}

pub(super) fn run() -> io::Result<()> {
    // Even a stopped helper must disappear with its supervising thread.
    // If it died before this point, the initial socket send will fail.
    set_parent_process_death_signal(Some(Signal::KILL))?;
    // SAFETY: This single-purpose process has no other signal guard.
    if unsafe { libc::signal(libc::SIGBUS, fault as *const () as libc::sighandler_t) }
        == libc::SIG_ERR
    {
        return Err(io::Error::last_os_error());
    }
    let socket = io::stdin();
    let stage = staging()?;
    stage.set_len(CAPACITY as u64)?;
    let data = MmapOptions::new().map_raw(&stage)?;
    fcntl_add_seals(&stage, SEALS)?;
    transfer(&socket, stage.as_fd(), &[1])?;
    drop(stage);
    loop {
        let mut header = [[0; 4]; 4];
        let fd = receive(&socket, header.as_flattened_mut())?;
        let [w, h, offset, stride] = header.map(u32::from_ne_bytes);
        let layout = Layout {
            size: [w, h],
            offset,
            stride,
            format: Format::Xrgb8888,
        };
        layout
            .validate(MAX_BUFFER)
            .map_err(|_| io::ErrorKind::InvalidData)?;
        let [row, height, pitch] = [(w * 4) as usize, h as usize, stride as usize];
        if row * height > CAPACITY || !(offset | stride).is_multiple_of(16) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        {
            let source = map(fd.as_fd(), offset as usize + (height - 1) * pitch + row)?;
            // SAFETY: Both ranges are bounded above, disjoint and live. The
            // source starts each row on a 16-byte boundary. Entry checked
            // SSE4.1. Only the reader can write this private staging file.
            unsafe {
                copy(
                    source.as_ptr().add(offset as usize),
                    data.as_mut_ptr(),
                    row,
                    height,
                    pitch,
                )
            };
        }
        drop(fd);
        send(&socket, &[1], SendFlags::NOSIGNAL)?;
    }
}

#[target_feature(enable = "sse4.1")]
unsafe fn copy(src: *const u8, dst: *mut u8, width: usize, height: usize, stride: usize) {
    use std::arch::x86_64::{_mm_mfence, _mm_storeu_si128, _mm_stream_load_si128};

    // SAFETY: The caller validated both complete ranges. Group four streaming
    // reads per cache line and skip padding. The last row can end directly at
    // the end of the allocation. Never form a slice into producer memory.
    unsafe {
        _mm_mfence();
        for y in 0..height {
            let mut src = src.add(y * stride);
            let mut dst = dst.add(y * width);
            for _ in 0..width / 64 {
                let a = _mm_stream_load_si128(src.cast());
                let b = _mm_stream_load_si128(src.add(16).cast());
                let c = _mm_stream_load_si128(src.add(32).cast());
                let d = _mm_stream_load_si128(src.add(48).cast());
                _mm_storeu_si128(dst.cast(), a);
                _mm_storeu_si128(dst.add(16).cast(), b);
                _mm_storeu_si128(dst.add(32).cast(), c);
                _mm_storeu_si128(dst.add(48).cast(), d);
                src = src.add(64);
                dst = dst.add(64);
            }
            src.copy_to_nonoverlapping(dst, width % 64);
        }
        _mm_mfence();
    }
}
