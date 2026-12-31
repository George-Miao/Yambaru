//! Resolve the guide alongside the commands, before publishing the keymap.
//! Only the effective group is selected on the input path.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::Write;
use std::sync::Arc;
use std::{fmt, io};

use smithay::input::keyboard::{ModifiersState, XkbContext, xkb};
use yambaru_core::scene::WindowScope;

use super::bindings::{Chord, Resolved, reachable};
use super::{Action, Binding, ESC, Guide, GuideRow, Modifiers, Policy, SUPER, Trigger, invalid};

const PLAIN: Modifiers = Modifiers {
    logo: false,
    ..SUPER
};
const ALT: Modifiers = Modifiers { alt: true, ..PLAIN };

#[derive(Default)]
pub(super) struct Catalog(Vec<Layout>);

struct Layout {
    rows: Arc<[GuideRow]>,
    modes: BTreeMap<Arc<str>, Mode>,
    globals: Vec<Global>,
}

struct Global {
    app_id: Arc<str>,
    name: Arc<str>,
    row: usize,
}

#[derive(Clone)]
pub(in crate::session) struct Mode(Arc<Commands>);

struct Commands {
    name: Arc<str>,
    actions: BTreeMap<(u32, Modifiers), Action>,
    rows: Arc<[GuideRow]>,
}

impl Mode {
    pub(in crate::session) fn name(&self) -> &str {
        &self.0.name
    }

    pub(in crate::session) fn action(&self, code: u32, modifiers: Modifiers) -> Option<Action> {
        self.0.actions.get(&(code, modifiers)).cloned()
    }

    pub(in crate::session) fn guide(&self) -> Guide {
        Guide::new(self.0.rows.clone())
    }
}

impl fmt::Debug for Catalog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Catalog")
            .field("layouts", &self.0.len())
            .finish_non_exhaustive()
    }
}

impl Layout {
    fn global_trigger(&self, app_id: &str, name: &str) -> Option<&str> {
        let entry = self
            .globals
            .iter()
            .find(|entry| &*entry.app_id == app_id && &*entry.name == name)?;
        Some(&self.rows[entry.row].keys)
    }
}

impl<I> Policy<I> {
    pub(in crate::session) fn guide(&self, group: u32) -> Guide {
        Guide::new(self.bindings.catalog.0[group as usize].rows.clone())
    }

    // A grant outlives the focused window's current XKB group. Describe all
    // differing layouts up front rather than retaining a stale caption.
    pub(in crate::session) fn global_trigger(
        &self,
        app_id: &str,
        name: &str,
    ) -> Option<Cow<'_, str>> {
        let layouts = &self.bindings.catalog.0;
        let first = layouts.first()?.global_trigger(app_id, name)?;
        if layouts[1..]
            .iter()
            .all(|l| l.global_trigger(app_id, name) == Some(first))
        {
            return Some(Cow::Borrowed(first));
        }
        let mut caption = format!("Layout 1: {first}");
        for (index, layout) in layouts.iter().enumerate().skip(1) {
            let keys = layout.global_trigger(app_id, name)?;
            write!(&mut caption, "; Layout {}: {keys}", index + 1).unwrap();
        }
        Some(Cow::Owned(caption))
    }

    pub(in crate::session) fn mode(&self, group: u32, name: &str) -> Option<Mode> {
        self.bindings
            .catalog
            .0
            .get(group as usize)?
            .modes
            .get(name)
            .cloned()
    }
}

impl Catalog {
    pub(super) fn compile(
        map: &xkb::Keymap,
        blocked: &BTreeMap<(u32, u32), ModifiersState>,
        commands: &[Resolved],
        tables: &BTreeMap<String, Vec<Resolved>>,
    ) -> io::Result<Self> {
        let layouts = (0..map.num_layouts())
            .map(|group| layout(map, blocked, commands, tables, group))
            .collect::<io::Result<Vec<_>>>()?;
        // A valid keysym is still unusable if the prefix can never reach
        // this table in a layout that produces the symbol.
        for (name, entries) in tables {
            for (_, chords) in entries {
                if !chords
                    .iter()
                    .any(|&(_, _, group)| layouts[group as usize].modes.contains_key(name.as_str()))
                {
                    return Err(invalid("unreachable keyboard mode or mode shortcut"));
                }
            }
        }
        Ok(Self(layouts))
    }
}

