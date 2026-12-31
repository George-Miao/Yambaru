//! One logical keyboard per seat. Preparation owns no live XKB or Wayland
//! objects.

mod bindings;
mod catalog;
mod guide;
mod map;
mod policy;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::num::NonZeroU16;
use std::sync::Arc;
use std::{fmt, io};

use yambaru_core::scene::WindowScope;

use self::bindings::Plan;
pub(super) use self::bindings::{Gate, Release, Route, Scope};
pub(in crate::session) use self::catalog::{Mode, search_char};
pub(in crate::session) use self::guide::{Guide, GuideRow};
pub(super) use self::policy::{Masks, Policy};

const F12: u32 = 88;
pub(in crate::session) const ESC: u32 = 1;
const SUPER: Modifiers = Modifiers {
    logo: true,
    ctrl: false,
    alt: false,
    shift: false,
};

#[derive(Clone, PartialEq, Eq)]
pub struct Profile {
    pub rules: Option<String>,
    pub model: Option<String>,
    pub layouts: Vec<String>,
    pub variants: Vec<String>,
    pub options: Vec<String>,
    pub memory: Memory,
    pub repeat_delay_ms: u32,
    pub repeat_rate_hz: u32,
    pub caps_lock: Option<bool>,
    pub num_lock: Option<bool>,

    /// Omission retains the workspace shortcuts. An empty list clears them.
    pub bindings: Option<Vec<Binding>>,

    /// Offer the built-in switch chords only where XKB can produce them.
    pub default_switches: bool,

    /// Private one-command tables entered by a desktop shortcut.
    pub modes: BTreeMap<String, Vec<Binding>>,
}

impl fmt::Debug for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Profile")
            .field("layouts", &self.layouts)
            .field("bindings", &self.bindings)
            .field("default_switches", &self.default_switches)
            .field("modes", &self.modes.len())
            .finish_non_exhaustive()
    }
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            rules: None,
            model: None,
            layouts: Vec::new(),
            variants: Vec::new(),
            options: Vec::new(),
            memory: Memory::Global,
            repeat_delay_ms: 400,
            repeat_rate_hz: 25,
            caps_lock: None,
            num_lock: None,
            bindings: None,
            default_switches: false,
            modes: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Memory {
    #[default]
    Global,

    PerWindow,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Binding {
    pub key: Key,
    pub modifiers: Modifiers,
    pub action: Action,
    pub trigger: Trigger,
    pub cooldown_ms: u32,

    /// Optional text for the private shortcut guide, never a command preview.
    pub label: Option<Arc<str>>,
}

impl fmt::Debug for Binding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Binding")
            .field("key", &self.key)
            .field("modifiers", &self.modifiers)
            .field("action", &self.action.title())
            .field("trigger", &self.trigger)
            .field("cooldown_ms", &self.cooldown_ms)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Key {
    /// Physical Linux evdev code, before the XKB offset.
    Code(u32),

    /// XKB keysym at level zero in the active layout.
    Symbol(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Modifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub logo: bool,
}

#[derive(Clone, PartialEq, Eq)]
pub enum Action {
    ShortcutHelp,
    EnterMode(Arc<str>),
    Overview,
    SwitchWindow(WindowScope),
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
    FocusWorkspace(NonZeroU16),
    MoveToWorkspace(NonZeroU16),
    MoveColumnToWorkspace(NonZeroU16),
    MoveColumnToPreviousWorkspace,
    MoveColumnToNextWorkspace,
    MoveWorkspaceUp,
    MoveWorkspaceDown,
    NextLayout,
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
    ToggleWindowTag(Arc<str>),
    ToggleWorkspaceSubscription(Arc<str>),
    ToggleMaximized,
    ToggleFullscreen,
    ToggleSimulatedFullscreen,
    Minimize,
    RestoreMinimized,
    Stash,
    ToggleScratchpad,
    CycleScratchpad,
    Scratchpad {
        name: Arc<str>,
        command: Arc<[String]>,
    },
    ToggleScratchWorkspace,
    PreviousWorkspace,
    NextWorkspace,
    MoveToPreviousWorkspace,
    MoveToNextWorkspace,
    Close,
    Lock,
    StopSharing,
    SwitchSharing,
    AssistWindow {
        app_id: Arc<str>,
        command: Arc<[String]>,
    },
    GlobalShortcut {
        app_id: Arc<str>,
        name: Arc<str>,
    },
    StopGlobalShortcuts,
    TogglePresentation,
    ZoomIn,
    ZoomOut,
    ResetZoom,
    Screenshot,
    ScreenshotOutput,
    ScreenshotWindow,
    Quit,
    Spawn(Arc<[String]>),
    ReplaceTerminal {
        app_id: Arc<str>,
        command: Arc<[String]>,
    },
}

impl fmt::Debug for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.title())
    }
}

