//! Resolve the guide alongside the commands, before publishing the keymap.
//! Only the effective group is selected on the input path.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use smithay::input::keyboard::{ModifiersState, XkbContext, xkb};
use yambaru_core::scene::WindowScope;

use super::bindings::{Chord, reachable};
use super::{Action, Binding, ESC, Guide, GuideRow, Modifiers, Policy, SUPER, Trigger};

const PLAIN: Modifiers = Modifiers {
    logo: false,
    ..SUPER
};
const ALT: Modifiers = Modifiers { alt: true, ..PLAIN };

#[derive(Default)]
pub(super) struct Catalog(Vec<Arc<[GuideRow]>>);

impl fmt::Debug for Catalog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Catalog")
            .field("layouts", &self.0.len())
            .finish_non_exhaustive()
    }
}

impl<I> Policy<I> {
    pub(in crate::session) fn guide(&self, group: u32) -> Guide {
        Guide::new(self.bindings.catalog.0[group as usize].clone())
    }
}

impl Catalog {
    pub(super) fn compile(
        map: &xkb::Keymap,
        blocked: &BTreeMap<(u32, u32), ModifiersState>,
        commands: &[(Binding, Vec<Chord>)],
    ) -> Self {
        Self(
            (0..map.num_layouts())
                .map(|group| layout(map, blocked, commands, group))
                .collect(),
        )
    }
}

fn layout(
    map: &xkb::Keymap,
    blocked: &BTreeMap<(u32, u32), ModifiersState>,
    commands: &[(Binding, Vec<Chord>)],
    group: u32,
) -> Arc<[GuideRow]> {
    let mut rows = Vec::new();
    let mut protected = Vec::new();
    let mut overview = false;
    let mut switcher = false;
    let mut picker = false;
    let mut help = false;
    for (binding, chords) in commands {
        for &chord in chords {
            let (code, modifiers, layout) = chord;
            if group != layout || !reachable(map, blocked, chord) {
                continue;
            }
            match binding.action {
                Action::Overview => overview = true,
                Action::SwitchWindow(_) => switcher = true,
                Action::Screenshot => picker = true,
                Action::ShortcutHelp => help = true,
                _ if binding.action.protective() => protected.push((code, modifiers)),
                _ => {}
            }
            let mut title = binding
                .label
                .as_deref()
                .unwrap_or_else(|| binding.action.title())
                .to_owned();
            if binding.label.is_none()
                && modifiers.shift
                && matches!(binding.action, Action::SwitchWindow(_))
            {
                title.push_str(" (reverse)");
            }
            rows.push(GuideRow {
                keys: keys(map, chord),
                title,
                mode: "Desktop",
                trigger: binding.trigger,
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
        &[(ESC, "Restore inhibited shortcuts")],
    );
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
    rows.into()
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
            Self::Overview => "Open overview",
            Self::SwitchWindow(WindowScope::Global) => "Switch windows across displays",
            Self::SwitchWindow(WindowScope::Workspace) => "Switch windows on this workspace",
            Self::SwitchWindow(WindowScope::Output) => "Switch windows on this display",
            Self::SwitchWindow(WindowScope::App) => "Switch windows of this application",
            Self::FocusLeft => "Focus left",
            Self::FocusRight => "Focus right",
            Self::FocusUp => "Focus up",
            Self::FocusDown => "Focus down",
            Self::NextLayout => "Next keyboard layout",
            Self::ToggleLayout => "Toggle workspace layout",
            Self::ToggleVertical => "Toggle vertical strip",
            Self::ToggleGrid => "Toggle grid",
            Self::ToggleMonocle => "Toggle monocle",
            Self::ToggleSplit => "Toggle recursive splits",
            Self::RotateSplit => "Rotate split",
            Self::CycleSplit => "Cycle split ratio",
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
            Self::ToggleMaximized => "Toggle maximized",
            Self::ToggleFullscreen => "Toggle fullscreen",
            Self::ToggleSimulatedFullscreen => "Toggle simulated fullscreen",
            Self::Minimize => "Minimize window",
            Self::RestoreMinimized => "Restore minimized window",
            Self::Stash => "Stash or return window",
            Self::ToggleScratchpad => "Toggle scratchpad",
            Self::CycleScratchpad => "Cycle scratchpads",
            Self::Scratchpad { .. } => "Toggle named scratchpad",
            Self::PreviousWorkspace => "Previous workspace",
            Self::NextWorkspace => "Next workspace",
            Self::MoveToPreviousWorkspace => "Move window to previous workspace",
            Self::MoveToNextWorkspace => "Move window to next workspace",
            Self::Close => "Close window",
            Self::Lock => "Lock session",
            Self::StopSharing => "Stop sharing",
            Self::TogglePresentation => "Toggle presentation mode",
            Self::Screenshot => "Open screenshot picker",
            Self::ScreenshotOutput => "Take screenshot of active display",
            Self::ScreenshotWindow => "Take screenshot of focused window",
            Self::Quit => "Quit compositor",
            Self::Spawn(_) => "Run command",
        }
    }
}