// Follow only edges available in this layout. Publishing each table once
// also terminates cycles without storing references between open modes.
fn compile_modes<'a>(
    map: &xkb::Keymap,
    group: u32,
    tables: &'a BTreeMap<String, Vec<Resolved>>,
    mut pending: Vec<&'a Arc<str>>,
) -> io::Result<BTreeMap<Arc<str>, Mode>> {
    let mut modes = BTreeMap::new();
    while let Some(name) = pending.pop() {
        if modes.contains_key(name) {
            continue;
        }
        let entries = tables
            .get(name.as_ref())
            .ok_or_else(|| invalid("unknown keyboard mode"))?;
        let mut rows = Vec::new();
        let mut actions = BTreeMap::new();
        for (binding, chords) in entries {
            for &chord in chords {
                let (code, modifiers, layout) = chord;
                if layout != group {
                    continue;
                }
                if let Action::EnterMode(target) = &binding.action {
                    pending.push(target);
                }
                actions.insert((code, modifiers), binding.action.clone());
                rows.push(binding.row(map, chord, "Mode"));
            }
        }
        if rows.is_empty() {
            return Err(invalid(
                "keyboard mode has no available shortcuts in a reachable layout",
            ));
        }
        modes.insert(
            name.clone(),
            Mode(Arc::new(Commands {
                name: name.clone(),
                actions,
                rows: rows.into(),
            })),
        );
    }
    Ok(modes)
}

fn layout(
    map: &xkb::Keymap,
    blocked: &BTreeMap<(u32, u32), ModifiersState>,
    commands: &[Resolved],
    tables: &BTreeMap<String, Vec<Resolved>>,
    group: u32,
) -> io::Result<Layout> {
    let mut rows = Vec::new();
    let mut globals = Vec::new();
    let mut protected = Vec::new();
    let mut roots = Vec::new();
    let mut overview = false;
    let mut switcher = false;
    let mut picker = false;
    let mut help = false;
    let mut include = |action: &Action| match action {
        Action::Overview => overview = true,
        Action::SwitchWindow(_) => switcher = true,
        Action::Screenshot => picker = true,
        Action::ShortcutHelp => help = true,
        _ => {}
    };
    for (binding, chords) in commands {
        let first = rows.len();
        for &chord in chords {
            let (code, modifiers, layout) = chord;
            if group != layout || !reachable(map, blocked, chord) {
                continue;
            }
            include(&binding.action);
            if binding.action.protective() {
                protected.push((code, modifiers));
            }
            if let Action::EnterMode(name) = &binding.action {
                roots.push(name);
            }
            rows.push(binding.row(map, chord, "Desktop"));
        }
        if let Action::GlobalShortcut { app_id, name } = &binding.action
            && rows.len() != first
        {
            globals.push(Global {
                app_id: app_id.clone(),
                name: name.clone(),
                row: first,
            });
        }
    }

    let modes = compile_modes(map, group, tables, roots)?;
    for (name, mode) in &modes {
        for action in mode.0.actions.values() {
            include(action);
        }
        for row in &mode.0.rows[..] {
            rows.push(GuideRow {
                keys: row.keys.clone(),
                title: format!("{name}: {}", row.title),
                mode: row.mode,
                trigger: row.trigger,
            });
        }
    }

    // Inside a modal only protective shortcuts precede physical controls.
    let controls = |rows: &mut Vec<GuideRow>, mode, modifiers, actions: &[(u32, &str)]| {
        for &(code, title) in actions {
            let chord = (code, modifiers, group);
            if !protected.contains(&(code, modifiers)) && reachable(map, blocked, chord) {
                rows.push(GuideRow {
                    keys: keys(map, chord),
                    title: title.into(),
                    mode,
                    trigger: Trigger::Press,
                });
            }
        }
    };
    controls(
        &mut rows,
        "Desktop",
        SUPER,
        &[(ESC, "Release pointer and restore shortcuts")],
    );
    if !modes.is_empty() {
        controls(
            &mut rows,
            "Mode",
            PLAIN,
            &[
                (104, "Previous page"),
                (109, "Next page"),
                (ESC, "Exit keyboard mode"),
            ],
        );
    }
    if overview {
        controls(
            &mut rows,
            "Overview",
            PLAIN,
            &[
                (103, "Previous workspace"),
                (108, "Next workspace"),
                (28, "Select workspace"),
                (ESC, "Cancel overview"),
            ],
        );
        rows.push(GuideRow {
            keys: "Number row / keypad".into(),
            title: "Jump to workspace number".into(),
            mode: "Overview",
            trigger: Trigger::Press,
        });
    }
    if switcher {
        controls(
            &mut rows,
            "Switcher",
            ALT,
            &[
                (15, "Next window (or repeat opening key)"),
                (103, "Previous window"),
                (105, "Previous window"),
                (106, "Next window"),
                (108, "Next window"),
                (ESC, "Cancel switch"),
            ],
        );
        controls(
            &mut rows,
            "Switcher",
            Modifiers { shift: true, ..ALT },
            &[(15, "Previous window (or Shift with opening key)")],
        );
        rows.push(GuideRow {
            keys: "Alt".into(),
            title: "Select window".into(),
            mode: "Switcher",
            trigger: Trigger::Release,
        });
    }
    if picker {
        controls(
            &mut rows,
            "Picker",
            PLAIN,
            &[
                (46, "Toggle screenshot crosshair"),
                (28, "Capture display under pointer"),
                (ESC, "Cancel screenshot"),
            ],
        );
    }
    if help {
        controls(
            &mut rows,
            "Help",
            PLAIN,
            &[
                (103, "Previous shortcut"),
                (108, "Next shortcut"),
                (104, "Previous page"),
                (109, "Next page"),
                (102, "First shortcut"),
                (107, "Last shortcut"),
                (14, "Delete last search character"),
                (ESC, "Close shortcut help"),
            ],
        );
        rows.push(GuideRow {
            keys: "Printable text".into(),
            title: "Filter shortcuts".into(),
            mode: "Help",
            trigger: Trigger::Press,
        });
    }
    Ok(Layout {
        rows: rows.into(),
        modes,
        globals,
    })
}