/// A committed shortcut whose effect belongs to the session host.
#[derive(Clone, PartialEq, Eq)]
pub enum Request {
    Spawn(Arc<[String]>),
    ReplaceTerminal {
        window: yambaru_core::WindowId,
        command: Arc<[String]>,
    },
    Scratchpad {
        name: Arc<str>,
        command: Arc<[String]>,
    },
    Assist {
        id: u64,
        command: Arc<[String]>,
    },
    Quit,
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Spawn(_) => "Spawn",
            Self::ReplaceTerminal { .. } => "ReplaceTerminal",
            Self::Scratchpad { .. } => "Scratchpad",
            Self::Assist { .. } => "Assist",
            Self::Quit => "Quit",
        })
    }
}

/// Validate an executable and its literal arguments, without shell parsing.
pub fn validate_command(argv: &[String]) -> io::Result<()> {
    if argv.first().is_none_or(|program| program.trim().is_empty()) {
        return Err(invalid("command needs a nonblank program"));
    }
    if argv.iter().any(|arg| arg.contains('\0')) {
        return Err(invalid("command arguments cannot contain NUL"));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Trigger {
    #[default]
    Press,

    Release,
    Repeat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status<'a> {
    pub group: u32,
    pub name: &'a str,
    pub memory: Memory,
    pub repeat_delay_ms: u32,
    pub repeat_rate_hz: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Locks {
    caps: Option<bool>,
    num: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Repeat {
    delay: u32,
    rate: u32,
}

/// A complete, validated publication. Only owned values cross the parser
/// thread.
#[derive(Debug)]
pub struct Prepared {
    text: String,
    names: Vec<String>,
    bindings: Plan,
    memory: Memory,
    locks: Locks,
    repeat: Repeat,
}

impl Prepared {
    /// A protective stop shortcut must be usable in every effective layout
    /// before a desktop can enable sharing.
    pub fn can_stop_sharing(&self) -> bool {
        self.bindings.can_stop_sharing
    }

    /// Every effective layout has a reachable base shortcut to revoke grants.
    pub fn can_stop_global_shortcuts(&self) -> bool {
        self.bindings.can_stop_global_shortcuts
    }

    /// Includes a stop-only profile, even if its stop chord is unreachable.
    pub fn has_global_shortcuts(&self) -> bool {
        self.bindings.has_global_shortcuts
    }

    /// Every effective layout has a reachable restore shortcut.
    pub fn can_restore_minimized(&self) -> bool {
        self.bindings.can_restore_minimized
    }

    /// Every effective layout can summon a scratchpad and release it from the
    /// pool.
    pub fn can_recover_scratchpad(&self) -> bool {
        self.bindings.can_recover_scratchpad
    }
}

impl Profile {
    /// Defaults for an explicit desktop session. A configured list replaces
    /// all bindings, including the common workspace shortcuts.
    pub fn desktop() -> Self {
        let bindings = workspace_bindings()
            .chain([
                shortcut(59, Action::ShortcutHelp),
                Binding {
                    label: Some("Open terminal".into()),
                    ..shortcut(28, Action::Spawn(Arc::from([String::from("foot")])))
                },
                shortcut(16, Action::Close),
                shortcut(38, Action::Lock),
                shifted(31, Action::StopSharing),
                shortcut(25, Action::Screenshot),
                shifted(25, Action::ScreenshotOutput),
                with_ctrl(25, Action::ScreenshotWindow),
                shifted(16, Action::Quit),
                shortcut(57, Action::ToggleLayout),
                shortcut(47, Action::ToggleVertical),
                shortcut(34, Action::ToggleGrid),
                shortcut(48, Action::ToggleSplit),
                shifted(48, Action::RotateSplit),
                with_ctrl(48, Action::CycleSplit),
                shortcut(26, Action::StackLeft),
                shortcut(27, Action::Unstack),
                shortcut(15, Action::ToggleTabs),
                shortcut(19, Action::CycleWidth),
                shortcut(17, Action::ToggleFit),
                shifted(19, Action::CycleHeight),
                with_ctrl(19, Action::ResetHeight),
                shifted(57, Action::ToggleFloating),
                shortcut(20, Action::ToggleAlwaysOnTop),
                shifted(20, Action::ToggleSticky),
                shortcut(50, Action::ToggleMaximized),
                shifted(50, Action::ToggleMonocle),
                shortcut(33, Action::ToggleFullscreen),
                shifted(33, Action::ToggleSimulatedFullscreen),
                shortcut(35, Action::Minimize),
                shifted(35, Action::RestoreMinimized),
                shifted(12, Action::Stash),
                shortcut(12, Action::ToggleScratchpad),
                with_ctrl(12, Action::CycleScratchpad),
                shortcut(104, Action::PreviousWorkspace),
                shortcut(109, Action::NextWorkspace),
                shifted(104, Action::MoveToPreviousWorkspace),
                shifted(109, Action::MoveToNextWorkspace),
            ])
            .collect();
        Self {
            bindings: Some(bindings),
            default_switches: true,
            ..Self::default()
        }
    }

    /// Compile and validate the exact text Smithay will install, including all
    /// physical and symbolic shortcuts in every effective layout.
    pub fn prepare(self) -> io::Result<Prepared> {
        if !(1..=5000).contains(&self.repeat_delay_ms) || self.repeat_rate_hz > 100 {
            return Err(invalid("keyboard repeat delay or rate out of range"));
        }
        let (text, map) = map::compile(&self)?;
        let names = map::names(&map)?;
        let commands = self
            .bindings
            .unwrap_or_else(|| workspace_bindings().collect());
        let bindings = Plan::compile(&map, commands, self.default_switches, self.modes)?;
        Ok(Prepared {
            text,
            names,
            bindings,
            memory: self.memory,
            locks: Locks {
                caps: self.caps_lock,
                num: self.num_lock,
            },
            repeat: Repeat {
                delay: self.repeat_delay_ms,
                rate: self.repeat_rate_hz,
            },
        })
    }
}

fn workspace_bindings() -> impl Iterator<Item = Binding> {
    [
        shortcut(24, Action::Overview),
        shortcut(105, Action::FocusLeft),
        shortcut(106, Action::FocusRight),
        shortcut(103, Action::FocusUp),
        shortcut(108, Action::FocusDown),
    ]
    .into_iter()
}

fn switch_bindings() -> impl Iterator<Item = Binding> {
    [
        (15, WindowScope::Global),
        (15, WindowScope::Workspace),
        (15, WindowScope::Output),
        (41, WindowScope::App),
    ]
    .into_iter()
    .flat_map(|(code, scope)| {
        [false, true].map(|shift| Binding {
            modifiers: Modifiers {
                alt: true,
                ctrl: scope == WindowScope::Workspace,
                logo: scope == WindowScope::Output,
                shift,
            },
            ..shortcut(code, Action::SwitchWindow(scope))
        })
    })
}

fn shortcut(code: u32, action: Action) -> Binding {
    Binding {
        key: Key::Code(code),
        modifiers: SUPER,
        action,
        trigger: Trigger::Press,
        cooldown_ms: 0,
        label: None,
    }
}

fn shifted(code: u32, action: Action) -> Binding {
    Binding {
        modifiers: Modifiers {
            shift: true,
            ..SUPER
        },
        ..shortcut(code, action)
    }
}

fn with_ctrl(code: u32, action: Action) -> Binding {
    Binding {
        modifiers: Modifiers {
            ctrl: true,
            ..SUPER
        },
        ..shortcut(code, action)
    }
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, reason)
}
