use std::collections::BTreeMap;
use std::io;

use yambaru_color::Target;
use yambaru_kms::SignalPolicy;

use super::Session;

/// Display policy is selected once per connector generation, never per window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OutputConfig {
    pub mode: SignalPolicy,
    pub white_nits: u16,
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            mode: SignalPolicy::Sdr,
            white_nits: Target::SDR.white(),
        }
    }
}

#[derive(Debug, Default)]
pub struct GraphicsConfig {
    pub outputs: BTreeMap<String, OutputConfig>,
}

impl Session {
    /// Install before the first native dispatch. A new display policy requires
    /// a new session, even when all outputs are temporarily unplugged.
    pub fn configure_graphics(&mut self, config: GraphicsConfig) -> io::Result<()> {
        for output in config.outputs.values() {
            Target::capture(output.white_nits)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        }
        if self.native.as_ref().is_some_and(|native| native.started())
            && config.outputs != self.state.graphics.outputs
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "output policy cannot change during a native session",
            ));
        }
        self.state.graphics = config;
        Ok(())
    }
}