impl Binding {
    fn row(&self, map: &xkb::Keymap, chord: Chord, mode: &'static str) -> GuideRow {
        let title = match (&self.label, &self.action) {
            (Some(label), _) => label.to_string(),
            (None, Action::EnterMode(name)) => format!("Enter mode {name}"),
            (
                None,
                Action::FocusWorkspace(n)
                | Action::MoveToWorkspace(n)
                | Action::MoveColumnToWorkspace(n),
            ) => format!("{} {n}", self.action.title()),
            (None, Action::SwitchWindow(_)) if chord.1.shift => {
                format!("{} (reverse)", self.action.title())
            }
            (None, action) => action.title().to_owned(),
        };
        GuideRow {
            keys: keys(map, chord),
            title,
            mode,
            trigger: self.trigger,
        }
    }
}

fn keys(map: &xkb::Keymap, (code, mods, group): Chord) -> String {
    let mut keys = String::with_capacity(16);
    for (set, prefix) in [
        (mods.alt, "Alt+"),
        (mods.logo, "Super+"),
        (mods.ctrl, "Ctrl+"),
        (mods.shift, "Shift+"),
    ] {
        if set {
            keys.push_str(prefix);
        }
    }
    let symbol = map
        .key_get_syms_by_level((code + 8).into(), group, 0)
        .iter()
        .find(|symbol| symbol.raw() != 0)
        .expect("reachable key");
    match symbol.key_char() {
        Some(' ') => keys.push_str("Space"),
        Some(c) if !c.is_control() && !c.is_whitespace() => {
            let mut upper = c.to_uppercase();
            let first = upper.next().unwrap();
            keys.push(if upper.next().is_none() { first } else { c });
        }
        _ => {
            let name = xkb::keysym_get_name(*symbol);
            keys.push_str(match name.as_str() {
                "Return" => "Enter",
                "BackSpace" => "Backspace",
                "Prior" | "Page_Up" => "Page Up",
                "Next" | "Page_Down" => "Page Down",
                other => other,
            });
        }
    }
    keys
}

// Modal input is not forwarded to XKB. Pick the requested shift level
// without changing the seat's modifiers or consuming one-shot state.
pub(in crate::session) fn search_char(ctx: XkbContext<'_>, code: u32, shift: bool) -> Option<char> {
    let key = code.checked_add(8)?.into();
    let keyboard = ctx.xkb().lock().unwrap();
    let group = keyboard.active_layout().0;
    // SAFETY: only a copied character leaves Smithay's locked callback.
    let map = unsafe { keyboard.keymap() };
    let level = u32::from(shift && map.num_levels_for_key(key, group) > 1);
    let [symbol] = map.key_get_syms_by_level(key, group, level) else {
        return None;
    };
    symbol.key_char().filter(|c| !c.is_control())
}

