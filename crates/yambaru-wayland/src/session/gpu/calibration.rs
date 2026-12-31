//! A profile belongs to the connector, but its prepared table belongs to one
//! Vulkan device. Stage the entire set (including unplugged outputs) before
//! installing anything. Neither hotplug nor a failed reload can expose half
//! a set, and already admitted submissions keep their original tables.

use std::collections::BTreeMap;
use std::io;

use smithay::output::Output;
use yambaru_render::{DisplayCalibration, Renderer};

use super::{Pipeline, State};
use crate::GraphicsConfig;

#[derive(Default)]
pub(super) struct Profiles(BTreeMap<String, DisplayCalibration>);

impl Profiles {
    pub(super) fn prepare(&self, renderer: &Renderer, config: &GraphicsConfig) -> io::Result<Self> {
        let mut prepared = BTreeMap::new();
        for (name, output) in &config.outputs {
            let Some(profile) = output.calibration.as_ref() else {
                continue;
            };
            let resource = match self.0.get(name) {
                Some(current) if current.profile() == profile => current.clone(),
                _ => renderer
                    .prepare_calibration(profile)
                    .map_err(io::Error::other)?,
            };
            prepared.insert(name.clone(), resource);
        }
        Ok(Self(prepared))
    }

    pub(super) fn get(&self, output: &Output) -> Option<&DisplayCalibration> {
        if self.0.is_empty() {
            return None;
        }
        self.0.get(&output.name())
    }
}

impl Pipeline {
    pub(in crate::session) fn calibrate(
        &mut self,
        state: &mut State,
        config: &GraphicsConfig,
    ) -> io::Result<()> {
        let next = self.profiles.prepare(state.buffers.renderer(), config)?;
        if !self.profiles.0.is_empty() || !next.0.is_empty() {
            for head in &mut self.heads {
                let profile = next.get(&head.output);
                if profile.map(DisplayCalibration::profile)
                    == head.calibration.as_ref().map(DisplayCalibration::profile)
                {
                    continue;
                }
                head.calibration = profile.cloned();
                if head.destination.kind() == yambaru_color::Kind::Sdr {
                    // Covers use image comparison. Workspaces instead compare
                    // the profile on the last confirmed receipt, even if an
                    // older flip is outstanding now. No capture is revoked.
                    head.image = None;
                    state.dirty = true;
                }
            }
            self.profiles = next;
        }
        Ok(())
    }
}
