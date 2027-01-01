use std::collections::BTreeMap;
use std::io;

use smithay::utils::Transform;
use yambaru_color::{Calibration, Target, Temperature};
use yambaru_core::geometry::Scale;
use yambaru_kms::{RenderNode, SignalPolicy, VideoMode};
use yambaru_render::effects::{Program, WindowProgram};

use super::workspaces::valid_selector;
use super::{AppearanceRules, Background, SceneProfile, Session, State};

/// Counterclockwise rotation of desktop pixels in the scanout framebuffer.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct OutputRotation(pub(super) Transform);

impl OutputRotation {
    pub fn new(degrees: u16) -> Option<Self> {
        Some(Self(match degrees {
            0 => Transform::Normal,
            90 => Transform::_90,
            180 => Transform::_180,
            270 => Transform::_270,
            _ => return None,
        }))
    }

    pub fn degrees(self) -> u32 {
        self.0.degrees()
    }
}

/// Whether this connector may use adaptive refresh after a verified flip.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum VrrMode {
    #[default]
    Off,
    Always,
    Fullscreen,
}

/// Geometry is fixed per connector generation. Signal and presentation
/// policy can be reloaded without changing the display layout.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OutputConfig {
    pub mode: SignalPolicy,
    pub vrr: VrrMode,
    /// Allow an unchanged desktop buffer to replace the compositor's primary.
    pub direct_scanout: bool,
    /// Allow eligible direct flips to use the client's committed async hint.
    pub allow_tearing: bool,
    /// Exact advertised timing to try before the connector's normal mode.
    pub timing: Option<VideoMode>,
    pub rotation: OutputRotation,
    pub white_nits: u16,
    /// Post-composition display white point, separate from signal policy.
    pub temperature: Temperature,
    /// Validated RGB monitor profile. Applied only to SDR display pixels.
    pub calibration: Option<Calibration>,
    /// Physical pixels per logical pixel. Only the desktop permits a value
    /// other than 1×.
    pub scale: Scale,

    /// Exact source connector for a display-only desktop mirror.
    pub mirror_of: Option<String>,

    /// Additional protected app IDs for this mirror only.
    pub mirror_private_apps: Vec<String>,
}

#[derive(PartialEq)]
struct FixedOutput<'a> {
    timing: Option<VideoMode>,
    rotation: OutputRotation,
    scale: Scale,
    mirror_of: Option<&'a str>,
}

impl OutputConfig {
    fn fixed(&self) -> FixedOutput<'_> {
        FixedOutput {
            timing: self.timing,
            rotation: self.rotation,
            scale: self.scale,
            mirror_of: self.mirror_of.as_deref(),
        }
    }

    /// Construct a desktop output scale in 1/120 increments, from 1× to 3×.
    pub fn scale_120(units: u32) -> io::Result<Scale> {
        Scale::new(units)
            .filter(|_| (120..=360).contains(&units))
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "output scale must be 1 to 3")
            })
    }
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            mode: SignalPolicy::Sdr,
            vrr: VrrMode::Off,
            direct_scanout: false,
            allow_tearing: false,
            timing: None,
            rotation: OutputRotation::default(),
            white_nits: Target::SDR.white(),
            temperature: Temperature::NEUTRAL,
            calibration: None,
            scale: Scale::new(120).unwrap(),
            mirror_of: None,
            mirror_private_apps: Vec::new(),
        }
    }
}

#[derive(Debug, Default)]
pub struct GraphicsConfig {
    /// Optional startup-only Vulkan preference, independent of the KMS card.
    pub render_node: Option<RenderNode>,
    /// Offer eligible non-desktop connectors to ordinary Wayland clients.
    pub drm_lease: bool,
    pub outputs: BTreeMap<String, OutputConfig>,
    pub private_apps: Vec<String>,
    pub effect: Option<Program>,
}

impl GraphicsConfig {
    // An entry containing only live settings may appear or disappear.
    // Compare the effective fixed policy, including unplugged heads.
    fn fixed_outputs(&self) -> impl Iterator<Item = (&str, FixedOutput<'_>)> {
        let default = OutputConfig::default();
        self.outputs.iter().filter_map(move |(name, config)| {
            let fixed = config.fixed();
            (fixed != default.fixed()).then_some((name.as_str(), fixed))
        })
    }

