use std::collections::BTreeMap;
use std::io;
use std::num::{NonZeroU16, NonZeroU32};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use compio::runtime::spawn_blocking;
use nix::sys::signal::{SIGHUP, SigSet};
use nix::sys::signalfd::{SfdFlags, SignalFd};
use serde::Deserialize;
use yambaru_core::scene::WindowScope;
use yambaru_ipc::native::VrrPolicy;
use yambaru_kms::{SignalPolicy, VideoMode};
use yambaru_render::effects::{Program, WindowProgram};
use yambaru_wayland::keyboard::{self, Action, Key, Memory, Modifiers, Trigger};
use yambaru_wayland::native::{Config, MouseProfile, Profile, TabletTarget};
use yambaru_wayland::{
    AppearanceRules, Background, GraphicsConfig, InitialPlacement, OutputConfig, OutputRotation,
    OverviewCorners, PlacementRules, SceneProfile, Style, Temperature, Timing, VrrMode,
    WindowConfig, WorkspaceGroups,
};

mod icc;
mod include;
pub(super) mod watch;

#[derive(Default)]
pub(super) struct ProfileSet {
    pub pads: Config,
    pub keyboard: Option<keyboard::Prepared>,
    pub graphics: GraphicsConfig,
    pub window: Option<WindowConfig>,
    pub rules: PlacementRules,
    pub overview_corners: OverviewCorners,
    pub workspace_groups: WorkspaceGroups,
    pub idle_lock: Option<Duration>,
    pub lock_display_off: Option<Duration>,
    pub xwayland: bool,
    pub screencast: bool,
    pub global_shortcuts: bool,
    pub screen_reader: bool,
    pub show_fps: bool,
    pub ipc_reload: bool,
    pub ipc_pick: bool,
    pub ipc_pick_color: bool,

    // Changing this grant on reload requires a fresh login.
    pub clipboard_manager: Option<Arc<[String]>>,

    // Only the first load can publish commands to the launcher.
    pub autostart: Vec<Arc<[String]>>,
    pub shell: Vec<Arc<[String]>>,
}

