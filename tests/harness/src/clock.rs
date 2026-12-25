use std::io;

/// A manual clock starting at zero. Events at the same instant retain caller
/// order.
#[derive(Debug, Default)]
pub struct Clock {
    now_us: u64,
}

impl Clock {
    pub fn now_us(&self) -> u64 {
        self.now_us
    }

    /// Reject a backwards jump without changing the clock.
    pub fn advance_to(&mut self, time_us: u64) -> io::Result<()> {
        if time_us < self.now_us {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "timestamp precedes the manual clock",
            ));
        }
        self.now_us = time_us;
        Ok(())
    }
}
