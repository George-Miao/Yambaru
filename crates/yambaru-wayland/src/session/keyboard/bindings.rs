use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use smithay::input::keyboard::{ModifiersState, xkb};
use yambaru_core::scene::valid_shortcut_name;

use super::catalog::Catalog;
use super::{
    Action, Binding, ESC, F12, Key, Modifiers, Policy, SUPER, Trigger, invalid, validate_command,
    workspace_bindings,
};
use crate::native::VtKey;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::session) enum Scope {
    Plain,
    Workspace,
    Desktop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::session) enum Gate {
    Block,
    BlockedDesktop,
    Scratchpad,
    Locker,
    Inhibited,
    InhibitedDesktop,
    Guarded(Scope),
    Open(Scope),
}

impl Action {
    pub(in crate::session) fn edits_window(&self) -> bool {
        matches!(
            self,
            Self::MoveToPreviousWorkspace
                | Self::MoveToNextWorkspace
                | Self::MoveColumnLeft
                | Self::MoveColumnRight
                | Self::MoveColumnToFirst
                | Self::MoveColumnToLast
                | Self::MoveWindowUpOrToPreviousWorkspace
                | Self::MoveWindowDownOrToNextWorkspace
                | Self::CenterColumn
                | Self::CenterVisibleColumns
                | Self::DecreaseColumnWidth
                | Self::IncreaseColumnWidth
                | Self::DecreaseWindowHeight
                | Self::IncreaseWindowHeight
                | Self::ConsumeOrExpelLeft
                | Self::ConsumeOrExpelRight
                | Self::MoveToWorkspace(_)
                | Self::MoveColumnToWorkspace(_)
                | Self::MoveColumnToPreviousWorkspace
                | Self::MoveColumnToNextWorkspace
                | Self::MoveWorkspaceUp
                | Self::MoveWorkspaceDown
                | Self::RotateSplit
                | Self::CycleSplit
                | Self::IncreaseMasterCount
                | Self::DecreaseMasterCount
                | Self::CycleMasterWidth
                | Self::StackLeft
                | Self::Unstack
                | Self::ToggleTabs
                | Self::CycleWidth
                | Self::ToggleFit
                | Self::CycleHeight
                | Self::ResetHeight
                | Self::ToggleFloating
                | Self::ToggleAlwaysOnTop
                | Self::ToggleSticky
                | Self::ToggleWindowTag(_)
                | Self::ToggleWorkspaceSubscription(_)
                | Self::ToggleMaximized
                | Self::ToggleFullscreen
                | Self::ToggleSimulatedFullscreen
                | Self::Minimize
                | Self::RestoreMinimized
        ) || self.scratchpad()
    }

    fn scratchpad(&self) -> bool {
        matches!(
            self,
            Self::Stash | Self::ToggleScratchpad | Self::CycleScratchpad | Self::Scratchpad { .. }
        )
    }

    fn desktop_press(&self) -> bool {
        self.edits_window()
            || matches!(
                self,
                Self::ShortcutHelp
                    | Self::EnterMode(_)
                    | Self::SwitchWindow(_)
                    | Self::ToggleScratchWorkspace
                    | Self::ReplaceTerminal { .. }
                    | Self::ToggleVertical
                    | Self::ToggleGrid
                    | Self::ToggleMonocle
                    | Self::ToggleDeck
                    | Self::ToggleSplit
                    | Self::SwitchSharing
                    | Self::AssistWindow { .. }
                    | Self::GlobalShortcut { .. }
                    | Self::TogglePresentation
                    | Self::ZoomIn
                    | Self::ZoomOut
                    | Self::ResetZoom
                    | Self::Screenshot
                    | Self::ScreenshotOutput
                    | Self::ScreenshotWindow
            )
    }

    pub(super) fn protective(&self) -> bool {
        matches!(
            self,
            Self::Lock | Self::StopSharing | Self::StopGlobalShortcuts
        )
    }
}

fn validate_scratchpads<'a>(bindings: impl Iterator<Item = &'a Binding>) -> io::Result<()> {
    let mut commands = BTreeMap::new();
    for binding in bindings {
        let Action::Scratchpad { name, command } = &binding.action else {
            continue;
        };
        if !valid_shortcut_name(name) {
            return Err(invalid(
                "scratchpad names require 1-64 ASCII letters, digits, dots, hyphens or underscores",
            ));
        }
        validate_command(command)?;
        if commands
            .insert(name, command)
            .is_some_and(|old| old != command)
        {
            return Err(invalid("conflicting commands for the same scratchpad name"));
        }
    }
    Ok(())
}

