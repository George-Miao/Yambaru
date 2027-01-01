use std::io;
use std::time::Duration;

use smithay::output::Mode;

use super::cast;

#[cfg(test)]
mod tests;

/// A fixed, unscaled desktop output. Local still capture is off by default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VirtualDisplay {
    size: (i32, i32),
    refresh_mhz: u32,
    capture: bool,
}

impl VirtualDisplay {
    /// Validate the mode before allocating a display or capture image.
    ///
    /// Each side must be 64 to 8192 pixels, at most 16,777,216 pixels
    /// in total. Refresh must be between 1000 and 240000 millihertz.
    pub fn new(width: i32, height: i32, refresh_mhz: u32) -> io::Result<Self> {
        if width < 64 || height < 64 || !cast::valid_size(width, height) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "virtual output must be 64..=8192 pixels per side and at most 16777216 pixels",
            ));
        }
        if !(1_000..=240_000).contains(&refresh_mhz) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "virtual output refresh must be 1000..=240000 mHz",
            ));
        }
        Ok(Self {
            size: (width, height),
            refresh_mhz,
            capture: false,
        })
    }

    /// Permit operator-requested local screenshots, never client capture.
    #[must_use]
    pub fn allow_capture(mut self) -> Self {
        self.capture = true;
        self
    }

    pub fn capture_enabled(self) -> bool {
        self.capture
    }

    pub(super) fn mode(self) -> Mode {
        Mode {
            size: self.size.into(),
            refresh: self.refresh_mhz as i32,
        }
    }

    pub(super) fn interval(self) -> Duration {
        Duration::from_nanos(1_000_000_000_000 / u64::from(self.refresh_mhz))
    }
}