impl Action {
    // Never derive these labels from the arguments of a user command.
    pub(super) fn title(&self) -> &'static str {
        match self {
            Self::ShortcutHelp => "Show shortcut help",
            Self::EnterMode(_) => "Enter mode",
            Self::Overview => "Open overview",
            Self::SwitchWindow(WindowScope::Global) => "Switch windows across displays",
            Self::SwitchWindow(WindowScope::Workspace) => "Switch windows on this workspace",
            Self::SwitchWindow(WindowScope::Output) => "Switch windows on this display",
            Self::SwitchWindow(WindowScope::App) => "Switch windows of this application",
            Self::FocusLeft => "Focus left",
            Self::FocusRight => "Focus right",
            Self::FocusUp => "Focus up",
            Self::FocusDown => "Focus down",
            Self::FocusUpOrPreviousWorkspace => "Focus up or switch to previous workspace",
            Self::FocusDownOrNextWorkspace => "Focus down or switch to next workspace",
            Self::SwitchFocusLayer => "Switch focus between floating and tiled windows",
            Self::MoveColumnLeft => "Move column left",
            Self::MoveColumnRight => "Move column right",
            Self::MoveColumnToFirst => "Move column to first position",
            Self::MoveColumnToLast => "Move column to last position",
            Self::FocusColumnFirst => "Focus first column",
            Self::FocusColumnLast => "Focus last column",
            Self::MoveWindowUpOrToPreviousWorkspace => "Move window up or to previous workspace",
            Self::MoveWindowDownOrToNextWorkspace => "Move window down or to next workspace",
            Self::CenterColumn => "Center column",
            Self::CenterVisibleColumns => "Center visible columns",
            Self::DecreaseColumnWidth => "Decrease column width",
            Self::IncreaseColumnWidth => "Increase column width",
            Self::DecreaseWindowHeight => "Decrease window height",
            Self::IncreaseWindowHeight => "Increase window height",
            Self::ConsumeOrExpelLeft => "Stack or separate window on the left",
            Self::ConsumeOrExpelRight => "Stack or separate window on the right",
            Self::FocusWorkspace(_) => "Focus workspace",
            Self::MoveToWorkspace(_) => "Move window to workspace",
            Self::MoveColumnToWorkspace(_) => "Move column to workspace",
            Self::MoveColumnToPreviousWorkspace => "Move column to previous workspace",
            Self::MoveColumnToNextWorkspace => "Move column to next workspace",
            Self::MoveWorkspaceUp => "Move workspace up",
            Self::MoveWorkspaceDown => "Move workspace down",
            Self::NextLayout => "Next keyboard layout",
            Self::ToggleLayout => "Toggle workspace layout",
            Self::ToggleVertical => "Toggle vertical strip",
            Self::ToggleGrid => "Toggle grid",
            Self::ToggleMonocle => "Toggle monocle",
            Self::ToggleDeck => "Toggle deck",
            Self::ToggleSplit => "Toggle recursive splits",
            Self::RotateSplit => "Rotate split",
            Self::CycleSplit => "Cycle split ratio",
            Self::IncreaseMasterCount => "Increase master count",
            Self::DecreaseMasterCount => "Decrease master count",
            Self::CycleMasterWidth => "Cycle master column width",
            Self::StackLeft => "Stack in previous column or band",
            Self::Unstack => "Unstack window",
            Self::ToggleTabs => "Toggle tabs",
            Self::CycleWidth => "Cycle column width or band height",
            Self::ToggleFit => "Toggle fit to available space",
            Self::CycleHeight => "Cycle row height or tile width",
            Self::ResetHeight => "Reset automatic row or tile sizes",
            Self::ToggleFloating => "Toggle floating",
            Self::ToggleAlwaysOnTop => "Toggle always on top",
            Self::ToggleSticky => "Toggle sticky across workspaces",
            Self::ToggleWindowTag(_) => "Toggle window tag",
            Self::ToggleWorkspaceSubscription(_) => "Toggle workspace subscription",
            Self::ToggleMaximized => "Toggle maximized",
            Self::ToggleFullscreen => "Toggle fullscreen",
            Self::ToggleSimulatedFullscreen => "Toggle simulated fullscreen",
            Self::Minimize => "Minimize window",
            Self::RestoreMinimized => "Restore minimized window",
            Self::Stash => "Stash or return window",
            Self::ToggleScratchpad => "Toggle scratchpad",
            Self::CycleScratchpad => "Cycle scratchpads",
            Self::Scratchpad { .. } => "Toggle named scratchpad",
            Self::ToggleScratchWorkspace => "Toggle scratch workspace",
            Self::PreviousWorkspace => "Previous workspace",
            Self::NextWorkspace => "Next workspace",
            Self::MoveToPreviousWorkspace => "Move window to previous workspace",
            Self::MoveToNextWorkspace => "Move window to next workspace",
            Self::Close => "Close window",
            Self::Lock => "Lock session",
            Self::StopSharing => "Stop sharing",
            Self::AssistWindow { .. } => "Assist focused window",
            Self::GlobalShortcut { .. } => "Global shortcut",
            Self::StopGlobalShortcuts => "Stop global shortcuts",
            Self::SwitchSharing => "Switch sharing source",
            Self::TogglePresentation => "Toggle presentation mode",
            Self::ZoomIn => "Zoom in",
            Self::ZoomOut => "Zoom out",
            Self::ResetZoom => "Reset zoom",
            Self::Screenshot => "Open screenshot picker",
            Self::ScreenshotOutput => "Take screenshot of active display",
            Self::ScreenshotWindow => "Take screenshot of focused window",
            Self::Quit => "Quit compositor",
            Self::Spawn(_) => "Run command",
            Self::ReplaceTerminal { .. } => "Replace focused terminal",
        }
    }
}