impl Gate {
    fn allows_protection(self) -> bool {
        matches!(
            self,
            Self::Open(Scope::Desktop)
                | Self::Guarded(Scope::Desktop)
                | Self::BlockedDesktop
                | Self::Scratchpad
                | Self::InhibitedDesktop
        )
    }

    fn admits(self, action: &Action) -> bool {
        matches!(self, Self::Open(scope) if scope != Scope::Plain || *action == Action::NextLayout)
    }
}

#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub(in crate::session) enum Route<I> {
    Forward,
    Ime(I),
    Consume,
    Fire(Action),
    Pad(PadPress),
    Release(Release),
    Callback,
    Escape,
}

/// A blocked press can reverse only the dismissal being presented. Resolve
/// the live name before touching the command's shared cooldown.
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub(in crate::session) struct PadPress(Rc<Command>);

impl PadPress {
    pub(in crate::session) fn commit(
        self,
        now: Instant,
        accepts: impl FnOnce(&Action) -> bool,
    ) -> Option<Action> {
        if !accepts(&self.0.binding.action) {
            return None;
        }
        self.0.fire(now)
    }
}

/// A paired up, not permission to run a shortcut. The caller can drop this
/// while the source is being retired, without advancing the shared cooldown.
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub(in crate::session) struct Release {
    device: u64,
    code: u32,
    command: Rc<Command>,
    at: Instant,
}

impl Release {
    pub(in crate::session) fn matches(&self, device: u64, code: u32) -> bool {
        self.device == device && self.code == code
    }

    pub(in crate::session) fn commit(self, gate: Gate) -> Option<Action> {
        if !gate.admits(&self.command.binding.action) {
            return None;
        }
        self.command.fire(self.at)
    }
}

pub(super) type Chord = (u32, Modifiers, u32);
pub(super) type Resolved = (Binding, Vec<Chord>);

#[derive(Debug)]
pub(super) struct Plan {
    pub(super) can_stop_sharing: bool,
    pub(super) can_stop_global_shortcuts: bool,
    pub(super) has_global_shortcuts: bool,
    pub(super) can_restore_minimized: bool,
    pub(super) can_unzoom: bool,
    pub(super) can_recover_scratchpad: bool,
    commands: Vec<Resolved>,
    catalog: Catalog,
    blocked: BTreeMap<(u32, u32), ModifiersState>,
}

// A navigation or drag consumes both edges without touching the seat's XKB
// state. Resolve held modifiers against this profile (including remapped
// Super) for chord validation and protective shortcuts during a grab.
// Never publish them to a client.
fn blocked_modifiers(map: &xkb::Keymap) -> BTreeMap<(u32, u32), ModifiersState> {
    let mut modifiers = BTreeMap::new();
    let mut state = xkb::State::new(map);
    map.key_for_each(|_, key| {
        let Some(code) = key.raw().checked_sub(8) else {
            return;
        };
        for group in 0..map.num_layouts() {
            state.update_mask(0, 0, 0, 0, 0, group);
            if state.update_key(key, xkb::KeyDirection::Down) & xkb::STATE_MODS_DEPRESSED != 0 {
                let mut mods = ModifiersState::default();
                mods.update_with(&state);
                modifiers.insert((code, group), mods);
            }
            state.update_key(key, xkb::KeyDirection::Up);
        }
    });
    modifiers
}

impl Modifiers {
    fn with(mut self, mods: &ModifiersState) -> Option<Self> {
        if mods.iso_level3_shift || mods.iso_level5_shift {
            return None;
        }
        self.include(mods);
        Some(self)
    }

    fn include(&mut self, mods: &ModifiersState) {
        self.ctrl |= mods.ctrl;
        self.alt |= mods.alt;
        self.shift |= mods.shift;
        self.logo |= mods.logo;
    }
}

