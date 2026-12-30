use std::io::{self, ErrorKind, Write};
use std::os::fd::{AsFd, BorrowedFd};

use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use smithay_client_toolkit::data_device_manager::WritePipe;

pub(super) struct Writer {
    pipe: WritePipe,
    offset: usize,
}

impl Writer {
    pub(super) fn new(pipe: WritePipe) -> io::Result<Self> {
        let flags = fcntl_getfl(&pipe)?;
        fcntl_setfl(&pipe, flags | OFlags::NONBLOCK)?;
        Ok(Self { pipe, offset: 0 })
    }

    // The owner retains the full property across writable notifications.
    pub(super) fn progress(&mut self, bytes: &[u8]) -> io::Result<bool> {
        if bytes.is_empty() || bytes.len() > 64 * 1024 {
            return Err(ErrorKind::InvalidData.into());
        }
        while self.offset < bytes.len() {
            match self.pipe.write(&bytes[self.offset..]) {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(n) => self.offset += n,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) if err.kind() == ErrorKind::WouldBlock => return Ok(false),
                Err(err) => return Err(err),
            }
        }
        Ok(true)
    }
}

impl AsFd for Writer {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.pipe.as_fd()
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, ErrorKind, Read};
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;

    use rustix::fs::{OFlags, fcntl_getfl};
    use rustix::net::sockopt::set_socket_send_buffer_size;
    use smithay_client_toolkit::data_device_manager::WritePipe;

    use super::Writer;

    fn pair() -> io::Result<(Writer, UnixStream)> {
        let (sender, reader) = UnixStream::pair()?;
        reader.set_nonblocking(true)?;
        let writer = Writer::new(WritePipe::from(OwnedFd::from(sender)))?;
        assert!(fcntl_getfl(&writer)?.contains(OFlags::NONBLOCK));
        Ok((writer, reader))
    }

    #[test]
    fn resumes_partial_writes_until_exact_limit_then_eof() -> io::Result<()> {
        let (mut writer, mut reader) = pair()?;
        set_socket_send_buffer_size(&writer, 4096)?;
        let bytes: Vec<_> = (0..=u16::MAX).map(|i| (i % 251) as u8).collect();
        let mut received = Vec::new();
        assert!(!writer.progress(&bytes)?);
        loop {
            assert!(!writer.progress(&bytes)?);
            let before = received.len();
            let err = reader.read_to_end(&mut received).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::WouldBlock);
            assert!(before < received.len() && received.len() < bytes.len());
            if writer.progress(&bytes)? {
                break;
            }
        }
        drop(writer);
        reader.read_to_end(&mut received)?;
        assert_eq!(received, bytes);
        Ok(())
    }

    #[test]
    fn reports_disconnected_reader() -> io::Result<()> {
        let (mut writer, reader) = pair()?;
        drop(reader);
        let err = writer.progress(b"x").unwrap_err();
        assert_eq!(err.kind(), ErrorKind::BrokenPipe);
        Ok(())
    }

    #[test]
    fn rejects_empty_and_oversized_properties_without_writing() -> io::Result<()> {
        for bytes in [&[][..], &[0; 64 * 1024 + 1][..]] {
            let (mut writer, mut reader) = pair()?;
            let err = writer.progress(bytes).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::InvalidData);
            drop(writer);
            assert_eq!(reader.read(&mut [0])?, 0);
        }
        Ok(())
    }
}
