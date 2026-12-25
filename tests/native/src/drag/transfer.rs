use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, OwnedFd};

use rustix::pipe::{PipeFlags, pipe_with};
use wayland_client::protocol::wl_data_offer::WlDataOffer;

pub(super) const MIME: &str = "text/uri-list";
const PAYLOAD: &[u8] = b"file:///tmp/yambaru.txt\r\n";

pub(super) fn send(mime: &str, fd: OwnedFd) -> io::Result<()> {
    if mime != MIME {
        return Err(io::Error::other("unexpected drag MIME type"));
    }
    File::from(fd).write_all(PAYLOAD)
}

pub(super) struct Transfer {
    pub offer: WlDataOffer,
    pub pipe: File,
    buf: [u8; PAYLOAD.len() + 1],
    len: usize,
}

impl Transfer {
    pub fn request(offer: WlDataOffer) -> io::Result<Self> {
        let (reader, writer) = pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK)?;
        offer.receive(MIME.into(), writer.as_fd());
        Ok(Self {
            offer,
            pipe: reader.into(),
            buf: [0; PAYLOAD.len() + 1],
            len: 0,
        })
    }

    // Wait for EOF even at the expected length: duplicate or trailing data
    // must never be counted as a successful single-URI drop.
    pub fn receive(&mut self) -> io::Result<Option<&str>> {
        read_uri(&mut self.pipe, &mut self.buf, &mut self.len)
    }
}

fn read_uri<'a>(
    pipe: &mut impl Read,
    buf: &'a mut [u8],
    len: &mut usize,
) -> io::Result<Option<&'a str>> {
    loop {
        match pipe.read(&mut buf[*len..]) {
            Ok(0) if &buf[..*len] == PAYLOAD => {
                let uri = str::from_utf8(&buf[..*len - 2]).map_err(io::Error::other)?;
                return Ok(Some(uri));
            }
            Ok(0) => return Err(io::Error::other("incorrect URI payload")),
            Ok(n) => *len += n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn receive_requires_one_complete_uri_and_eof() -> io::Result<()> {
        let (reader, writer) = pipe_with(PipeFlags::NONBLOCK)?;
        let (mut reader, mut writer) = (File::from(reader), File::from(writer));
        let mut buf = [0; PAYLOAD.len() + 1];
        let mut len = 0;
        writer.write_all(b"file:///tmp/")?;
        assert_eq!(read_uri(&mut reader, &mut buf, &mut len)?, None);
        writer.write_all(b"yambaru.txt\r\n")?;
        assert_eq!(read_uri(&mut reader, &mut buf, &mut len)?, None);
        drop(writer);
        assert_eq!(
            read_uri(&mut reader, &mut buf, &mut len)?,
            Some("file:///tmp/yambaru.txt")
        );
        for mut bad in [
            b"file:///tmp/".as_slice(),
            b"file:///tmp/yambaru.txt\r\nmore",
        ] {
            assert!(read_uri(&mut bad, &mut buf, &mut 0).is_err());
        }
        Ok(())
    }
}