// Require a mapped evdev keyboard key, not a button, an XKB placeholder
// or a modifier. Only count modifier keys that can form the exact chord
// even during a grab, when the seat's XKB state is not updated.
pub(super) fn reachable(
    map: &xkb::Keymap,
    blocked: &BTreeMap<(u32, u32), ModifiersState>,
    (code, required, group): Chord,
) -> bool {
    // Linux input-event-codes.h interleaves keyboard and button domains.
    // A keymap can assign a symbol even to a button.
    const KEY_ESC: u32 = 1;
    const BTN_MISC: u32 = 0x100;
    const KEY_OK: u32 = 0x160;
    const BTN_DPAD_UP: u32 = 0x220;
    const KEY_ALS_TOGGLE: u32 = 0x230;
    const BTN_TRIGGER_HAPPY: u32 = 0x2c0;
    let mapped = |key: u32| {
        matches!(key, KEY_ESC..BTN_MISC | KEY_OK..BTN_DPAD_UP | KEY_ALS_TOGGLE..BTN_TRIGGER_HAPPY)
            && map
                .key_get_syms_by_level((key + 8).into(), group, 0)
                .iter()
                .any(|symbol| symbol.raw() != 0)
    };
    if blocked.contains_key(&(code, group)) || !mapped(code) {
        return false;
    }
    // XKB may put Super on physical Alt, for example. An Fn chord must
    // have a realization without physical Ctrl, without physical Alt, or
    // with a physical Shift/Super key that contributes to the chord.
    let mut console = matches!(VtKey::from(code), VtKey::Function(_));
    let mut available = Modifiers::default();
    let mut without_ctrl = Modifiers::default();
    let mut without_alt = Modifiers::default();
    for (&(key, layout), mods) in blocked {
        if layout != group || required.with(mods) != Some(required) || !mapped(key) {
            continue;
        }
        available.include(mods);
        if console {
            let physical = VtKey::from(key);
            if physical == VtKey::ShiftOrSuper && (mods.ctrl || mods.alt || mods.shift || mods.logo)
            {
                console = false;
                continue;
            }
            if physical != VtKey::Ctrl {
                without_ctrl.include(mods);
            }
            if physical != VtKey::Alt {
                without_alt.include(mods);
            }
        }
    }
    if console {
        without_ctrl == required || without_alt == required
    } else {
        available == required
    }
}

impl Plan {
    pub(super) fn workspace(map: &xkb::Keymap) -> Self {
        let groups = map.num_layouts();
        Self {
            can_stop_sharing: false,
            can_stop_global_shortcuts: false,
            has_global_shortcuts: false,
            can_restore_minimized: false,
            can_unzoom: false,
            can_recover_scratchpad: false,
            catalog: Catalog::default(),
            commands: workspace_bindings()
                .map(|binding| {
                    let Key::Code(code) = binding.key else {
                        unreachable!("workspace defaults are physical keys")
                    };
                    let chords = (0..groups).map(|group| (code, SUPER, group)).collect();
                    (binding, chords)
                })
                .collect(),
            blocked: blocked_modifiers(map),
        }
    }