impl ProfileSet {
    pub(super) async fn desktop() -> io::Result<Self> {
        let keyboard = spawn_blocking(|| keyboard::Profile::desktop().prepare())
            .await
            .map_err(|_| io::Error::other("desktop keyboard preparation failed"))?
            .map_err(invalid)?;
        Ok(Self {
            keyboard: Some(keyboard),
            ..Self::default()
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Policy {
    Native,
    DesktopLogin,
    DesktopReload,
}

pub(crate) struct Source {
    path: PathBuf,
    signal: SignalFd,
    desktop: bool,
}

impl Source {
    // Block SIGHUP before creating the runtime, separately from shutdown.
    pub(crate) fn new(path: PathBuf, desktop: bool) -> io::Result<Self> {
        let mut mask = SigSet::empty();
        mask.add(SIGHUP);
        mask.thread_block()?;
        let signal = SignalFd::with_flags(&mask, SfdFlags::SFD_NONBLOCK | SfdFlags::SFD_CLOEXEC)?;
        Ok(Self {
            path,
            signal,
            desktop,
        })
    }

    pub(super) async fn load(&self) -> io::Result<ProfileSet> {
        let policy = if self.desktop {
            Policy::DesktopLogin
        } else {
            Policy::Native
        };
        load(&self.path, policy).await.map_err(|error| {
            io::Error::new(error.kind(), format!("{}: {error}", self.path.display()))
        })
    }
}

async fn load(path: &Path, policy: Policy) -> io::Result<ProfileSet> {
    let path = path.to_owned();
    spawn_blocking(move || prepare(&path, policy))
        .await
        .map_err(|_| io::Error::other("config preparation failed"))?
}

fn prepare(path: &Path, policy: Policy) -> io::Result<ProfileSet> {
    compile(path, policy).map_err(|(_, error)| error)
}

// Parser and include errors can quote arbitrary values, including argv.
// Report the failing stage and I/O category, not the source, in offline mode.
pub(super) fn check(path: &Path) -> io::Result<ProfileSet> {
    compile(path, Policy::DesktopLogin).map_err(|(stage, error)| {
        io::Error::new(error.kind(), format!("{stage} ({})", error.kind()))
    })
}

type CompileError = (&'static str, io::Error);

fn compile(path: &Path, policy: Policy) -> Result<ProfileSet, CompileError> {
    Candidate::load(path, policy)?.verify()
}

struct Candidate {
    profile: ProfileSet,
    layers: Vec<include::Input>,
    icc: icc::Profiles,
}

impl Candidate {
    fn load(path: &Path, policy: Policy) -> Result<Self, CompileError> {
        let mut stage = "check version 1 TOML and included files";
        let mut icc = icc::Profiles::default();
        let (profile, layers) = include::load(path, |table| {
            stage = "unknown field, missing field or invalid value type";
            // Serde also accepts positional arrays for structs. Output settings
            // must be named, especially those that authorize reading files.
            if let Some(outputs) = table.get("outputs").and_then(toml::Value::as_table)
                && !outputs.values().all(toml::Value::is_table)
            {
                return Err(invalid("expected an output settings table per connector"));
            }
            let file: File = toml::Value::Table(table)
                .try_into()
                .map_err(|error| invalid(error.message()))?;
            resolve(file, policy, &mut icc, &mut stage)
        })
        .map_err(|error| (stage, error))?;
        Ok(Self {
            profile,
            layers,
            icc,
        })
    }

    // Check every path after all bulk rereads. A large monitor file must
    // not leave a window for replacing a previously checked TOML layer.
    fn verify(self) -> Result<ProfileSet, CompileError> {
        for check in [include::Input::verify_bytes, include::Input::verify_path] {
            let stage = "could not verify unchanged output icc_profile files";
            self.icc
                .verify(check)
                .map_err(|error| (stage, io::Error::new(error.kind(), stage)))?;
            self.layers
                .iter()
                .try_for_each(check)
                .map_err(|error| ("could not verify unchanged configuration files", error))?;
        }
        Ok(self.profile)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    // The loader checks every file's version before merging.
    #[serde(rename = "version")]
    _version: u32,
    desktop: Option<Desktop>,

    #[serde(default)]
    touchpad: Settings,

    #[serde(default)]
    pads: BTreeMap<String, Settings>,

    #[serde(default)]
    mouse: Mouse,

    #[serde(default)]
    mice: BTreeMap<String, Mouse>,

    // Require a table, not a positional array of struct fields.
    #[serde(default)]
    touchscreens: BTreeMap<String, BTreeMap<String, String>>,

    #[serde(default)]
    tablets: BTreeMap<String, BTreeMap<String, String>>,

    #[serde(default)]
    keyboard: Keyboard,

    #[serde(default)]
    outputs: BTreeMap<String, Output>,

    #[serde(default)]
    scene: Scene,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Desktop {
    #[serde(default)]
    autostart: Vec<Vec<String>>,
    #[serde(default)]
    shell: Vec<Vec<String>>,
    #[serde(default)]
    clipboard_manager: Vec<String>,
    #[serde(default)]
    rules: Vec<Rule>,

    #[serde(default)]
    overview_corners: BTreeMap<String, Vec<String>>,

    #[serde(default)]
    workspace_groups: BTreeMap<String, String>,

    #[serde(default)]
    drm_lease: bool,

    render_node: Option<String>,
    idle_lock_seconds: Option<u64>,
    lock_display_off_seconds: Option<u64>,
    #[serde(default)]
    xwayland: bool,
    #[serde(default)]
    screencast: bool,

    #[serde(default, deserialize_with = "parse_global_shortcuts")]
    global_shortcuts: bool,

    #[serde(default)]
    screen_reader: bool,

    #[serde(default)]
    show_fps: bool,

    #[serde(default)]
    ipc_reload: bool,

    #[serde(default)]
    ipc_pick: bool,

    #[serde(default)]
    ipc_pick_color: bool,
}

fn parse_global_shortcuts<'de, D: serde::Deserializer<'de>>(value: D) -> Result<bool, D::Error> {
    bool::deserialize(value)
        .map_err(|_| serde::de::Error::custom("desktop.global_shortcuts requires a boolean"))
}

fn desktop_delay(name: &str, seconds: Option<u64>) -> io::Result<Option<Duration>> {
    match seconds {
        None => Ok(None),
        Some(seconds @ 1..=86_400) => Ok(Some(Duration::from_secs(seconds))),
        Some(_) => Err(invalid(format_args!("desktop.{name} must be in 1..=86400"))),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    app_id: String,
    output: Option<String>,
    workspace: Option<String>,
    #[serde(default)]
    floating: bool,
}

fn placement(rules: Vec<Rule>) -> io::Result<PlacementRules> {
    let mut table = PlacementRules::default();
    for (index, rule) in rules.into_iter().enumerate() {
        let new_workspace = match rule.workspace.as_deref() {
            None => false,
            Some("new") => true,
            Some(_) => {
                return Err(invalid(format_args!(
                    "desktop.rules[{index}].workspace must be 'new'"
                )));
            }
        };
        let placement = InitialPlacement {
            output: rule.output,
            new_workspace,
            floating: rule.floating,
        };
        table
            .try_insert(rule.app_id, placement)
            .map_err(|error| invalid(format_args!("desktop.rules[{index}]: {error}")))?;
    }
    Ok(table)
}

fn startup(
    policy: Policy,
    name: &str,
    commands: Vec<Vec<String>>,
    limit: usize,
) -> io::Result<Vec<Arc<[String]>>> {
    if commands.len() > limit {
        return Err(invalid(format_args!(
            "desktop.{name} allows at most {limit} commands"
        )));
    }
    for (index, argv) in commands.iter().enumerate() {
        keyboard::validate_command(argv)
            .map_err(|error| invalid(format_args!("desktop.{name}[{index}]: {error}")))?;
    }
    // Validate replacements on SIGHUP but only publish commands at login.
    if policy != Policy::DesktopLogin {
        return Ok(Vec::new());
    }
    Ok(commands.into_iter().map(Arc::from).collect())
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Scene {
    effect: Option<PathBuf>,
    window: Option<Window>,

    #[serde(default)]
    private_apps: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Window {
    radius: Option<u8>,
    ring: Option<u8>,
    shadow: Option<u8>,
    opacity: Option<u8>,
    inactive_dim: Option<u8>,
    preview_dim: Option<u8>,
    backdrop_dim: Option<u8>,
    shadow_alpha: Option<u8>,
    hook: Option<PathBuf>,

    #[serde(default, deserialize_with = "parse_appearance")]
    rules: Vec<AppearanceRule>,

    #[serde(default)]
    motion: Motion,

    #[serde(default)]
    background_fps: BTreeMap<String, u8>,
}

impl Window {
    fn resolve(self) -> io::Result<WindowConfig> {
        let base = Style::default();
        let profile = SceneProfile {
            style: Style {
                radius: self.radius.unwrap_or(base.radius),
                ring: self.ring.unwrap_or(base.ring),
                shadow: self.shadow.unwrap_or(base.shadow),
                opacity: self.opacity.unwrap_or(base.opacity),
                inactive_dim: self.inactive_dim.unwrap_or(base.inactive_dim),
                preview_dim: self.preview_dim.unwrap_or(base.preview_dim),
                backdrop_dim: self.backdrop_dim.unwrap_or(base.backdrop_dim),
                shadow_alpha: self.shadow_alpha.unwrap_or(base.shadow_alpha),
            },
            timing: self.motion.resolve()?,
        };
        profile.validate()?;
        let mut appearance = AppearanceRules::default();
        for (index, rule) in self.rules.into_iter().enumerate() {
            rule.insert(&mut appearance, profile.style)
                .map_err(|error| invalid(format_args!("scene.window.rules[{index}]: {error}")))?;
        }
        let background = Background::new(self.background_fps)?;
        let hook = match self.hook {
            None => None,
            Some(path) if path.is_absolute() => Some(WindowProgram::load(&path)?),
            Some(_) => return Err(invalid("expected an absolute window hook path")),
        };
        Ok(WindowConfig {
            profile,
            appearance,
            hook,
            background,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AppearanceRule {
    app_id: String,
    radius: Option<u8>,
    ring: Option<u8>,
    shadow: Option<u8>,
    opacity: Option<u8>,
    inactive_dim: Option<u8>,
    preview_dim: Option<u8>,
    backdrop_dim: Option<u8>,
    shadow_alpha: Option<u8>,
}

// Deserializer errors for malformed entries can quote client selectors.
fn parse_appearance<'de, D: serde::Deserializer<'de>>(
    value: D,
) -> Result<Vec<AppearanceRule>, D::Error> {
    Vec::deserialize(value).map_err(|_| {
        serde::de::Error::custom("expected scene.window.rules with app_id and style fields only")
    })
}

impl AppearanceRule {
    fn insert(self, rules: &mut AppearanceRules, base: Style) -> io::Result<()> {
        if [
            self.radius,
            self.ring,
            self.shadow,
            self.opacity,
            self.inactive_dim,
            self.preview_dim,
            self.backdrop_dim,
            self.shadow_alpha,
        ]
        .iter()
        .all(Option::is_none)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected at least one style field",
            ));
        }
        rules.try_insert(
            self.app_id,
            Style {
                radius: self.radius.unwrap_or(base.radius),
                ring: self.ring.unwrap_or(base.ring),
                shadow: self.shadow.unwrap_or(base.shadow),
                opacity: self.opacity.unwrap_or(base.opacity),
                inactive_dim: self.inactive_dim.unwrap_or(base.inactive_dim),
                preview_dim: self.preview_dim.unwrap_or(base.preview_dim),
                backdrop_dim: self.backdrop_dim.unwrap_or(base.backdrop_dim),
                shadow_alpha: self.shadow_alpha.unwrap_or(base.shadow_alpha),
            },
        )
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Motion {
    reduced: bool,
    open_ms: Option<u16>,
    move_ms: Option<u16>,
    resize_ms: Option<u16>,
    close_ms: Option<u16>,
    settle_ms: Option<u16>,
}

impl Motion {
    fn resolve(self) -> io::Result<Timing> {
        let base = Timing::default();
        let timing = Timing::new(
            self.open_ms.unwrap_or(base.open_ms()),
            self.move_ms.unwrap_or(base.move_ms()),
            self.resize_ms.unwrap_or(base.resize_ms()),
            self.close_ms.unwrap_or(base.close_ms()),
            self.settle_ms.unwrap_or(base.settle_ms()),
        )
        .ok_or_else(|| invalid("expected motion durations in 0..=2000 ms"))?;
        Ok(if self.reduced {
            Timing::REDUCED
        } else {
            timing
        })
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Output {
    #[serde(default)]
    mode: Mode,
    vrr: Option<VrrPolicy>,

    #[serde(default)]
    direct_scanout: bool,
    #[serde(default)]
    allow_tearing: bool,

    white_nits: Option<u16>,
    temperature_kelvin: Option<u16>,
    icc_profile: Option<String>,
    scale: Option<f64>,
    rotation: Option<u16>,
    timing: Option<OutputTiming>,
    mirror_of: Option<String>,
    mirror_private_apps: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputTiming {
    width: u16,
    height: u16,
    refresh_mhz: u32,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    #[default]
    Sdr,

    Auto,
    Hdr,
}

impl Output {
    fn resolve(
        self,
        desktop: bool,
        profiles: &mut icc::Profiles,
        stage: &mut &'static str,
    ) -> io::Result<OutputConfig> {
        if self.mirror_of.is_some() && !desktop {
            return Err(invalid("mirror_of requires --desktop"));
        }
        // Even an explicit empty list is a mirror-only setting in TOML.
        if self.mirror_private_apps.is_some() && self.mirror_of.is_none() {
            return Err(invalid("mirror_private_apps requires mirror_of"));
        }
        let timing = match self.timing {
            None => None,
            Some(_) if !desktop => return Err(invalid("output timing requires --desktop")),
            Some(t) => Some(
                VideoMode::new(t.width, t.height, t.refresh_mhz).ok_or_else(|| {
                    invalid("expected positive output dimensions and refresh_mhz in 1..=2147483647")
                })?,
            ),
        };
        let default = OutputConfig::default();
        let vrr = match self.vrr.unwrap_or(VrrPolicy::Off) {
            VrrPolicy::Off => VrrMode::Off,
            VrrPolicy::Always => VrrMode::Always,
            VrrPolicy::Fullscreen if desktop => VrrMode::Fullscreen,
            VrrPolicy::Fullscreen => return Err(invalid("fullscreen VRR requires --desktop")),
        };
        if !desktop && (self.direct_scanout || self.allow_tearing) {
            return Err(invalid(
                "direct_scanout or allow_tearing requires --desktop",
            ));
        }
        let rotation = match self.rotation {
            None => default.rotation,
            Some(_) if !desktop => return Err(invalid("output rotation requires --desktop")),
            Some(degrees) => OutputRotation::new(degrees)
                .ok_or_else(|| invalid("expected rotation of 0, 90, 180 or 270 degrees"))?,
        };
        let scale = match self.scale {
            None => default.scale,
            Some(_) if !desktop => return Err(invalid("output scale requires --desktop")),
            Some(value) => {
                let units = (value * 120.0).round();
                let exact = units / 120.0;
                // Decimal serializers can differ by one ULP. Do not silently
                // round genuine intermediate values to the nearest step.
                if !(1.0..=3.0).contains(&value)
                    || !(exact.next_down()..=exact.next_up()).contains(&value)
                {
                    return Err(invalid("expected output scale in 1..=3 in steps of 1/120"));
                }
                OutputConfig::scale_120(units as u32).map_err(invalid)?
            }
        };
        let white_nits = self.white_nits.unwrap_or(default.white_nits);
        if !(1..=9090).contains(&white_nits) {
            return Err(invalid("white_nits must allow 10% headroom (1 to 9090)"));
        }
        let temperature = match self.temperature_kelvin {
            None => default.temperature,
            Some(kelvin) => Temperature::new(kelvin)
                .ok_or_else(|| invalid("expected temperature_kelvin in 2000..=10000"))?,
        };
        let mode = match self.mode {
            Mode::Sdr => SignalPolicy::Sdr,
            Mode::Auto => SignalPolicy::Auto,
            Mode::Hdr => SignalPolicy::Hdr,
        };
        let calibration = match self.icc_profile {
            None => None,
            Some(_) if !desktop => return Err(invalid("icc_profile requires --desktop")),
            Some(path) => Some(profiles.load(path, stage)?),
        };
        Ok(OutputConfig {
            mode,
            vrr,
            direct_scanout: self.direct_scanout,
            allow_tearing: self.allow_tearing,
            timing,
            rotation,
            white_nits,
            temperature,
            calibration,
            scale,
            mirror_of: self.mirror_of,
            mirror_private_apps: self.mirror_private_apps.unwrap_or_default(),
        })
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    drag: Option<bool>,
    tap: Option<bool>,
    speed: Option<f64>,
    resolution_x: Option<NonZeroU32>,
    disable_while_typing: Option<bool>,
    natural_scroll: Option<bool>,
    left_handed: Option<bool>,
}

impl Settings {
    fn resolve(self, base: Profile) -> Profile {
        Profile {
            drag: self.drag.unwrap_or(base.drag),
            tap: self.tap.unwrap_or(base.tap),
            speed: self.speed.unwrap_or(base.speed),
            resolution_x: self.resolution_x.or(base.resolution_x),
            disable_while_typing: self.disable_while_typing.or(base.disable_while_typing),
            natural_scroll: self.natural_scroll.or(base.natural_scroll),
            left_handed: self.left_handed.or(base.left_handed),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Mouse {
    natural_scroll: Option<bool>,
    left_handed: Option<bool>,
}

impl Mouse {
    fn resolve(self, base: MouseProfile) -> MouseProfile {
        MouseProfile {
            natural_scroll: self.natural_scroll.or(base.natural_scroll),
            left_handed: self.left_handed.or(base.left_handed),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Keyboard {
    rules: Option<String>,
    model: Option<String>,
    layouts: Vec<String>,
    variants: Vec<String>,
    options: Vec<String>,
    memory: LayoutMemory,
    repeat_delay_ms: Option<u32>,
    repeat_rate_hz: Option<u32>,
    caps_lock: Option<bool>,
    num_lock: Option<bool>,

    #[serde(deserialize_with = "parse_bindings")]
    bindings: Option<Vec<Binding>>,

    #[serde(deserialize_with = "parse_bindings")]
    extra_bindings: Option<Vec<Binding>>,

    #[serde(deserialize_with = "parse_bindings")]
    modes: Option<BTreeMap<String, Vec<Binding>>>,
}

// Type errors can quote mode names, arguments and labels. Keep the source
// private even when a malformed binding never reaches profile preparation.
fn parse_bindings<'de, D, T>(value: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(value)
        .map(Some)
        .map_err(|_| serde::de::Error::custom("expected arrays of keyboard binding tables"))
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum LayoutMemory {
    #[default]
    Global,

    PerWindow,
}

impl Keyboard {
    fn resolve(self, desktop: bool) -> io::Result<keyboard::Profile> {
        let default = keyboard::Profile::default();
        let default_switches = desktop && self.bindings.is_none();
        let resolve = |entries: Vec<Binding>| {
            entries
                .into_iter()
                .map(|binding| binding.resolve(desktop))
                .collect::<io::Result<Vec<_>>>()
        };
        let mut bindings = match self.bindings {
            Some(bindings) => Some(resolve(bindings)?),
            None if desktop => keyboard::Profile::desktop().bindings,
            None => default.bindings,
        };
        if let Some(extra) = self.extra_bindings {
            if !desktop {
                return Err(invalid("keyboard.extra_bindings requires --desktop"));
            }
            let bindings = bindings.get_or_insert_default();
            bindings.reserve(extra.len());
            for binding in extra {
                bindings.push(binding.resolve(desktop)?);
            }
        }
        let mut modes = BTreeMap::new();
        if let Some(tables) = self.modes {
            if !desktop {
                return Err(invalid("keyboard.modes requires --desktop"));
            }
            for (name, entries) in tables {
                modes.insert(name, resolve(entries)?);
            }
        }
        Ok(keyboard::Profile {
            rules: self.rules,
            model: self.model,
            layouts: self.layouts,
            variants: self.variants,
            options: self.options,
            memory: match self.memory {
                LayoutMemory::Global => Memory::Global,
                LayoutMemory::PerWindow => Memory::PerWindow,
            },
            repeat_delay_ms: self.repeat_delay_ms.unwrap_or(default.repeat_delay_ms),
            repeat_rate_hz: self.repeat_rate_hz.unwrap_or(default.repeat_rate_hz),
            caps_lock: self.caps_lock,
            num_lock: self.num_lock,
            bindings,
            modes,
            default_switches,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    code: Option<u32>,
    symbol: Option<String>,

    #[serde(default)]
    modifiers: Vec<Modifier>,

    action: Command,
    app_id: Option<String>,
    workspace: Option<NonZeroU16>,
    name: Option<String>,
    command: Option<Vec<String>>,
    label: Option<String>,

    #[serde(default = "press", with = "Edge")]
    trigger: Trigger,

    #[serde(default)]
    cooldown_ms: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Modifier {
    Ctrl,
    Alt,
    Shift,
    Super,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Command {
    Overview,
    FocusLeft,
    FocusRight,
    FocusUp,
    FocusDown,
    FocusUpOrPreviousWorkspace,
    FocusDownOrNextWorkspace,
    SwitchFocusLayer,
    MoveColumnLeft,
    MoveColumnRight,
    MoveColumnToFirst,
    MoveColumnToLast,
    FocusColumnFirst,
    FocusColumnLast,
    MoveWindowUpOrToPreviousWorkspace,
    MoveWindowDownOrToNextWorkspace,
    CenterColumn,
    CenterVisibleColumns,
    DecreaseColumnWidth,
    IncreaseColumnWidth,
    DecreaseWindowHeight,
    IncreaseWindowHeight,
    ConsumeOrExpelLeft,
    ConsumeOrExpelRight,
    FocusWorkspace,
    MoveToWorkspace,
    MoveColumnToWorkspace,
    MoveColumnToPreviousWorkspace,
    MoveColumnToNextWorkspace,
    MoveWorkspaceUp,
    MoveWorkspaceDown,
    NextLayout,
    ShortcutHelp,
    EnterMode,
    SwitchWindow,
    SwitchWindowOutput,
    SwitchWindowWorkspace,
    SwitchWindowApp,
    Close,
    Quit,
    Lock,
    StopSharing,
    AssistWindow,
    GlobalShortcut,
    StopGlobalShortcuts,
    SwitchSharing,
    TogglePresentation,
    ZoomIn,
    ZoomOut,
    ResetZoom,
    Screenshot,
    ScreenshotOutput,
    ScreenshotWindow,
    Spawn,
    ReplaceTerminal,
    ToggleLayout,
    ToggleVertical,
    ToggleGrid,
    ToggleMonocle,
    ToggleDeck,
    ToggleSplit,
    RotateSplit,
    CycleSplit,
    IncreaseMasterCount,
    DecreaseMasterCount,
    CycleMasterWidth,
    StackLeft,
    Unstack,
    ToggleTabs,
    CycleWidth,
    ToggleFit,
    CycleHeight,
    ResetHeight,
    ToggleFloating,
    ToggleAlwaysOnTop,
    ToggleSticky,
    ToggleWindowTag,
    ToggleWorkspaceSubscription,
    ToggleMaximized,
    ToggleFullscreen,
    ToggleSimulatedFullscreen,
    Minimize,
    RestoreMinimized,
    Stash,
    Scratchpad,
    ToggleScratchpad,
    CycleScratchpad,
    ToggleScratchWorkspace,
    PreviousWorkspace,
    NextWorkspace,
    MoveToPreviousWorkspace,
    MoveToNextWorkspace,
}

impl Command {
    fn resolve(
        self,
        desktop: bool,
        app_id: Option<String>,
        name: Option<String>,
        argv: Option<Vec<String>>,
        workspace: Option<NonZeroU16>,
    ) -> io::Result<Action> {
        if workspace.is_some()
            && !matches!(
                self,
                Self::FocusWorkspace | Self::MoveToWorkspace | Self::MoveColumnToWorkspace
            )
        {
            return Err(invalid("workspace requires a numbered workspace action"));
        }
        if app_id.is_some()
            && !matches!(
                self,
                Self::GlobalShortcut | Self::AssistWindow | Self::ReplaceTerminal
            )
        {
            return Err(invalid("unexpected app_id for this keyboard action"));
        }
        if name.is_some()
            && !matches!(
                self,
                Self::Scratchpad
                    | Self::GlobalShortcut
                    | Self::EnterMode
                    | Self::ToggleWindowTag
                    | Self::ToggleWorkspaceSubscription
            )
        {
            return Err(invalid("unexpected name for this keyboard action"));
        }
        if argv.is_some()
            && !matches!(
                self,
                Self::Spawn | Self::Scratchpad | Self::AssistWindow | Self::ReplaceTerminal
            )
        {
            return Err(invalid("unexpected command for this keyboard action"));
        }
        Ok(match self {
            Self::Overview => Action::Overview,
            Self::FocusLeft => Action::FocusLeft,
            Self::FocusRight => Action::FocusRight,
            Self::FocusUp => Action::FocusUp,
            Self::FocusDown => Action::FocusDown,
            Self::NextLayout => Action::NextLayout,
            _ if !desktop => return Err(invalid("desktop binding requires --desktop")),
            Self::FocusUpOrPreviousWorkspace => Action::FocusUpOrPreviousWorkspace,
            Self::FocusDownOrNextWorkspace => Action::FocusDownOrNextWorkspace,
            Self::SwitchFocusLayer => Action::SwitchFocusLayer,
            Self::MoveColumnLeft => Action::MoveColumnLeft,
            Self::MoveColumnRight => Action::MoveColumnRight,
            Self::MoveColumnToFirst => Action::MoveColumnToFirst,
            Self::MoveColumnToLast => Action::MoveColumnToLast,
            Self::FocusColumnFirst => Action::FocusColumnFirst,
            Self::FocusColumnLast => Action::FocusColumnLast,
            Self::MoveWindowUpOrToPreviousWorkspace => Action::MoveWindowUpOrToPreviousWorkspace,
            Self::MoveWindowDownOrToNextWorkspace => Action::MoveWindowDownOrToNextWorkspace,
            Self::CenterColumn => Action::CenterColumn,
            Self::CenterVisibleColumns => Action::CenterVisibleColumns,
            Self::DecreaseColumnWidth => Action::DecreaseColumnWidth,
            Self::IncreaseColumnWidth => Action::IncreaseColumnWidth,
            Self::DecreaseWindowHeight => Action::DecreaseWindowHeight,
            Self::IncreaseWindowHeight => Action::IncreaseWindowHeight,
            Self::ConsumeOrExpelLeft => Action::ConsumeOrExpelLeft,
            Self::ConsumeOrExpelRight => Action::ConsumeOrExpelRight,
            Self::FocusWorkspace => Action::FocusWorkspace(
                workspace.ok_or_else(|| invalid("numbered shortcut requires workspace"))?,
            ),
            Self::MoveToWorkspace => Action::MoveToWorkspace(
                workspace.ok_or_else(|| invalid("numbered shortcut requires workspace"))?,
            ),
            Self::MoveColumnToWorkspace => Action::MoveColumnToWorkspace(
                workspace.ok_or_else(|| invalid("numbered shortcut requires workspace"))?,
            ),
            Self::MoveColumnToPreviousWorkspace => Action::MoveColumnToPreviousWorkspace,
            Self::MoveColumnToNextWorkspace => Action::MoveColumnToNextWorkspace,
            Self::MoveWorkspaceUp => Action::MoveWorkspaceUp,
            Self::MoveWorkspaceDown => Action::MoveWorkspaceDown,
            Self::ShortcutHelp => Action::ShortcutHelp,
            Self::EnterMode => {
                let name = name.ok_or_else(|| invalid("enter-mode binding requires name"))?;
                Action::EnterMode(name.into())
            }
            Self::SwitchWindow => Action::SwitchWindow(WindowScope::Global),
            Self::SwitchWindowOutput => Action::SwitchWindow(WindowScope::Output),
            Self::SwitchWindowWorkspace => Action::SwitchWindow(WindowScope::Workspace),
            Self::SwitchWindowApp => Action::SwitchWindow(WindowScope::App),
            Self::Close => Action::Close,
            Self::Quit => Action::Quit,
            Self::Lock => Action::Lock,
            Self::StopSharing => Action::StopSharing,
            Self::AssistWindow => {
                let app_id =
                    app_id.ok_or_else(|| invalid("assist-window binding requires app_id"))?;
                let command =
                    argv.ok_or_else(|| invalid("assist-window binding requires command"))?;
                Action::AssistWindow {
                    app_id: app_id.into(),
                    command: command.into(),
                }
            }
            Self::GlobalShortcut => {
                let app_id =
                    app_id.ok_or_else(|| invalid("global-shortcut binding requires app_id"))?;
                let name = name.ok_or_else(|| invalid("global-shortcut binding requires name"))?;
                Action::GlobalShortcut {
                    app_id: app_id.into(),
                    name: name.into(),
                }
            }
            Self::StopGlobalShortcuts => Action::StopGlobalShortcuts,
            Self::SwitchSharing => Action::SwitchSharing,
            Self::TogglePresentation => Action::TogglePresentation,
            Self::ZoomIn => Action::ZoomIn,
            Self::ZoomOut => Action::ZoomOut,
            Self::ResetZoom => Action::ResetZoom,
            Self::Screenshot => Action::Screenshot,
            Self::ScreenshotOutput => Action::ScreenshotOutput,
            Self::ScreenshotWindow => Action::ScreenshotWindow,
            Self::Spawn => {
                let argv = argv.ok_or_else(|| invalid("spawn binding requires command"))?;
                Action::Spawn(argv.into())
            }
            Self::ReplaceTerminal => {
                let app_id =
                    app_id.ok_or_else(|| invalid("replace-terminal binding requires app_id"))?;
                let command =
                    argv.ok_or_else(|| invalid("replace-terminal binding requires command"))?;
                Action::ReplaceTerminal {
                    app_id: app_id.into(),
                    command: command.into(),
                }
            }
            Self::ToggleLayout => Action::ToggleLayout,
            Self::ToggleVertical => Action::ToggleVertical,
            Self::ToggleGrid => Action::ToggleGrid,
            Self::ToggleMonocle => Action::ToggleMonocle,
            Self::ToggleDeck => Action::ToggleDeck,
            Self::ToggleSplit => Action::ToggleSplit,
            Self::RotateSplit => Action::RotateSplit,
            Self::CycleSplit => Action::CycleSplit,
            Self::IncreaseMasterCount => Action::IncreaseMasterCount,
            Self::DecreaseMasterCount => Action::DecreaseMasterCount,
            Self::CycleMasterWidth => Action::CycleMasterWidth,
            Self::StackLeft => Action::StackLeft,
            Self::Unstack => Action::Unstack,
            Self::ToggleTabs => Action::ToggleTabs,
            Self::CycleWidth => Action::CycleWidth,
            Self::ToggleFit => Action::ToggleFit,
            Self::CycleHeight => Action::CycleHeight,
            Self::ResetHeight => Action::ResetHeight,
            Self::ToggleFloating => Action::ToggleFloating,
            Self::ToggleAlwaysOnTop => Action::ToggleAlwaysOnTop,
            Self::ToggleSticky => Action::ToggleSticky,
            Self::ToggleWindowTag => {
                let name =
                    name.ok_or_else(|| invalid("toggle-window-tag binding requires name"))?;
                Action::ToggleWindowTag(name.into())
            }
            Self::ToggleWorkspaceSubscription => {
                let name = name.ok_or_else(|| {
                    invalid("toggle-workspace-subscription binding requires name")
                })?;
                Action::ToggleWorkspaceSubscription(name.into())
            }
            Self::ToggleMaximized => Action::ToggleMaximized,
            Self::ToggleFullscreen => Action::ToggleFullscreen,
            Self::ToggleSimulatedFullscreen => Action::ToggleSimulatedFullscreen,
            Self::Minimize => Action::Minimize,
            Self::RestoreMinimized => Action::RestoreMinimized,
            Self::Stash => Action::Stash,
            Self::Scratchpad => {
                let name = name.ok_or_else(|| invalid("scratchpad binding requires name"))?;
                let command = argv.ok_or_else(|| invalid("scratchpad binding requires command"))?;
                Action::Scratchpad {
                    name: name.into(),
                    command: command.into(),
                }
            }
            Self::ToggleScratchpad => Action::ToggleScratchpad,
            Self::CycleScratchpad => Action::CycleScratchpad,
            Self::ToggleScratchWorkspace => Action::ToggleScratchWorkspace,
            Self::PreviousWorkspace => Action::PreviousWorkspace,
            Self::NextWorkspace => Action::NextWorkspace,
            Self::MoveToPreviousWorkspace => Action::MoveToPreviousWorkspace,
            Self::MoveToNextWorkspace => Action::MoveToNextWorkspace,
        })
    }
}

#[derive(Deserialize)]
#[serde(remote = "Trigger", rename_all = "lowercase")]
enum Edge {
    Press,
    Release,
    Repeat,
}

fn press() -> Trigger {
    Trigger::Press
}

impl Binding {
    fn resolve(self, desktop: bool) -> io::Result<keyboard::Binding> {
        if !desktop && self.label.is_some() {
            return Err(invalid("binding label requires --desktop"));
        }
        let key = match (self.code, self.symbol) {
            (Some(code), None) => Key::Code(code),
            (None, Some(symbol)) => Key::Symbol(symbol),
            _ => return Err(invalid("expected exactly one of code or symbol")),
        };
        let mut modifiers = Modifiers::default();
        for modifier in self.modifiers {
            let flag = match modifier {
                Modifier::Ctrl => &mut modifiers.ctrl,
                Modifier::Alt => &mut modifiers.alt,
                Modifier::Shift => &mut modifiers.shift,
                Modifier::Super => &mut modifiers.logo,
            };
            if *flag {
                return Err(invalid("duplicate keyboard modifier"));
            }
            *flag = true;
        }
        Ok(keyboard::Binding {
            key,
            modifiers,
            action: self.action.resolve(
                desktop,
                self.app_id,
                self.name,
                self.command,
                self.workspace,
            )?,
            label: self.label.map(Into::into),
            trigger: self.trigger,
            cooldown_ms: self.cooldown_ms,
        })
    }
}

fn exact_connector(name: &str) -> io::Result<()> {
    if name.is_empty() || name.trim() != name {
        return Err(invalid("expected an exact connector name"));
    }
    Ok(())
}

fn resolve(
    file: File,
    policy: Policy,
    profiles: &mut icc::Profiles,
    stage: &mut &'static str,
) -> io::Result<ProfileSet> {
    *stage = "check desktop settings";
    let desktop = policy != Policy::Native;
    if !desktop && file.desktop.is_some() {
        return Err(invalid("[desktop] requires --desktop"));
    }
    let settings = file.desktop.unwrap_or_default();
    *stage = "check desktop.render_node";
    let render_node = settings
        .render_node
        .as_deref()
        .map(str::parse)
        .transpose()?;
    *stage = "check desktop idle lock, autostart and shell commands";
    let idle_lock = desktop_delay("idle_lock_seconds", settings.idle_lock_seconds)?;
    let lock_display_off = desktop_delay(
        "lock_display_off_seconds",
        settings.lock_display_off_seconds,
    )?;
    let autostart = startup(policy, "autostart", settings.autostart, 32)?;
    let shell = startup(policy, "shell", settings.shell, 8)?;
    *stage = "check desktop clipboard manager";
    let clipboard_manager = if let Some(program) = settings.clipboard_manager.first() {
        keyboard::validate_command(&settings.clipboard_manager)
            .map_err(|error| invalid(format_args!("desktop.clipboard_manager: {error}")))?;
        if !Path::new(program).is_absolute() {
            return Err(invalid(
                "desktop.clipboard_manager requires an absolute executable path",
            ));
        }
        Some(settings.clipboard_manager.into())
    } else {
        None
    };
    *stage = "check window placement rules";
    let rules = placement(settings.rules)?;
    *stage = "check desktop overview corners";
    let mut overview_corners = OverviewCorners::default();
    for (connector, corners) in settings.overview_corners {
        overview_corners
            .try_insert(connector, &corners)
            .map_err(|error| invalid(format_args!("desktop.overview_corners: {error}")))?;
    }
    *stage = "check desktop workspace groups";
    let mut workspace_groups = WorkspaceGroups::default();
    for (connector, group) in settings.workspace_groups {
        workspace_groups
            .try_insert(connector, group)
            .map_err(|error| invalid(format_args!("desktop.workspace_groups: {error}")))?;
    }
    *stage = "check touchpad, mouse and touchscreen settings";
    let default = file.touchpad.resolve(Profile::default());
    let mouse = file.mouse.resolve(MouseProfile::default());
    let mut config = Config {
        default,
        mouse,
        ..Config::default()
    };
    for (name, settings) in file.pads {
        if name.trim().is_empty() {
            return Err(invalid("empty pad identifier"));
        }
        config.pads.insert(name, settings.resolve(default));
    }
    for (name, settings) in file.mice {
        if name.trim().is_empty() {
            return Err(invalid("empty mouse identifier"));
        }
        config.mice.insert(name, settings.resolve(mouse));
    }
    for (name, mut mapping) in file.touchscreens {
        if name.trim().is_empty() {
            return Err(invalid("empty touchscreen identifier"));
        }
        let output = mapping
            .remove("output")
            .ok_or_else(|| invalid("missing touchscreen output"))?;
        if !mapping.is_empty() {
            return Err(invalid("unknown touchscreen setting"));
        }
        exact_connector(&output)?;
        config.touchscreens.insert(name, output);
    }
    *stage = "check drawing tablet mappings";
    for (name, mut mapping) in file.tablets {
        if name.trim().is_empty() {
            return Err(invalid("empty tablet identifier"));
        }
        let Some((key, value)) = mapping.pop_first().filter(|_| mapping.is_empty()) else {
            return Err(invalid("expected exactly one tablet output or target"));
        };
        let target = match key.as_str() {
            "output" => {
                exact_connector(&value)?;
                TabletTarget::Output(value)
            }
            "target" => match value.as_str() {
                "active-output" => TabletTarget::ActiveOutput,
                "focused-window" => TabletTarget::FocusedWindow,
                _ => return Err(invalid("unknown tablet target")),
            },
            _ => return Err(invalid("unknown tablet setting")),
        };
        config.tablets.insert(name, target);
    }
    *stage = "check input settings";
    config.validate().map_err(invalid)?;
    *stage = "check private app IDs and remove unsupported desktop shader hooks";
    let Scene {
        effect,
        private_apps,
        window,
    } = file.scene;
    let mut graphics = GraphicsConfig {
        drm_lease: settings.drm_lease,
        render_node,
        outputs: BTreeMap::new(),
        private_apps,
        effect: None,
    };
    // Only desktop reloads compare effective sets. Other targets require
    // the original startup list, including its order and duplicates.
    if !desktop
        && graphics
            .private_apps
            .iter()
            .any(|id| id.trim().is_empty() || id.trim() != id)
    {
        return Err(invalid("expected exact protected app IDs"));
    }
    // Reject unsupported hooks before opening any user-specified asset.
    if desktop && effect.is_some() {
        return Err(invalid("scene.effect is not supported with --desktop"));
    }
    if desktop && window.as_ref().is_some_and(|window| window.hook.is_some()) {
        return Err(invalid("scene.window.hook is not supported with --desktop"));
    }
    for (connector, output) in file.outputs {
        *stage = "check output names, mode, vrr, direct_scanout, allow_tearing, scale, \
                  white_nits, temperature_kelvin, mirror_of and mirror_private_apps";
        exact_connector(&connector)?;
        let settings = output.resolve(desktop, profiles, stage)?;
        graphics.outputs.insert(connector, settings);
    }
    if desktop {
        *stage = "check private app IDs, allow_tearing, mirror_of and mirror_private_apps";
        graphics.prepare_desktop_outputs().map_err(invalid)?;
    }
    // Omitting [keyboard] restores defaults; omitting [scene.window]
    // clears the window profile.
    *stage = "check keyboard settings, XKB layouts and bindings";
    let keyboard = file.keyboard.resolve(desktop)?.prepare().map_err(invalid)?;
    if settings.screencast && !keyboard.can_stop_sharing() {
        *stage = "screencast requires a reachable stop-sharing binding in every layout";
        return Err(invalid(
            "desktop.screencast requires a reachable stop-sharing binding in every keyboard layout",
        ));
    }
    if settings.global_shortcuts && !keyboard.can_stop_global_shortcuts() {
        *stage = "desktop.global_shortcuts requires stop-global-shortcuts in every layout";
        return Err(invalid(*stage));
    }
    if !settings.global_shortcuts && keyboard.has_global_shortcuts() {
        *stage = "global shortcut bindings require desktop.global_shortcuts=true";
        return Err(invalid(*stage));
    }
    *stage = "check window appearance, motion and background frame rates";
    let window = window.map(Window::resolve).transpose()?;
    if let Some(path) = effect {
        if !path.is_absolute() {
            return Err(invalid("expected an absolute WGSL file path"));
        }
        graphics.effect = Some(Program::load(&path)?);
    }
    Ok(ProfileSet {
        pads: config,
        keyboard: Some(keyboard),
        window,
        rules,
        overview_corners,
        workspace_groups,
        idle_lock,
        lock_display_off,
        xwayland: settings.xwayland,
        screencast: settings.screencast,
        global_shortcuts: settings.global_shortcuts,
        screen_reader: settings.screen_reader,
        show_fps: settings.show_fps,
        ipc_reload: settings.ipc_reload,
        ipc_pick: settings.ipc_pick,
        ipc_pick_color: settings.ipc_pick_color,
        clipboard_manager,
        autostart,
        shell,
        graphics,
    })
}

fn invalid(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("native config: {error}"),
    )
}

#[cfg(test)]
mod tests {
    mod appearance;
    mod assist;
    mod cast;
    mod corners;
    mod desktop;
    mod global_shortcuts;
    mod icc;
    mod ipc_pick;
    mod ipc_reload;
    mod lock;
    mod mirrors;
    mod modes;
    mod placement;
    mod privacy;
    mod profile;
    mod screen_reader;
    mod shell;
    mod tablets;
    mod terminal;
    mod touchscreens;
    mod workspace_groups;
    mod xwayland;

    use compio::runtime::fd::PollFd;
    use compio::time::timeout;
    use nix::sys::signal::raise;
    use yambaru::Driver;

    use super::watch::reload;
    use super::*;

    fn parse(bytes: &[u8], policy: Policy) -> io::Result<ProfileSet> {
        use std::io::Write;

        let mut file = tempfile::NamedTempFile::new()?;
        file.write_all(bytes)?;
        prepare(file.path(), policy)
    }

    #[test]
    fn invalid_profiles_reject_the_entire_file() {
        for text in [
            "[touchpad]\ntap = false",
            "version = 2",
            "version = 1\n[pads.'']",
            "version = 1\n[touchpad]\ntap_drag = true",
            "version = 1\n[pads.Pad]\nresolution_x = 0",
            "version = 1\n[pads.Pad]\nspeed = nan",
            "version = 1\n[mouse]\ndisable_while_typing = true",
            "version = 1\n[mice.' ']\nleft_handed = true",
            "version = 1\n[keyboard]\nrepeat_delay_ms = 0",
            "version = 1\n[keyboard]\nrepeat_rate_hz = 101",
            "version = 1\n[keyboard]\nlayout = 'us'",
            "version = 1\n[keyboard]\nlayouts = ['us', 'de']\nvariants = ['']",
            "version = 1\n[[keyboard.bindings]]\ncode = 21\nsymbol = 'z'\naction = 'overview'",
            "version = 1\n[[keyboard.bindings]]\naction = 'next-layout'",
            "version = 1\n[[keyboard.bindings]]\ncode = 21\nmodifiers = ['ctrl','ctrl']\naction = \
             'focus-up'",
            "version = 1\n[[keyboard.bindings]]\ncode = 21\naction = 'focus-up'\ncooldown_ms = \
             60001",
            "version = 1\n[outputs.'']\nmode = 'hdr'",
            "version = 1\n[outputs.DP-1]\nmode = 'pq'",
            "version = 1\n[outputs.DP-1]\nwhite_nits = 0",
            "version = 1\n[outputs.DP-1]\nwhite_nits = 9091",
            "version = 1\n[scene]\neffect = 'local.wgsl'",
            "version = 1\n[scene]\nprivate_apps = ['private', '']",
            "version = 1\n[scene.window]\nhook = 'local.wgsl'",
            "version = 1\n[scene.window]\nsample_radius = 4",
            "version = 1\n[scene.window]\nopacity = 0",
            "version = 1\n[scene.window]\nopacity = 256",
            "version = 1\n[scene.window]\nshadow = -1",
            "version = 1\n[scene.window.motion]\ninterval = 200",
            "version = 1\n[scene.window.motion]\nreduced = true\nclose_ms = 2001",
            "version = 1\n[scene.window.background_fps]\nGame = 0",
            "version = 1\n[scene.window.background_fps]\nGame = 31",
            "version = 1\n[scene.window.background_fps]\nGame = 1.5",
            "version = 1\n[scene.window.background_fps]\n' Game' = 5",
            "version = 1\n[scene.window.background_fps]\n'' = 5",
            "version = 1\n[scene.window.background_fps]\nGame = 5\nGame = 10",
            "version = 1\n[scene.window.background_fps]\norg.example.Game = 5",
        ] {
            assert!(
                parse(text.as_bytes(), Policy::Native).is_err(),
                "accepted {text}"
            );
        }
    }

    #[test]
    fn device_overrides_inherit_only_their_class_and_reset_on_omission() {
        let profiles = parse(
            br#"
            version = 1
            [mouse]
            left_handed = true
            [mice.Trackball]
            natural_scroll = false
            [touchpad]
            natural_scroll = true
            disable_while_typing = true
            [pads.Pad]
            disable_while_typing = false
        "#,
            Policy::Native,
        )
        .unwrap()
        .pads;
        let pad = profiles.pads["Pad"];
        assert_eq!(pad.natural_scroll, Some(true));
        assert_eq!(pad.disable_while_typing, Some(false));
        assert_eq!(pad.left_handed, None);
        let mouse = profiles.mice["Trackball"];
        assert_eq!(mouse.natural_scroll, Some(false));
        assert_eq!(mouse.left_handed, Some(true));
        let reset = parse(b"version = 1\n[pads.Pad]\n[mice.Trackball]", Policy::Native)
            .unwrap()
            .pads;
        assert_eq!(reset.pads["Pad"], Profile::default());
        assert_eq!(reset.mice["Trackball"], MouseProfile::default());
    }

    #[test]
    fn keyboard_preserves_physical_and_symbolic_bindings_and_explicit_clear() {
        let file: File = toml::from_str(
            r#"
            version = 1
            [keyboard]
            layouts = ["us", "de"]
            memory = "per-window"
            repeat_rate_hz = 0
            [[keyboard.bindings]]
            code = 33
            action = "next-layout"
            trigger = "release"
            [[keyboard.bindings]]
            symbol = "z"
            modifiers = ["super", "shift"]
            action = "overview"
            cooldown_ms = 240
        "#,
        )
        .unwrap();
        let profile = file.keyboard.resolve(false).unwrap();
        assert_eq!(profile.memory, Memory::PerWindow);
        assert_eq!(profile.repeat_rate_hz, 0);
        let bindings = profile.bindings.as_ref().unwrap();
        assert_eq!(bindings[0].key, Key::Code(33));
        assert_eq!(bindings[0].trigger, Trigger::Release);
        assert_eq!(bindings[1].key, Key::Symbol("z".into()));
        assert!(bindings[1].modifiers.logo && bindings[1].modifiers.shift);
        assert_eq!(bindings[1].trigger, Trigger::Press);
        assert_eq!(bindings[1].cooldown_ms, 240);
        let file: File = toml::from_str("version=1\n[keyboard]\nbindings=[]").unwrap();
        assert_eq!(file.keyboard.resolve(false).unwrap().bindings, Some(vec![]));
        let file: File = toml::from_str("version=1").unwrap();
        assert_eq!(
            file.keyboard.resolve(false).unwrap(),
            keyboard::Profile::default()
        );
    }

    #[test]
    fn window_profile_preserves_independent_motion_and_appearance_overrides() {
        let config = parse(
            br#"
            version = 1
            [scene.window]
            radius = 0
            opacity = 160
            backdrop_dim = 255
            [scene.window.motion]
            move_ms = 0
            settle_ms = 2000
        "#,
            Policy::Native,
        )
        .unwrap();
        let profile = config.window.unwrap().profile;
        assert_eq!(
            profile.style,
            Style {
                radius: 0,
                opacity: 160,
                backdrop_dim: 255,
                ..Style::default()
            }
        );
        assert_eq!(profile.timing.move_ms(), 0);
        assert_eq!(profile.timing.settle_ms(), 2000);
        assert_eq!(profile.timing.close_ms(), Timing::default().close_ms());
        let reduced = parse(
            b"version = 1\n[scene.window.motion]\nreduced = true\nopen_ms = 125",
            Policy::Native,
        )
        .unwrap();
        assert_eq!(reduced.window.unwrap().profile.timing, Timing::REDUCED);
    }

    const HOOK: &str =
        "fn window(p:vec4f,uv:vec2f,e:u32,a:f32,s:f32,l:vec2f,k:f32,w:f32)->vec3f{return p.rgb*a;}";

    #[test]
    fn window_profile_admission_depends_on_target_and_hook_support() {
        use super::super::Target;
        let mut window = parse(b"version = 1\n[scene.window]", Policy::DesktopLogin)
            .unwrap()
            .window
            .unwrap();
        assert!(Target::Native(None).admit(&window).is_err());
        Target::Desktop(None).admit(&window).unwrap();
        #[cfg(feature = "test-input")]
        Target::Workspaces(None).admit(&window).unwrap();

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("window.wgsl");
        std::fs::write(&path, HOOK).unwrap();
        window.hook = Some(WindowProgram::load(&path).unwrap());
        assert!(Target::Native(Some("vkms")).admit(&window).is_err());
        assert!(Target::Desktop(None).admit(&window).is_err());
        #[cfg(feature = "test-input")]
        {
            assert!(Target::Workspaces(None).admit(&window).is_err());
            Target::Render.admit(&window).unwrap();
        }
    }

    async fn hangup(
        signal: &PollFd<SignalFd>,
        path: &Path,
        policy: Policy,
        active: &mut ProfileSet,
    ) {
        // Deliver only to this thread, not to other tests.
        raise(SIGHUP).unwrap();
        let event = reload(signal, path, policy, None, || None);
        let prepared = timeout(Duration::from_secs(2), event)
            .await
            .unwrap()
            .unwrap();
        prepared.settle(
            || None,
            |config| {
                *active = config;
                Ok(())
            },
        );
    }

    #[test]
    fn background_budget_and_window_style_reload_together() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("background.toml");
        let mask = SigSet::thread_get_mask().unwrap();
        let source = Source::new(path.clone(), false).unwrap();
        Driver::Polling.runtime().unwrap().block_on(async {
            let initial = concat!(
                "version = 1\n[scene.window]\nopacity = 160\n",
                "[scene.window.background_fps]\n\"org.example.Game\" = 5",
            );
            std::fs::write(&path, initial).unwrap();
            let mut active = source.load().await.unwrap();
            let signal = PollFd::new(source.signal).unwrap();
            let game = Background::new(BTreeMap::from([("org.example.Game".into(), 5)])).unwrap();
            let window = active.window.as_ref().unwrap();
            assert_eq!(window.background, game);
            assert!(super::super::Target::Native(None).admit(window).is_err());

            let replacement = "version = 1\n[scene.window]\nopacity = 220";
            let rules = "[scene.window.background_fps]\n\"org.example.Map\"";
            for rate in ["", "31"] {
                std::fs::write(&path, format!("{replacement}\n{rules} = {rate}")).unwrap();
                hangup(&signal, &path, Policy::Native, &mut active).await;
                let window = active.window.as_ref().unwrap();
                assert_eq!(window.background, game);
                assert_eq!(window.profile.style.opacity, 160);
            }

            std::fs::write(&path, format!("{replacement}\n{rules} = 30")).unwrap();
            hangup(&signal, &path, Policy::Native, &mut active).await;
            let window = active.window.as_ref().unwrap();
            let map = Background::new(BTreeMap::from([("org.example.Map".into(), 30)])).unwrap();
            assert_eq!(window.background, map);
            assert_eq!(window.profile.style.opacity, 220);

            std::fs::write(&path, replacement).unwrap();
            hangup(&signal, &path, Policy::Native, &mut active).await;
            assert_eq!(active.window.unwrap().background, Background::default());
        });
        mask.thread_set_mask().unwrap();
    }

    #[test]
    fn rejected_window_hook_does_not_publish_other_hangup_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("scene.toml");
        let hook = dir.path().join("window.wgsl");
        let mask = SigSet::thread_get_mask().unwrap();
        let source = Source::new(path.clone(), false).unwrap();
        Driver::Polling.runtime().unwrap().block_on(async {
            std::fs::write(&hook, HOOK).unwrap();
            let profile = format!(
                "version = 1\n[scene.window]\nring = 5\nhook = '{}'",
                hook.display()
            );
            std::fs::write(&path, &profile).unwrap();
            let mut active = source.load().await.unwrap();
            let signal = PollFd::new(source.signal).unwrap();
            std::fs::write(&path, format!("{profile}\n[touchpad]\ndrag = false")).unwrap();
            std::fs::write(&hook, "fn window() {}").unwrap();
            hangup(&signal, &path, Policy::Native, &mut active).await;
            assert!(active.pads.default.drag);
            let window = active.window.as_ref().unwrap();
            assert_eq!(window.profile.style.ring, 5);
            assert!(window.hook.is_some());

            std::fs::write(&path, "version = 1\n[touchpad]\ndrag = false").unwrap();
            hangup(&signal, &path, Policy::Native, &mut active).await;
            assert!(!active.pads.default.drag);
            assert!(active.window.is_none());
        });
        mask.thread_set_mask().unwrap();
    }

    #[test]
    fn direct_scanout_requires_desktop_only_when_enabled() {
        let error = parse(
            b"version=1\noutputs.DP-1.direct_scanout=true",
            Policy::Native,
        )
        .err()
        .unwrap();
        assert!(error.to_string().contains("requires --desktop"), "{error}");
        let native = parse(
            b"version=1\noutputs.DP-1.direct_scanout=false",
            Policy::Native,
        )
        .unwrap();
        assert!(!native.graphics.outputs["DP-1"].direct_scanout);
        assert!(
            parse(
                b"version=1\noutputs.DP-1.allow_tearing=true",
                Policy::Native
            )
            .is_err()
        );
    }

    #[test]
    fn direct_scanout_reloads_per_connector_or_keeps_the_entire_profile() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("outputs.toml");
        let mask = SigSet::thread_get_mask().unwrap();
        let source = Source::new(path.clone(), true).unwrap();
        Driver::Polling.runtime().unwrap().block_on(async {
            std::fs::write(
                &path,
                "version=1\noutputs.DP-1.direct_scanout=true\noutputs.DP-2={}\ntouchpad.tap=false",
            )
            .unwrap();
            let mut active = source.load().await.unwrap();
            let signal = PollFd::new(source.signal).unwrap();
            let original = &active.graphics.outputs;
            assert!(original["DP-1"].direct_scanout);
            assert!(!original["DP-1"].allow_tearing);
            assert!(!original["DP-2"].direct_scanout);
            let replacement = "version=1\noutputs.DP-1={}\ntouchpad.tap=true\n[outputs.DP-2]";
            for invalid in [
                "direct_scanout='true'",
                "direct_scanout=true\nwhite_nits=0",
                "allow_tearing=true",
                "direct_scanout=true\nallow_tearing=true\nvrr='fullscreen'",
                "direct_scanout=true\nallow_tearing=true\nvrr='always'",
            ] {
                std::fs::write(&path, format!("{replacement}\n{invalid}")).unwrap();
                hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
                assert!(active.graphics.outputs["DP-1"].direct_scanout);
                assert!(!active.graphics.outputs["DP-2"].direct_scanout);
                assert!(!active.pads.default.tap);
            }

            std::fs::write(
                &path,
                format!("{replacement}\ndirect_scanout=true\nallow_tearing=true"),
            )
            .unwrap();
            hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
            assert!(!active.graphics.outputs["DP-1"].direct_scanout);
            assert!(active.graphics.outputs["DP-2"].direct_scanout);
            assert!(active.graphics.outputs["DP-2"].allow_tearing);
            assert!(!active.graphics.outputs["DP-1"].allow_tearing);
            assert!(active.pads.default.tap);
            std::fs::write(&path, format!("{replacement}\ndirect_scanout=true")).unwrap();
            hangup(&signal, &path, Policy::DesktopReload, &mut active).await;
            assert!(active.graphics.outputs["DP-2"].direct_scanout);
            assert!(!active.graphics.outputs["DP-2"].allow_tearing);
        });
        mask.thread_set_mask().unwrap();
    }

    #[test]
    fn fullscreen_refresh_needs_a_desktop_and_accepts_only_explicit_policies() {
        let text = br#"
            version = 1
            [outputs]
            DP-1.vrr = "fullscreen"
            DP-2.vrr = "always"
            DP-3 = {}
        "#;
        assert!(parse(text, Policy::Native).is_err());
        for policy in [Policy::DesktopLogin, Policy::DesktopReload] {
            let config = parse(text, policy).unwrap();
            let heads = config.graphics.outputs;
            assert_eq!(heads["DP-1"].vrr, VrrMode::Fullscreen);
            assert_eq!(heads["DP-2"].vrr, VrrMode::Always);
            assert_eq!(heads["DP-3"].vrr, VrrMode::Off);
        }
    }

    #[test]
    fn output_signal_requests_are_independent_and_default_to_sdr() {
        let text = br#"
            version = 1
            [outputs]
            DP-1 = { mode = "hdr", white_nits = 180, temperature_kelvin = 2000 }
            DP-2 = {}
            DP-3.mode = "auto"
            DP-4.mode = "sdr"
            DP-4.temperature_kelvin = 10000
            [scene]
            private_apps = ["bank"]
        "#;
        for policy in [Policy::Native, Policy::DesktopLogin, Policy::DesktopReload] {
            let config = parse(text, policy).unwrap();
            assert!(config.window.is_none());
            let heads = config.graphics.outputs;
            assert_eq!(heads["DP-1"].mode, SignalPolicy::Hdr);
            assert_eq!(heads["DP-1"].white_nits, 180);
            assert_eq!(heads["DP-1"].temperature.kelvin(), 2000);
            assert_eq!(heads["DP-2"].temperature.kelvin(), 6500);
            assert_eq!(heads["DP-4"].temperature.kelvin(), 10_000);
            assert_eq!(heads["DP-2"].mode, SignalPolicy::Sdr);
            assert_eq!(heads["DP-3"].mode, SignalPolicy::Auto);
            assert_eq!(heads["DP-3"].white_nits, 203);
            assert_eq!(heads["DP-4"].mode, SignalPolicy::Sdr);
            assert_eq!(config.graphics.private_apps, ["bank"]);
        }
    }

    #[test]
    fn rejected_hangup_keeps_live_settings_until_a_valid_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pads.toml");
        let temp = dir.path().join("next");
        let mask = SigSet::thread_get_mask().unwrap();
        let source = Source::new(path.clone(), false).unwrap();
        Driver::Polling.runtime().unwrap().block_on(async {
            std::fs::write(&path, "version = 1\n[touchpad]\ndrag = false").unwrap();
            let mut active = source.load().await.unwrap();
            let original = active.pads.clone();
            let signal = PollFd::new(source.signal).unwrap();
            let replacement =
                "version = 1\n[touchpad]\ntap = false\nspeed = 0.3\n[pads.Pad]\nresolution_x = 42";
            for (text, valid) in [
                ("version = 1\n[touchpad]\nspeed = 1.1", false),
                ("version = 1\n[pads.Pad]\ntap =", false),
                (
                    "version = 1\n[touchpad]\ndrag = true\n[scene.window]\nopacity = 0",
                    false,
                ),
                (
                    "version = 1\n[touchpad]\ndrag = true\n[keyboard]\nlayouts = \
                     ['invalid-yambaru-layout']",
                    false,
                ),
                (replacement, true),
            ] {
                std::fs::write(&temp, text).unwrap();
                std::fs::rename(&temp, &path).unwrap();
                hangup(&signal, &path, Policy::Native, &mut active).await;
                if !valid {
                    assert_eq!(active.pads, original);
                }
            }
            let pad = active.pads.pads["Pad"];
            assert!(pad.drag && !pad.tap);
            assert_eq!(pad.speed, 0.3);
            assert_eq!(pad.resolution_x, NonZeroU32::new(42));
            assert_eq!(active.pads.default.resolution_x, None);
        });
        mask.thread_set_mask().unwrap();
    }
}
