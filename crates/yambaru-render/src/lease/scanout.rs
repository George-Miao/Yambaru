use std::io;

use super::Read;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Output {
    pub epoch: u64,
    pub connector: u64,
    pub generation: u64,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Flip {
    pub output: Output,
    pub serial: u64,
}

/// Client-buffer reads for one output incarnation. Keep this slot alive until
/// the device has confirmed a replacement, disable or loss of scanout access.
#[derive(Debug)]
pub struct Scanout {
    output: Output,
    last: Option<u64>,
    pending: Option<Option<Read>>,
    active: Option<Read>,
}

impl Scanout {
    pub fn new(output: Output) -> Self {
        Self {
            output,
            last: None,
            pending: None,
            active: None,
        }
    }

    /// Reserve before the atomic commit. `None` means a composed replacement
    /// or disable; it still requires confirmation to retire the active read.
    pub fn submit(&mut self, flip: Flip, read: Option<Read>) -> io::Result<()> {
        if flip.output != self.output
            || self.last.is_some_and(|serial| flip.serial <= serial)
            || read
                .as_ref()
                .is_some_and(|r| r.commit().epoch != self.output.epoch)
        {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "stale scanout"));
        }
        if self.pending.is_some() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        self.last = Some(flip.serial);
        self.pending = Some(read);
        Ok(())
    }

    /// KMS rejected this submission. The previous scanout is still active.
    pub fn failed(&mut self, flip: Flip) -> io::Result<()> {
        self.finish(flip)?;
        Ok(())
    }

    /// Only a matching flip replaces the previous scanout. The new buffer is
    /// *not* retired by the event that puts it on screen.
    pub fn flipped(&mut self, flip: Flip) -> io::Result<()> {
        self.active = self.finish(flip)?;
        Ok(())
    }

    fn finish(&mut self, flip: Flip) -> io::Result<Option<Read>> {
        if self.output == flip.output
            && self.last == Some(flip.serial)
            && let Some(read) = self.pending.take()
        {
            return Ok(read);
        }
        Err(io::Error::new(io::ErrorKind::InvalidInput, "stale flip"))
    }
}