    pub(super) fn compile(
        map: &xkb::Keymap,
        commands: Vec<Binding>,
        default_switches: bool,
        modes: BTreeMap<String, Vec<Binding>>,
    ) -> io::Result<Self> {
        if modes.len() > 32 {
            return Err(invalid("expected at most 32 keyboard modes"));
        }
        for (name, bindings) in &modes {
            if !(1..=32).contains(&name.len())
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            {
                return Err(invalid(
                    "mode names require 1-32 ASCII letters, digits, hyphens or underscores",
                ));
            }
            if !(1..=64).contains(&bindings.len()) {
                return Err(invalid("expected 1-64 shortcuts per keyboard mode"));
            }
        }
        let all = || commands.iter().chain(modes.values().flatten());
        validate_scratchpads(all())?;
        let scratchpad = all().any(|binding| binding.action.scratchpad());
        let minimize = all().any(|binding| binding.action == Action::Minimize);
        let zoom = all().any(|binding| binding.action == Action::ZoomIn);

        let blocked = blocked_modifiers(map);
        let resolved = Table::Base { default_switches }.resolve(map, &blocked, commands)?;
        let has_global_shortcuts = validate_globals(&resolved, map.num_layouts())?;
        let mut tables = BTreeMap::new();
        if !modes.is_empty() {
            let protected = resolved
                .iter()
                .filter(|(binding, _)| binding.action.protective())
                .flat_map(|(_, chords)| chords.iter().copied())
                .collect();
            for (name, bindings) in modes {
                let entries = Table::Mode(&protected).resolve(map, &blocked, bindings)?;
                tables.insert(name, entries);
            }
        }

        // A private command may hide a window, but only a base shortcut
        // guarantees that it can be recovered after leaving the mode.
        let in_every_layout = |actions: &[Action]| {
            (0..map.num_layouts()).all(|group| {
                resolved.iter().any(|(binding, chords)| {
                    actions.contains(&binding.action)
                        && chords
                            .iter()
                            .any(|&chord| chord.2 == group && reachable(map, &blocked, chord))
                })
            })
        };
        let can_restore_minimized = in_every_layout(&[Action::RestoreMinimized]);
        if !can_restore_minimized && minimize {
            return Err(invalid(
                "minimize requires a reachable restore-minimized shortcut in every layout",
            ));
        }
        let can_unzoom = in_every_layout(&[Action::ZoomOut, Action::ResetZoom]);
        if zoom && !can_unzoom {
            return Err(invalid(
                "zoom-in requires a reachable zoom-out or reset-zoom shortcut in every layout",
            ));
        }
        if scratchpad
            && !(in_every_layout(&[Action::Stash]) && in_every_layout(&[Action::ToggleScratchpad]))
        {
            return Err(invalid(
                "scratchpads require reachable stash and toggle-scratchpad shortcuts in every \
                 layout",
            ));
        }
        Ok(Self {
            can_stop_sharing: in_every_layout(&[Action::StopSharing]),
            can_stop_global_shortcuts: has_global_shortcuts
                && in_every_layout(&[Action::StopGlobalShortcuts]),
            has_global_shortcuts,
            can_restore_minimized,
            can_unzoom,
            can_recover_scratchpad: scratchpad,
            catalog: Catalog::compile(map, &blocked, &resolved, &tables)?,
            commands: resolved,
            blocked,
        })
    }
}

// Table resolution checks individual chords. A symbolic binding must also
// have a realization in every layout, without a second grant for the pair.
fn validate_globals(commands: &[Resolved], groups: u32) -> io::Result<bool> {
    let mut pairs = BTreeSet::new();
    let mut stop = false;
    for (binding, chords) in commands {
        match &binding.action {
            Action::StopGlobalShortcuts => stop = true,
            Action::GlobalShortcut { app_id, name } => {
                if !valid_shortcut_name(name) {
                    return Err(invalid(
                        "global shortcut name requires 1-64 ASCII letters, digits, dots, hyphens \
                         or underscores",
                    ));
                }
                if !pairs.insert((app_id, name)) {
                    return Err(invalid(
                        "duplicate global shortcut for the same app_id and name",
                    ));
                }
                if !(0..groups).all(|group| chords.iter().any(|chord| chord.2 == group)) {
                    return Err(invalid("global shortcut must be reachable in every layout"));
                }
            }
            _ => {}
        }
    }
    Ok(stop || !pairs.is_empty())
}

// Chords are unique within a table. A mode can reuse a base shortcut
// unless that shortcut must remain live even over a modal grab.
enum Table<'a> {
    Base { default_switches: bool },
    Mode(&'a BTreeSet<Chord>),
}