    /// Validate presentation policies on the merged desktop profile and
    /// normalize exact, case-sensitive app IDs. Direct callers can also
    /// supply unordered lists at session startup or reload.
    pub fn prepare_desktop_outputs(&mut self) -> io::Result<()> {
        for (sink, output) in &self.outputs {
            if output.allow_tearing && (!output.direct_scanout || output.vrr != VrrMode::Off) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "allow_tearing requires direct_scanout enabled and VRR off",
                ));
            }
            let Some(source) = &output.mirror_of else {
                if !output.mirror_private_apps.is_empty() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "mirror_private_apps requires mirror_of",
                    ));
                }
                continue;
            };
            if !valid_selector(sink) || !valid_selector(source) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "mirror connectors require exact names of 1 to 255 bytes without controls",
                ));
            }
            // A source need not have settings. If it does, this also rules
            // out self-references and cycles without walking a graph.
            if self
                .outputs
                .get(source)
                .is_some_and(|o| o.mirror_of.is_some())
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "mirror_of cannot name another mirror or itself",
                ));
            }
            if output.scale.units() != 120
                || output.direct_scanout
                || output.vrr == VrrMode::Fullscreen
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "mirrors require scale 1, no direct_scanout and no fullscreen VRR",
                ));
            }
        }
        normalize_apps(&mut self.private_apps)?;
        for output in self.outputs.values_mut() {
            normalize_apps(&mut output.mirror_private_apps)?;
        }
        Ok(())
    }

    fn prepare_outputs(&mut self, desktop: bool, active: Option<&Self>) -> io::Result<()> {
        if desktop {
            self.prepare_desktop_outputs()?;
        } else if self.render_node.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "render node selection requires the native desktop",
            ));
        }
        for output in self.outputs.values() {
            OutputConfig::scale_120(output.scale.units())?;
            if !desktop && (output.mirror_of.is_some() || !output.mirror_private_apps.is_empty()) {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "output mirrors require the native desktop",
                ));
            }
            if !desktop && output.calibration.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "display calibration requires the native desktop",
                ));
            }
            if !desktop && (output.direct_scanout || output.allow_tearing) {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "direct scanout requires the native desktop",
                ));
            }
            if !desktop && output.vrr == VrrMode::Fullscreen {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "fullscreen VRR requires the native desktop",
                ));
            }
            if !desktop && output.timing.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "output timing requires the native desktop",
                ));
            }
            if !desktop && output.rotation != OutputRotation::default() {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "output rotation requires the native desktop",
                ));
            }
            if !desktop && output.scale.units() != 120 {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "output scaling requires the native desktop",
                ));
            }
            Target::capture(output.white_nits)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        }
        if active.is_some_and(|current| {
            self.drm_lease != current.drm_lease
                || self.render_node != current.render_node
                || self.fixed_outputs().ne(current.fixed_outputs())
        }) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "output policy cannot change during a native session",
            ));
        }
        Ok(())
    }
}

fn normalize_apps(apps: &mut Vec<String>) -> io::Result<()> {
    if apps.iter().any(|id| id.is_empty() || id.trim() != id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected exact protected app IDs",
        ));
    }
    if !apps.is_sorted_by(|a, b| a < b) {
        apps.sort_unstable();
        apps.dedup();
    }
    Ok(())
}

/// The hook is compiled off the session thread, alongside the panel program.
#[derive(Debug, Default)]
pub struct WindowConfig {
    pub profile: SceneProfile,
    pub appearance: AppearanceRules,
    pub hook: Option<WindowProgram>,
    pub background: Background,
}

enum Windows {
    Keep,
    Replace(Option<WindowConfig>),
}

impl Session {
    /// Permission interval for asynchronous exports. Compare at publication
    /// alongside `lock_revision`: restoring an earlier set is a new interval.
    pub fn privacy_revision(&self) -> u64 {
        self.state.privacy_revision
    }

