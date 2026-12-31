use std::collections::BTreeMap;
use std::io;

use smithay::utils::Transform;
use yambaru_color::{Calibration, Target, Temperature};
use yambaru_core::geometry::Scale;
use yambaru_kms::{SignalPolicy, VideoMode};
use yambaru_render::effects::{Program, WindowProgram};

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
}

impl OutputConfig {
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
            timing: None,
            rotation: OutputRotation::default(),
            white_nits: Target::SDR.white(),
            temperature: Temperature::NEUTRAL,
            calibration: None,
            scale: Scale::new(120).unwrap(),
        }
    }
}

#[derive(Debug, Default)]
pub struct GraphicsConfig {
    pub outputs: BTreeMap<String, OutputConfig>,
    pub private_apps: Vec<String>,
    pub effect: Option<Program>,
}

impl GraphicsConfig {
    // An entry containing only live settings may appear or disappear.
    // Compare the effective fixed policy, including unplugged heads.
    fn fixed_outputs(&self) -> impl Iterator<Item = (&str, OutputConfig)> {
        self.outputs.iter().filter_map(|(name, config)| {
            let fixed = OutputConfig {
                timing: config.timing,
                rotation: config.rotation,
                scale: config.scale,
                ..OutputConfig::default()
            };
            (fixed != OutputConfig::default()).then_some((name.as_str(), fixed))
        })
    }

    /// Prepare exact, case-sensitive app ID hints for desktop set comparison.
    /// Profiles do this off the session thread; direct callers may supply an
    /// unordered list. Neither duplicates nor order affect capture permission.
    pub fn normalize_desktop_privacy(&mut self) -> io::Result<()> {
        let apps = &mut self.private_apps;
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
        if desktop && (config.effect.is_some() || hook.is_some()) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the native desktop does not support shader hooks",
            ));
        }
        for output in config.outputs.values() {
            OutputConfig::scale_120(output.scale.units())?;
            if !desktop && output.calibration.is_some() {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "display calibration requires the native desktop",
                ));
            }
            if !desktop && output.direct_scanout {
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
        if self.native.as_ref().is_some_and(|native| native.started())
            && config
                .fixed_outputs()
                .ne(self.state.graphics.fixed_outputs())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "output policy cannot change during a native session",
            ));
        }
        // Compare the actual compiled hooks. A reload may have rebuilt
        // identical programs just to change one connector's white point.
        let effects_changed =
            config.effect != self.state.graphics.effect || hook != self.state.window_hook.as_ref();
        if desktop {
            config.normalize_desktop_privacy()?;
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