impl Table<'_> {
    fn resolve(
        self,
        map: &xkb::Keymap,
        blocked: &BTreeMap<(u32, u32), ModifiersState>,
        commands: Vec<Binding>,
    ) -> io::Result<Vec<Resolved>> {
        let mut keys = BTreeSet::new();
        let nested = matches!(self, Self::Mode(_));
        let defaults = matches!(
            self,
            Self::Base {
                default_switches: true
            }
        )
        .then(super::switch_bindings)
        .into_iter()
        .flatten();
        let mut resolved = Vec::with_capacity(commands.len() + defaults.size_hint().0);
        let explicit = commands.len();
        for (index, binding) in commands.into_iter().chain(defaults).enumerate() {
            let implicit = index >= explicit;
            if let Some(label) = &binding.label
                && (!(1..=96).contains(&label.len())
                    || label.trim() != label.as_ref()
                    || label.chars().any(char::is_control))
            {
                return Err(invalid(
                    "shortcut label requires 1-96 bytes without controls or surrounding whitespace",
                ));
            }
            let requires_super = matches!(
                binding.action,
                Action::GlobalShortcut { .. } | Action::AssistWindow { .. }
            );
            if nested && (requires_super || binding.action == Action::StopGlobalShortcuts) {
                return Err(invalid("this shortcut requires a base binding"));
            }
            if requires_super && !binding.modifiers.logo {
                return Err(invalid("application shortcuts require Super"));
            }
            if let Action::GlobalShortcut { app_id, .. }
            | Action::AssistWindow { app_id, .. }
            | Action::ReplaceTerminal { app_id, .. } = &binding.action
                && (!(1..=255).contains(&app_id.len())
                    || !app_id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')))
            {
                return Err(invalid(
                    "shortcut app_id requires 1-255 ASCII letters, digits, dots, hyphens or \
                     underscores",
                ));
            }
            let mode_key = nested || matches!(binding.action, Action::EnterMode(_));
            if mode_key && (binding.trigger != Trigger::Press || binding.cooldown_ms != 0) {
                return Err(invalid("mode shortcuts require a press without cooldown"));
            }
            if (requires_super || binding.action.protective())
                && (binding.trigger != Trigger::Press || binding.cooldown_ms != 0)
            {
                return Err(invalid("this shortcut requires a press without cooldown"));
            }
            if binding.action.desktop_press() && binding.trigger != Trigger::Press {
                return Err(invalid("this desktop action requires a press"));
            }
            if binding.cooldown_ms > 60_000 {
                return Err(invalid("keyboard cooldown exceeds 60000 ms"));
            }
            if binding.trigger == Trigger::Repeat
                && matches!(
                    binding.action,
                    Action::Close | Action::Quit | Action::Spawn(_)
                )
            {
                return Err(invalid("close, quit and spawn shortcuts cannot repeat"));
            }
            if let Action::Spawn(command) | Action::ReplaceTerminal { command, .. } =
                &binding.action
            {
                validate_command(command)?;
            }
            if let Action::AssistWindow { command, .. } = &binding.action {
                validate_command(command)?;
                if !Path::new(&command[0]).is_absolute() {
                    return Err(invalid(
                        "assist-window requires an absolute executable path",
                    ));
                }
            }
            if let Action::ToggleWindowTag(name) | Action::ToggleWorkspaceSubscription(name) =
                &binding.action
                && !valid_shortcut_name(name)
            {
                return Err(invalid(
                    "tag names require 1-64 ASCII letters, digits, dots, hyphens or underscores",
                ));
            }
            let modifiers = binding.modifiers;
            let switching = matches!(binding.action, Action::SwitchWindow(_));
            if nested && switching {
                return Err(invalid(
                    "window switching cannot start from a keyboard mode",
                ));
            }
            if switching && !modifiers.alt {
                return Err(invalid("window switching requires Alt"));
            }
            let matches = match resolve(map, &binding.key) {
                Ok(matches) => matches,
                Err(_) if implicit => continue,
                Err(error) => return Err(error),
            };
            let ctrl_alt = modifiers.ctrl && modifiers.alt && !modifiers.shift && !modifiers.logo;
            let mut chords = Vec::with_capacity(matches.len());
            for (code, group) in matches {
                let function = matches!(VtKey::from(code), VtKey::Function(_));
                if code == F12
                    || (function && ctrl_alt)
                    || (code == ESC && (modifiers == SUPER || switching))
                    || (nested && matches!(code, ESC | 104 | 109))
                {
                    return Err(invalid("reserved keyboard shortcut"));
                }
                let chord = (code, modifiers, group);
                if let Self::Mode(protected) = self
                    && protected.contains(&chord)
                {
                    return Err(invalid(
                        "mode shortcut conflicts with a protective shortcut",
                    ));
                }
                // A remap can make the reserved physical chord the only
                // way to invoke an apparently unrelated action, even Lock.
                if (function || switching || mode_key || requires_super)
                    && !reachable(map, blocked, chord)
                {
                    if implicit {
                        continue;
                    }
                    return Err(invalid("unreachable keyboard shortcut"));
                }
                if !keys.insert(chord) {
                    return Err(invalid("conflicting keyboard shortcuts"));
                }
                let key = (code + 8).into();
                if binding.trigger == Trigger::Repeat && !map.key_repeats(key) {
                    return Err(invalid("XKB key does not repeat"));
                }
                // A swallowed down must not secretly operate an XKB action.
                let mut state = xkb::State::new(map);
                let mask = ModifiersState {
                    ctrl: modifiers.ctrl,
                    alt: modifiers.alt,
                    shift: modifiers.shift,
                    logo: modifiers.logo,
                    ..Default::default()
                }
                .serialize_back(&state);
                state.update_mask(mask.depressed, 0, 0, 0, 0, group);
                if state.update_key(key, xkb::KeyDirection::Down) != 0
                    || state.update_key(key, xkb::KeyDirection::Up) != 0
                {
                    return Err(invalid("shortcut key changes XKB state"));
                }
                chords.push(chord);
            }
            if !chords.is_empty() {
                resolved.push((binding, chords));
            }
        }
        Ok(resolved)
    }
}

