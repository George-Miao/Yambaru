use std::collections::BTreeMap;
use std::io;

use yambaru_color::Target;
use yambaru_kms::SignalPolicy;

use yambaru_render::effects::Program;

use super::{Session, State};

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
    pub private_apps: Vec<String>,
    pub effect: Option<Program>,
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
        if let Some(gpu) = &mut self.gpu {
            if let Some(program) = &config.effect {
                self.state
                    .buffers
                    .renderer()
                    .install(program)
                    .map_err(io::Error::other)?;
            }
            // A failed validation or pipeline creation above leaves both the
            // old display graph and the active permission snapshot intact.
            gpu.revoke(None);
            if self.state.graphics.effect.is_some() || config.effect.is_some() {
                gpu.invalidate(&mut self.state);
            }
        }
        self.state.graphics = config;
        Ok(())
    }
}

impl State {
    pub(super) fn effect_clock(&self) -> Option<f32> {
        self.graphics.effect.as_ref()?;
        #[cfg(feature = "test-input")]
        if let Some(ms) = self.effect_time {
            return Some((ms % 86_400_000) as f32 / 1000.);
        }
        Some((self.started.elapsed().as_secs_f64() % 86_400.) as f32)
    }

    pub(super) fn animating(&self) -> bool {
        #[cfg(feature = "test-input")]
        if self.effect_time.is_some() {
            return false;
        }
        self.graphics.effect.is_some()
    }
}

#[cfg(feature = "test-input")]
impl Session {
    pub(super) fn fixture_time(&mut self, millis: u32) {
        if self.native.is_none() {
            self.state.effect_time = Some(millis);
            if let Some(gpu) = &mut self.gpu {
                gpu.invalidate(&mut self.state);
            }
        }
    }
}