    /// Set initial geometry before the first native dispatch. A new signal
    /// request is not confirmation: wait for the native output to settle.
    pub fn configure_graphics(&mut self, config: GraphicsConfig) -> io::Result<()> {
        self.install_graphics(config, Windows::Keep)
    }

    /// Apply one validated graphics transaction. Removing the profile disables
    /// styling and motion, without changing the running compositor's backend.
    pub fn configure_scene(
        &mut self,
        graphics: GraphicsConfig,
        windows: Option<WindowConfig>,
    ) -> io::Result<()> {
        if let Some(config) = &windows {
            config.profile.validate()?;
            if self.state.workspaces.is_none() {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "window scenes require a workspace session",
                ));
            }
            if self.gpu.is_none() && config.hook.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "window hooks require Vulkan",
                ));
            }
        }
        self.install_graphics(graphics, Windows::Replace(windows))
    }

    fn install_graphics(&mut self, mut config: GraphicsConfig, windows: Windows) -> io::Result<()> {
        let hook = match &windows {
            Windows::Keep => self.state.window_hook.as_ref(),
            Windows::Replace(next) => next.as_ref().and_then(|config| config.hook.as_ref()),
        };
        // The first output may arrive after configuration. Desktop policy
        // must be valid on either renderer and remain the same on reload.
        let desktop = self.state.desktop();
        if config.drm_lease && (!desktop || self.native.is_none()) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "DRM leasing requires the native desktop",
            ));
        }
        if desktop && (config.effect.is_some() || hook.is_some()) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the native desktop does not support shader hooks",
            ));
        }
        let active = self
            .native
            .as_ref()
            .filter(|native| native.started())
            .map(|_| &self.state.graphics);
        config.prepare_outputs(desktop, active)?;
        // Compare the actual compiled hooks. A reload may have rebuilt
        // identical programs just to change one connector's white point.
        let effects_changed =
            config.effect != self.state.graphics.effect || hook != self.state.window_hook.as_ref();
        if desktop {
            if let Some(gpu) = &mut self.gpu {
                gpu.calibrate(&mut self.state, &config)?;
            }
        } else if effects_changed && self.gpu.is_some() {
            self.state
                .buffers
                .renderer()
                .install_effects(config.effect.as_ref(), hook)
                .map_err(io::Error::other)?;
        }

        // No fallible work remains. Fence even a chooser with no grant yet,
        // before installing any part of the new scene.
        let privacy_changed = self.state.graphics.private_apps != config.private_apps;
        if privacy_changed {
            self.state.invalidate_mirrors();
            self.state.stop_sharing();
            self.state.privacy_revision += 1;
        }
        let scene_changed = if let Windows::Replace(next) = windows
            && self.state.workspaces.is_some()
        {
            let (profile, appearance, hook, background) = next
                .map(|config| {
                    (
                        Some(config.profile),
                        config.appearance,
                        config.hook,
                        config.background,
                    )
                })
                .unwrap_or_default();
            let changed = self.state.install_workspace_scene(profile, appearance);
            self.state.window_hook = hook;
            self.state.install_background(background);
            changed
        } else {
            false
        };
        if (privacy_changed || effects_changed || (!desktop && scene_changed))
            && let Some(gpu) = &mut self.gpu
        {
            gpu.revoke(None);
            if self.state.workspaces.is_some()
                || self.state.graphics.effect.is_some()
                || config.effect.is_some()
            {
                // Invalidate both shown and in-flight receipts. A late flip
                // can settle its resources, not authorize the next export.
                gpu.invalidate(&mut self.state);
            }
        }
        if let Some(native) = &mut self.native {
            native.update_outputs(&mut self.state, self.gpu.as_deref_mut(), &config);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn mirror(source: &str, apps: &[&str]) -> GraphicsConfig {
        GraphicsConfig {
            outputs: BTreeMap::from([(
                "Projector".into(),
                OutputConfig {
                    mirror_of: Some(source.into()),
                    mirror_private_apps: apps.iter().map(|id| (*id).to_owned()).collect(),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        }
    }

    #[test]
    fn lease_permission_cannot_be_changed_by_a_reload() {
        let mut config = GraphicsConfig {
            drm_lease: true,
            ..Default::default()
        };
        config.prepare_outputs(true, None).unwrap();
        let mut automatic = GraphicsConfig::default();
        assert_eq!(
            automatic
                .prepare_outputs(true, Some(&config))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            config
                .prepare_outputs(true, Some(&automatic))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn render_node_is_startup_only_even_with_no_connectors() {
        let preferred = || GraphicsConfig {
            render_node: Some("/dev/dri/renderD129".parse().unwrap()),
            ..Default::default()
        };
        let automatic = GraphicsConfig::default();
        let mut config = preferred();
        assert_eq!(
            config.prepare_outputs(false, None).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
        config.prepare_outputs(true, None).unwrap();
        config.prepare_outputs(true, Some(&preferred())).unwrap();
        assert!(config.prepare_outputs(true, Some(&automatic)).is_err());
        config.render_node = Some("/dev/dri/renderD128".parse().unwrap());
        assert!(config.prepare_outputs(true, Some(&preferred())).is_err());
        config.render_node = None;
        assert!(config.prepare_outputs(true, Some(&preferred())).is_err());
    }

    #[test]
    fn tearing_requires_fixed_refresh_and_an_eligible_desktop_policy() {
        let mut config = GraphicsConfig::default();
        let name = "DP-1";
        config.outputs.entry(name.into()).or_default().allow_tearing = true;
        assert_eq!(
            config.prepare_outputs(false, None).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
        assert_eq!(
            config.prepare_outputs(true, None).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        config.outputs.get_mut(name).unwrap().direct_scanout = true;
        for mode in [VrrMode::Always, VrrMode::Fullscreen] {
            config.outputs.get_mut(name).unwrap().vrr = mode;
            assert_eq!(
                config.prepare_outputs(true, None).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
        }
        config.outputs.get_mut(name).unwrap().vrr = VrrMode::Off;
        config
            .prepare_outputs(true, Some(&GraphicsConfig::default()))
            .unwrap();
        assert!(config.outputs[name].allow_tearing);
    }

    #[test]
    fn direct_mirror_policy_requires_desktop_and_an_independent_source() {
        let mut config = mirror("Panel", &["Chat"]);
        let error = config.prepare_outputs(false, None).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
        config.outputs.get_mut("Projector").unwrap().mirror_of = None;
        assert!(config.prepare_outputs(true, None).is_err());
        let mut chain = mirror("Panel", &[]);
        chain.outputs.entry("Panel".into()).or_default().mirror_of = Some("Other".into());
        assert!(chain.prepare_outputs(true, None).is_err());
        assert!(
            mirror("Panel", &[" Chat"])
                .prepare_outputs(true, None)
                .is_err()
        );
    }

    #[test]
    fn unplugged_mirror_binding_is_fixed_but_color_and_privacy_are_live() {
        let mut active = mirror("Panel", &["Chat", "Mail"]);
        active.prepare_outputs(true, None).unwrap();
        for mut changed in [
            GraphicsConfig::default(),
            mirror("Other", &["Chat", "Mail"]),
        ] {
            changed.private_apps.push("Vault".into());
            let error = changed.prepare_outputs(true, Some(&active)).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        }
        let mut live = mirror("Panel", &["Mail", "Notes", "Mail"]);
        live.private_apps.push("Vault".into());
        live.outputs.get_mut("Projector").unwrap().temperature = Temperature::new(3700).unwrap();
        live.outputs.entry("Panel".into()).or_default().white_nits = 180;
        live.prepare_outputs(true, Some(&active)).unwrap();
        assert_eq!(
            live.outputs["Projector"].mirror_private_apps,
            ["Mail", "Notes"]
        );
        assert_eq!(live.private_apps, ["Vault"]);
        assert_eq!(live.outputs["Projector"].temperature.kelvin(), 3700);
        assert!(
            live.prepare_outputs(true, Some(&GraphicsConfig::default()))
                .is_err()
        );
    }
}