fn resolve(map: &xkb::Keymap, key: &Key) -> io::Result<Vec<(u32, u32)>> {
    const KEY_MAX: u32 = 0x2ff;
    match key {
        Key::Code(code) => {
            if !(1..=KEY_MAX).contains(code) || map.key_get_name((code + 8).into()).is_none() {
                return Err(invalid("invalid evdev key code"));
            }
            Ok((0..map.num_layouts()).map(|group| (*code, group)).collect())
        }
        Key::Symbol(name) => {
            if name.contains('\0') {
                return Err(invalid("invalid XKB keysym"));
            }
            let symbol = xkb::keysym_from_name(name, xkb::KEYSYM_NO_FLAGS);
            if symbol.raw() == 0 {
                return Err(invalid("unknown XKB keysym"));
            }
            let mut matches = Vec::new();
            map.key_for_each(|map, key| {
                if (9..=KEY_MAX + 8).contains(&key.raw()) {
                    for group in 0..map.num_layouts() {
                        if map.key_get_syms_by_level(key, group, 0).contains(&symbol) {
                            matches.push((key.raw() - 8, group));
                        }
                    }
                }
            });
            if matches.is_empty() {
                return Err(invalid("keysym absent from level zero of all layouts"));
            }
            Ok(matches)
        }
    }
}

// All physical realizations of a symbol share one cooldown. A held action owns
// its command through reload, including when the new map no longer binds it.
#[derive(Default)]
pub(super) struct Bindings {
    pub(super) can_restore_minimized: bool,
    pub(super) can_unzoom: bool,
    pub(super) can_recover_scratchpad: bool,
    pub(super) catalog: Catalog,
    commands: BTreeMap<Chord, Rc<Command>>,
    blocked: BTreeMap<(u32, u32), ModifiersState>,
}

impl Bindings {
    pub(super) fn install(&mut self, plan: Plan) {
        let mut resolved = BTreeMap::new();
        for (mut binding, chords) in plan.commands {
            // A label-only reload must not reset a command's shared cooldown.
            // The prepared catalog already owns the presentation text.
            binding.label = None;
            let command = self
                .commands
                .get(&chords[0])
                .filter(|old| old.binding == binding)
                .cloned()
                .unwrap_or_else(|| {
                    Rc::new(Command {
                        binding,
                        ready: Cell::new(None),
                    })
                });
            for chord in chords {
                resolved.insert(chord, command.clone());
            }
        }
        self.can_restore_minimized = plan.can_restore_minimized;
        self.can_unzoom = plan.can_unzoom;
        self.can_recover_scratchpad = plan.can_recover_scratchpad;
        self.commands = resolved;
        self.catalog = plan.catalog;
        self.blocked = plan.blocked;
    }
}

#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
struct Command {
    binding: Binding,
    ready: Cell<Option<Instant>>,
}

impl Command {
    fn fire(&self, now: Instant) -> Option<Action> {
        if self.ready.get().is_some_and(|ready| now < ready) {
            return None;
        }
        let cooldown = Duration::from_millis(self.binding.cooldown_ms.into());
        self.ready.set(Some(now + cooldown));
        Some(self.binding.action.clone())
    }
}

pub(super) struct Held<I> {
    device: u64,
    end: End<I>,
}

enum End<I> {
    Forward,
    Ime(I),
    Consume,
    BlockedModifier(ModifiersState, Gate),
    Release(Rc<Command>),
    Repeat { command: Rc<Command>, due: Instant },
}

impl<I> End<I> {
    fn suppress(&mut self) {
        if matches!(self, Self::Release(_) | Self::Repeat { .. }) {
            *self = Self::Consume;
        }
    }

    fn deadline(&self) -> Option<Instant> {
        let Self::Repeat { command, due } = self else {
            return None;
        };
        Some((*due).max(command.ready.get().unwrap_or(*due)))
    }
}

