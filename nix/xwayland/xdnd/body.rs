use std::io::{self, ErrorKind, Read};
use std::os::fd::{AsFd, BorrowedFd};

use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use smithay_client_toolkit::data_device_manager::ReadPipe;

pub(super) struct Body {
    pipe: ReadPipe,
    limit: usize,
    bytes: Vec<u8>,
}

impl Body {
    pub(super) fn new(pipe: ReadPipe, limit: usize) -> io::Result<Self> {
        let flags = fcntl_getfl(&pipe)?;
        fcntl_setfl(&pipe, flags | OFlags::NONBLOCK)?;
        Ok(Self {
            pipe,
            limit: limit.min(64 * 1024),
            bytes: Vec::new(),
        })
    }

    pub(super) fn read(&mut self) -> io::Result<Option<&[u8]>> {
        // Probe one byte past the limit so a full body still needs a real EOF.
        // read_to_end retains the bytes it appended before WouldBlock.
        let remaining = self.limit + 1 - self.bytes.len();
        let mut reader = self.pipe.by_ref().take(remaining as u64);
        match reader.read_to_end(&mut self.bytes) {
            Ok(_) if self.bytes.is_empty() || self.bytes.len() > self.limit => {
                Err(ErrorKind::InvalidData.into())
            }
            Ok(_) => Ok(Some(&self.bytes)),
            Err(err) if err.kind() == ErrorKind::WouldBlock => Ok(None),
            Err(err) => Err(err),
        }
    }
}

impl AsFd for Body {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.pipe.as_fd()
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, ErrorKind, Write};
    use std::os::fd::OwnedFd;
    use std::os::unix::net::UnixStream;

    use rustix::fs::{OFlags, fcntl_getfl};
    use rustix::io::{Errno, read};
    use smithay_client_toolkit::data_device_manager::ReadPipe;

    use super::Body;

    fn pair(limit: usize) -> io::Result<(Body, UnixStream)> {
        let (reader, writer) = UnixStream::pair()?;
        let flags = fcntl_getfl(&writer)?;
        let body = Body::new(ReadPipe::from(OwnedFd::from(reader)), limit)?;
        assert!(fcntl_getfl(&body)?.contains(OFlags::NONBLOCK));
        assert_eq!(fcntl_getfl(&writer)?, flags);
        writer.set_nonblocking(true)?;
        Ok((body, writer))
    }

    #[test]
    fn drains_partial_writes_without_publishing_them() -> io::Result<()> {
        let (mut body, mut writer) = pair(32)?;
        assert_eq!(body.read()?, None);
        writer.write_all(b"a\0\xff")?;
        assert_eq!(body.read()?, None);
        assert_eq!(read(&body, &mut [0]), Err(Errno::AGAIN));
        writer.write_all(b"b\r\n")?;
        drop(writer);
        assert_eq!(body.read()?, Some(b"a\0\xffb\r\n".as_slice()));
        Ok(())
    }

    #[test]
    fn waits_for_eof_at_exact_limit() -> io::Result<()> {
        let (mut body, mut writer) = pair(4)?;
        writer.write_all(b"abcd")?;
        assert_eq!(body.read()?, None);
        drop(writer);
        assert_eq!(body.read()?, Some(b"abcd".as_slice()));
        Ok(())
    }

    #[test]
    fn rejects_empty_body() -> io::Result<()> {
        let (mut body, writer) = pair(4)?;
        drop(writer);
        assert_eq!(body.read().unwrap_err().kind(), ErrorKind::InvalidData);
        Ok(())
    }

    #[test]
    fn rejects_excess_before_eof() -> io::Result<()> {
        let (mut body, mut writer) = pair(4)?;
        writer.write_all(b"abcde")?;
        assert_eq!(body.read().unwrap_err().kind(), ErrorKind::InvalidData);
        Ok(())
    }

    #[test]
    fn rejects_late_byte_at_hard_cap() -> io::Result<()> {
        let (mut body, mut writer) = pair(usize::MAX)?;
        for _ in 0..64 {
            writer.write_all(&[0xab; 1024])?;
            assert_eq!(body.read()?, None);
        }
        writer.write_all(b"x")?;
        assert_eq!(body.read().unwrap_err().kind(), ErrorKind::InvalidData);
        Ok(())
    }
}