impl<I> Policy<I> {
    pub(in crate::session) fn accepts(&self, device: u64, code: u32, down: bool) -> bool {
        match self.held.get(&code) {
            Some(held) => !down && device == held.device,
            None => down,
        }
    }

    pub(in crate::session) fn first_held(&self) -> Option<(u64, u32)> {
        self.held
            .first_key_value()
            .map(|(&code, held)| (held.device, code))
    }

    pub(in crate::session) fn alt_held(&self, mods: &ModifiersState) -> bool {
        // A modifier pressed over a modal never reached XKB. Level-three
        // modifiers may prevent a chord but must not simulate an Alt release.
        mods.alt
            || self
                .held
                .values()
                .any(|held| matches!(&held.end, End::BlockedModifier(m, _) if m.alt))
    }

    pub(in crate::session) fn modal_modifiers(&self, mods: &ModifiersState) -> Option<Modifiers> {
        self.with_blocked(Modifiers::default().with(mods)?)
    }

    pub(in crate::session) fn escape_modifiers(&self, mods: &ModifiersState) -> bool {
        self.modal_modifiers(mods) == Some(SUPER)
    }

    fn with_blocked(&self, mut modifiers: Modifiers) -> Option<Modifiers> {
        for held in self.held.values() {
            if let End::BlockedModifier(mods, _) = &held.end {
                modifiers = modifiers.with(mods)?;
            }
        }
        Some(modifiers)
    }

    // XKB can retain a latched or locked modifier after the physical up.
    // Only keys passed to XKB can supply a modifier for an assistance grant.
    fn held_modifiers(&self, group: u32) -> Option<Modifiers> {
        let mut modifiers = Modifiers::default();
        for (&code, held) in &self.held {
            if !matches!(held.end, End::Forward) {
                return None;
            }
            modifiers = modifiers.with(self.bindings.blocked.get(&(code, group))?)?;
        }
        Some(modifiers)
    }

    fn guarded_chord(&self, gate: Gate, (code, modifiers, group): Chord) -> Option<Route<I>> {
        let physical = self.with_blocked(modifiers)?;
        let command = self.bindings.commands.get(&(code, physical, group))?;
        let action = &command.binding.action;
        if action.protective() {
            return Some(Route::Fire(action.clone()));
        }
        // Super pressed during a dismissal never reached the client or XKB.
        // Keep recognizing its toggle until the real up, not an unmodified
        // Minus key. Never turn a modifier swallowed by a different modal
        // into permission to run an application shortcut.
        let retained = gate == Gate::Open(Scope::Desktop) && physical != modifiers
            && self.held.values().all(|held| !matches!(held.end, End::BlockedModifier(_, origin) if origin != Gate::Scratchpad));
        if (gate == Gate::Scratchpad || retained)
            && matches!(action, Action::ToggleScratchpad | Action::Scratchpad { .. })
        {
            return Some(Route::Pad(PadPress(command.clone())));
        }
        None
    }

    pub(in crate::session) fn press(
        &mut self,
        device: u64,
        code: u32,
        gate: Gate,
        mods: ModifiersState,
        ime: Option<I>,
        now: Instant,
    ) -> Route<I>
    where
        I: Clone,
    {
        let modifiers = Modifiers {
            ctrl: mods.ctrl,
            alt: mods.alt,
            shift: mods.shift,
            logo: mods.logo,
        };
        let exact = !mods.iso_level3_shift && !mods.iso_level5_shift;
        let chord = (code, modifiers, mods.serialized.layout_effective);
        let (route, end) = if gate == Gate::Locker {
            (Route::Forward, End::Forward)
        } else if gate.allows_protection()
            && exact
            && let Some(route) = self.guarded_chord(gate, chord)
        {
            (route, End::Consume)
        } else if matches!(gate, Gate::Block | Gate::BlockedDesktop | Gate::Scratchpad) {
            let end = self
                .bindings
                .blocked
                .get(&(code, mods.serialized.layout_effective))
                .copied()
                .map_or(End::Consume, |mods| End::BlockedModifier(mods, gate));
            (Route::Consume, end)
        } else if matches!(gate, Gate::Inhibited | Gate::InhibitedDesktop)
            && code == ESC
            && self.escape_modifiers(&mods)
        {
            (Route::Escape, End::Consume)
        } else if code == F12
            && let Gate::Open(scope) | Gate::Guarded(scope) = gate
            && scope != Scope::Desktop
        {
            let route = if matches!(gate, Gate::Open(_)) {
                Route::Callback
            } else {
                Route::Consume
            };
            (route, End::Consume)
        } else if let Gate::Open(scope) | Gate::Guarded(scope) = gate
            && exact
            && let Some(command) = self.bindings.commands.get(&chord)
            && !command.binding.action.protective()
            && (scope == Scope::Desktop || !command.binding.action.desktop_press())
            && (scope != Scope::Plain || command.binding.action == Action::NextLayout)
        {
            // A modal may have swallowed a modifier that XKB never saw.
            // Such a key must neither complete nor alter an app's chord.
            if !gate.admits(&command.binding.action)
                || (matches!(command.binding.action, Action::GlobalShortcut { .. })
                    && self.with_blocked(modifiers) != Some(modifiers))
                || (matches!(command.binding.action, Action::AssistWindow { .. })
                    && (self.pending() || self.held_modifiers(chord.2) != Some(modifiers)))
            {
                (Route::Consume, End::Consume)
            } else if command.binding.trigger == Trigger::Release {
                (Route::Consume, End::Release(command.clone()))
            } else {
                let end = if command.binding.trigger == Trigger::Repeat && self.repeat.rate > 0 {
                    End::Repeat {
                        command: command.clone(),
                        due: now + Duration::from_millis(self.repeat.delay.into()),
                    }
                } else {
                    End::Consume
                };
                (command.fire(now).map_or(Route::Consume, Route::Fire), end)
            }
        } else if let Some(target) = ime {
            (Route::Ime(target.clone()), End::Ime(target))
        } else {
            (Route::Forward, End::Forward)
        };
        self.held.insert(code, Held { device, end });
        route
    }

    pub(in crate::session) fn release(
        &mut self,
        device: u64,
        code: u32,
        cancelled: bool,
        gate: Gate,
        now: Instant,
    ) -> Route<I> {
        if !self.accepts(device, code, false) {
            return Route::Consume;
        }
        match self.held.remove(&code).expect("matched original owner").end {
            End::Forward => Route::Forward,
            End::Ime(target) => Route::Ime(target),
            End::Release(command) if !cancelled && gate.admits(&command.binding.action) => {
                Route::Release(Release {
                    device,
                    code,
                    command,
                    at: now,
                })
            }
            _ => Route::Consume,
        }
    }

    // Revocation is not a logical up: another device may still hold the key.
    pub(in crate::session) fn revoke(&mut self, device: u64, code: u32) {
        if let Some(held) = self.held.get_mut(&code)
            && held.device == device
        {
            held.end.suppress();
        }
    }

    pub(in crate::session) fn suppress(&mut self) {
        for held in self.held.values_mut() {
            held.end.suppress();
        }
    }

    // A new client can receive focus without a pointer click (for example
    // by activation). Never redirect a held close to the replacement.
    pub(super) fn disarm_close(&mut self) {
        for held in self.held.values_mut() {
            if matches!(&held.end, End::Release(command) if command.binding.action == Action::Close)
            {
                held.end = End::Consume;
            }
        }
    }

    pub(super) fn stop_repeats(&mut self) {
        for held in self.held.values_mut() {
            if matches!(held.end, End::Repeat { .. }) {
                held.end = End::Consume;
            }
        }
    }

    pub(in crate::session) fn deadline(&self) -> Option<Instant> {
        self.held
            .values()
            .filter_map(|held| held.end.deadline())
            .min()
    }

    pub(in crate::session) fn tick(&mut self, gate: Gate, now: Instant) -> Option<Action> {
        if !matches!(gate, Gate::Open(_)) {
            self.suppress();
            return None;
        }
        let (_, held) = self
            .held
            .values_mut()
            .filter_map(|held| Some((held.end.deadline()?, held)))
            .filter(|(due, _)| *due <= now)
            .min_by_key(|(due, _)| *due)?;
        let End::Repeat { command, due } = &mut held.end else {
            unreachable!("only repeats have deadlines")
        };
        if !gate.admits(&command.binding.action) {
            held.end = End::Consume;
            return None;
        }
        // Never replay a backlog after the seat was busy.
        *due = now + Duration::from_nanos(1_000_000_000u64.div_ceil(self.repeat.rate.into()));
        command.fire(now)
    }
}
