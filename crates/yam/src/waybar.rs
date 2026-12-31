use std::fmt::Write as _;
use std::io::{self, Write};

use serde_json::{Value, json};
use yambaru_ipc::desktop::{Layout, State};

pub(super) struct Bar {
    output: Option<String>,
    previous: Value,
}

impl Bar {
    pub(super) fn new(output: Option<String>) -> Self {
        Self {
            output,
            previous: Value::Null,
        }
    }

    pub(super) fn update(&mut self, mut out: impl Write, state: Option<&State>) -> io::Result<()> {
        let line = state
            .and_then(|state| status(state, self.output.as_deref()))
            .unwrap_or_else(|| json!({"text": "", "tooltip": "", "class": ""}));
        if line != self.previous {
            serde_json::to_writer(&mut out, &line)?;
            writeln!(out)?;
            out.flush()?;
            self.previous = line;
        }
        Ok(())
    }
}

fn status(state: &State, connector: Option<&str>) -> Option<Value> {
    let keyboard = state.keyboard.and_then(|key| {
        state
            .outputs
            .iter()
            .find(|output| output.key == key && output.displayed.is_some())
    });
    let output = match connector {
        None => keyboard?,
        Some(name) => {
            // Connector names can collide across cards. Never guess which one.
            let mut matches = state
                .outputs
                .iter()
                .filter(|output| output.connector == name);
            let output = matches.next()?;
            if matches.next().is_some() {
                return None;
            }
            output
        }
    };
    let view = output.displayed?;
    let (index, workspace) = output
        .workspaces
        .iter()
        .enumerate()
        .find(|(_, w)| w.key == view.workspace)?;
    let layout = match view.layout {
        Layout::Scroll => "scroll",
        Layout::Vertical => "vertical",
        Layout::MasterStack => "master-stack",
        Layout::Grid => "grid",
        Layout::Monocle => "monocle",
        Layout::Split => "split",
        Layout::Deck => "deck",
    };

    let mut tooltip = String::from("Output: ");
    label(&mut tooltip, &output.connector);
    if let Some(keyboard) = keyboard {
        tooltip.push_str(" · Keyboard: ");
        label(&mut tooltip, &keyboard.connector);
    }
    let mut count = 0;
    let mut minimized = 0;
    let mut pinned = 0;
    let mut sticky = 0;
    let mut scratchpads = 0;
    let mut shown = 0;
    let mut focused = None;
    let mut urgent = false;
    for placement in &workspace.placements {
        minimized += usize::from(placement.minimized);
        pinned += usize::from(placement.always_on_top);
        scratchpads += usize::from(placement.scratchpad);
        sticky += usize::from(placement.sticky);
        if placement.displayed {
            shown += usize::from(placement.summoned);
            count += 1;
            if placement.focused {
                focused = Some(placement);
            }
            urgent |= placement.urgent;
        }
    }
    write!(tooltip, " · Placements: {count}").unwrap();
    if minimized != 0 {
        write!(tooltip, " · Minimized: {minimized}").unwrap();
    }
    if pinned != 0 {
        write!(tooltip, " · Always on top: {pinned}").unwrap();
    }
    if sticky != 0 {
        write!(tooltip, " · Sticky: {sticky}").unwrap();
    }
    if scratchpads != 0 {
        write!(tooltip, " · Scratchpads: {scratchpads}").unwrap();
    }
    if shown != 0 {
        write!(tooltip, " · Shown: {shown}").unwrap();
    }
    if let Some(placement) = focused {
        tooltip.push_str(" · Focused");
        if let Some(tab) = placement.tab {
            write!(tooltip, " · Tab: {}/{}", tab.position, tab.count).unwrap();
        }
    }
    if urgent {
        tooltip.push_str(" · Urgent");
    }
    if view.overview {
        tooltip.push_str(" · Overview");
    }
    if view.layout == Layout::Vertical {
        tooltip.push_str(" · Four-finger swipes: vertical to pan, horizontal to switch workspaces");
    }
    tags(
        &mut tooltip,
        "Policy subscriptions",
        workspace.subscriptions.iter(),
    );
    let displayed = workspace.placements.iter().filter(|p| p.displayed);
    tags(&mut tooltip, "Policy tags", displayed.flat_map(|p| &p.tags));
    let mode = if state.presenting {
        tooltip.push_str(" · Automatic lock paused");
        " · Presenting"
    } else {
        ""
    };
    Some(json!({
        "text": format!("{} {layout}{mode}", index + 1),
        "tooltip": tooltip,
        "class": if urgent { "urgent" } else { "active" },
    }))
}

fn tags<'a>(out: &mut String, title: &str, tags: impl Iterator<Item = &'a String>) {
    let mut listed = [""; 4];
    let mut count = 0;
    for tag in tags {
        if listed[..count].contains(&tag.as_str()) {
            continue;
        }
        if count == listed.len() {
            out.push_str(", …");
            break;
        }
        if count == 0 {
            write!(out, " · {title}: ").unwrap();
        } else {
            out.push_str(", ");
        }
        label(out, tag);
        listed[count] = tag;
        count += 1;
    }
}

// Waybar interprets Pango after decoding JSON. Bound labels before escaping so
// neither a multibyte character nor a markup entity gets split.
fn label(out: &mut String, value: &str) {
    for (index, ch) in value.chars().enumerate() {
        if index == 32 {
            out.push('…');
            break;
        }
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\u{061c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
            | '\u{fffe}'
            | '\u{ffff}' => out.push(' '),
            ch if ch.is_control() => out.push(' '),
            ch => out.push(ch),
        }
    }
}

#[cfg(test)]
mod tests {
    use yambaru_ipc::desktop::{Key, Output, Placement, Tab, View, Workspace};

    use super::*;

    fn key(slot: u32) -> Key {
        Key {
            slot,
            generation: 1,
        }
    }

    fn workspace(slot: u32) -> Workspace {
        Workspace {
            key: key(slot),
            layout: Layout::Scroll,
            subscriptions: Vec::new(),
            placements: Vec::new(),
        }
    }

    fn desktop() -> State {
        let mut active = workspace(3);
        active.subscriptions.push("work".into());
        active.placements = vec![
            Placement {
                window: key(4),
                home: true,
                tags: vec!["editor".into()],
                urgent: false,
                minimized: false,
                always_on_top: false,
                sticky: false,
                scratchpad: false,
                summoned: false,
                displayed: true,
                controller: true,
                focused: true,
                tab: None,
            },
            Placement {
                window: key(5),
                home: true,
                tags: vec!["pending".into()],
                urgent: true,
                minimized: false,
                always_on_top: false,
                sticky: false,
                scratchpad: false,
                summoned: false,
                displayed: false,
                controller: false,
                focused: false,
                tab: None,
            },
        ];
        State {
            outputs: vec![
                Output {
                    key: key(10),
                    connector: "DP-1".into(),
                    displayed: Some(View {
                        workspace: key(1),
                        layout: Layout::Scroll,
                        overview: false,
                    }),
                    workspaces: vec![workspace(1)],
                },
                Output {
                    key: key(11),
                    connector: "DP-2".into(),
                    displayed: Some(View {
                        workspace: active.key,
                        layout: Layout::MasterStack,
                        overview: true,
                    }),
                    workspaces: vec![workspace(2), active],
                },
            ],
            keyboard: Some(key(11)),
            presenting: false,
        }
    }

    fn lines(bytes: &[u8]) -> Vec<Value> {
        assert!(bytes.ends_with(b"\n"));
        str::from_utf8(bytes)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn follows_the_keyboard_and_only_counts_presented_placements() {
        let mut bar = Bar::new(None);
        let mut state = desktop();
        let mut out = Vec::new();
        bar.update(&mut out, Some(&state)).unwrap();
        // Policy catches up to the display without changing the module.
        state.outputs[1].workspaces[1].layout = Layout::MasterStack;
        bar.update(&mut out, Some(&state)).unwrap();
        let placement = &mut state.outputs[1].workspaces[1].placements[0];
        placement.focused = false;
        placement.urgent = true;
        bar.update(&mut out, Some(&state)).unwrap();
        state.keyboard = None;
        bar.update(&mut out, Some(&state)).unwrap();
        assert_eq!(
            lines(&out),
            [
                json!({
                    "text": "2 master-stack",
                    "tooltip": "Output: DP-2 · Keyboard: DP-2 · Placements: 1 · Focused · Overview · Policy subscriptions: work · Policy tags: editor",
                    "class": "active",
                }),
                json!({
                    "text": "2 master-stack",
                    "tooltip": "Output: DP-2 · Keyboard: DP-2 · Placements: 1 · Urgent · Overview · Policy subscriptions: work · Policy tags: editor",
                    "class": "urgent",
                }),
                json!({"text": "", "tooltip": "", "class": ""}),
            ]
        );
    }

    #[test]
    fn only_the_focused_column_reports_its_active_tab() {
        let mut bar = Bar::new(None);
        let mut state = desktop();
        let mut out = Vec::new();
        let output = &mut state.outputs[1];
        let view = output.displayed.as_mut().unwrap();
        view.layout = Layout::Scroll;
        view.overview = false;
        let placements = &mut output.workspaces[1].placements;
        placements[0].tab = Some(Tab {
            position: 2,
            count: 3,
        });
        bar.update(&mut out, Some(&state)).unwrap();
        state.outputs[1].workspaces[1].placements[0].focused = false;
        bar.update(&mut out, Some(&state)).unwrap();
        let [focused, unfocused]: [_; 2] = lines(&out).try_into().unwrap();
        assert_eq!(focused["text"], "2 scroll");
        let tooltip = focused["tooltip"].as_str().unwrap();
        assert!(tooltip.contains("Placements: 1 · Focused · Tab: 2/3"));
        assert!(!tooltip.contains("pending"));
        assert!(!unfocused["tooltip"].as_str().unwrap().contains("Tab:"));
    }

    #[test]
    fn layout_changes_wait_for_the_displayed_view() {
        let mut bar = Bar::new(None);
        let mut state = desktop();
        let mut out = Vec::new();
        bar.update(&mut out, Some(&state)).unwrap();
        let [before]: [_; 1] = lines(&out).try_into().unwrap();
        assert_eq!(before["text"], "2 master-stack");

        for (layout, text) in [
            (Layout::Grid, "2 grid"),
            (Layout::MasterStack, "2 master-stack"),
            (Layout::Monocle, "2 monocle"),
            (Layout::Deck, "2 deck"),
            (Layout::MasterStack, "2 master-stack"),
            (Layout::Vertical, "2 vertical"),
            (Layout::Split, "2 split"),
            (Layout::Vertical, "2 vertical"),
            (Layout::Scroll, "2 scroll"),
        ] {
            out.clear();
            state.outputs[1].workspaces[1].layout = layout;
            bar.update(&mut out, Some(&state)).unwrap();
            assert!(out.is_empty());

            state.outputs[1].displayed.as_mut().unwrap().layout = layout;
            bar.update(&mut out, Some(&state)).unwrap();
            let [shown]: [_; 1] = lines(&out).try_into().unwrap();
            assert_eq!(shown["text"], text);
            if layout == Layout::Vertical {
                assert!(shown["tooltip"].as_str().unwrap().contains(
                    "Four-finger swipes: vertical to pan, horizontal to switch workspaces"
                ));
            } else {
                assert_eq!(shown["tooltip"], before["tooltip"]);
            }
        }
    }

    #[test]
    fn minimized_count_distinguishes_hidden_windows_without_showing_their_tags() {
        let mut bar = Bar::new(None);
        let mut state = desktop();
        let mut out = Vec::new();
        bar.update(&mut out, Some(&state)).unwrap();
        state.outputs[1].workspaces[1].placements[1].minimized = true;
        bar.update(&mut out, Some(&state)).unwrap();
        state.outputs[1].workspaces[1].placements[1].minimized = false;
        bar.update(&mut out, Some(&state)).unwrap();
        let [before, hidden, restored]: [_; 3] = lines(&out).try_into().unwrap();
        assert_eq!(restored, before);
        assert_eq!(hidden["class"], "active");
        let tooltip = hidden["tooltip"].as_str().unwrap();
        assert!(tooltip.contains("Placements: 1 · Minimized: 1 · Focused"));
        assert!(!tooltip.contains("pending"));
    }

    #[test]
    fn pin_and_sticky_counts_include_minimized_placements_without_revealing_hidden_tags() {
        let mut bar = Bar::new(None);
        let mut state = desktop();
        let mut out = Vec::new();
        state.outputs[1].workspaces[1].placements[1].minimized = true;
        bar.update(&mut out, Some(&state)).unwrap();
        for placement in &mut state.outputs[1].workspaces[1].placements {
            placement.always_on_top = true;
        }
        bar.update(&mut out, Some(&state)).unwrap();
        state.outputs[1].workspaces[1].placements[1].sticky = true;
        bar.update(&mut out, Some(&state)).unwrap();
        state.outputs[1].workspaces[1].placements[1].sticky = false;
        bar.update(&mut out, Some(&state)).unwrap();
        let [before, pinned, sticky, restored]: [_; 4] = lines(&out).try_into().unwrap();
        assert_eq!(restored, pinned);
        assert_eq!(before["text"], pinned["text"]);
        let tooltip = pinned["tooltip"].as_str().unwrap();
        assert!(tooltip.contains("Placements: 1 · Minimized: 1 · Always on top: 2"));
        assert!(!tooltip.contains("pending"));
        assert!(!tooltip.contains("Sticky"));
        assert_eq!(sticky["text"], pinned["text"]);
        let tooltip = sticky["tooltip"].as_str().unwrap();
        assert!(tooltip.contains("Always on top: 2 · Sticky: 1"));
        assert!(!tooltip.contains("pending"));
    }

    #[test]
    fn scratchpad_counts_are_local_and_wait_for_presentation_to_report_shown() {
        let mut state = desktop();
        let output = &mut state.outputs[1];
        output.displayed.as_mut().unwrap().overview = false;
        let placements = &mut output.workspaces[1].placements;
        placements[1].scratchpad = true;
        placements[1].summoned = true;
        let pending = status(&state, None).unwrap();
        let tooltip = pending["tooltip"].as_str().unwrap();
        assert!(tooltip.contains("Scratchpads: 1"));
        assert!(!tooltip.contains("Shown"));
        assert!(!tooltip.contains("pending"));
        assert_eq!(pending["class"], "active");

        let placements = &mut state.outputs[1].workspaces[1].placements;
        placements[1].summoned = false;
        placements[0].scratchpad = true;
        placements[0].summoned = true;
        let shown = status(&state, None).unwrap();
        let tooltip = shown["tooltip"].as_str().unwrap();
        assert!(tooltip.contains("Scratchpads: 2 · Shown: 1"));
        assert!(!tooltip.contains("pending"));
        let other = status(&state, Some("DP-1")).unwrap();
        assert!(!other["tooltip"].as_str().unwrap().contains("Scratchpads"));
    }

    #[test]
    fn presenting_updates_a_pinned_output_without_losing_urgency() {
        let mut bar = Bar::new(Some("DP-2".into()));
        let mut state = desktop();
        let mut out = Vec::new();
        state.outputs[1].workspaces[1].placements[0].urgent = true;
        bar.update(&mut out, Some(&state)).unwrap();
        state.presenting = true;
        bar.update(&mut out, Some(&state)).unwrap();
        bar.update(&mut out, Some(&State::default())).unwrap();
        state.presenting = false;
        bar.update(&mut out, Some(&state)).unwrap();
        let [normal, paused, clear, restored]: [_; 4] = lines(&out).try_into().unwrap();
        assert_eq!(paused["text"], "2 master-stack · Presenting");
        assert_eq!(paused["class"], "urgent");
        assert!(
            paused["tooltip"]
                .as_str()
                .unwrap()
                .contains("Automatic lock paused")
        );
        assert_eq!(clear, json!({"text": "", "tooltip": "", "class": ""}));
        assert_eq!(restored, normal);
    }

    #[test]
    fn pinned_output_clears_on_removal_redaction_and_disconnect() {
        let mut bar = Bar::new(Some("DP-1".into()));
        let mut state = desktop();
        let mut out = Vec::new();
        let mut head = state.outputs.remove(0);
        bar.update(&mut out, Some(&state)).unwrap();
        let view = head.displayed.take();
        state.outputs.push(head);
        bar.update(&mut out, Some(&state)).unwrap();
        state.outputs[1].displayed = view;
        bar.update(&mut out, Some(&state)).unwrap();
        let head = state.outputs.pop().unwrap();
        bar.update(&mut out, Some(&state)).unwrap();
        state.outputs.push(head);
        bar.update(&mut out, Some(&state)).unwrap();
        bar.update(&mut out, Some(&State::default())).unwrap();
        bar.update(&mut out, Some(&state)).unwrap();
        bar.update(&mut out, None).unwrap();

        let clear = json!({"text": "", "tooltip": "", "class": ""});
        let shown = json!({
            "text": "1 scroll",
            "tooltip": "Output: DP-1 · Keyboard: DP-2 · Placements: 0",
            "class": "active",
        });
        let actual = lines(&out);
        assert_eq!(actual.len(), 7);
        for (index, line) in actual.iter().enumerate() {
            assert_eq!(
                line,
                if index.is_multiple_of(2) {
                    &clear
                } else {
                    &shown
                }
            );
        }
    }

    #[test]
    fn ambiguous_connector_and_reused_workspace_slot_do_not_select_another_view() {
        let mut state = desktop();
        state.outputs[0].connector = "DP-2".into();
        let mut out = Vec::new();
        Bar::new(Some("DP-2".into()))
            .update(&mut out, Some(&state))
            .unwrap();
        state.outputs[1].workspaces[1].key.generation += 1;
        Bar::new(None).update(&mut out, Some(&state)).unwrap();
        let clear = json!({"text": "", "tooltip": "", "class": ""});
        assert_eq!(lines(&out), [clear.clone(), clear]);
    }

    #[test]
    fn bounds_and_escapes_labels_after_waybar_decodes_json() {
        let mut state = desktop();
        let output = &mut state.outputs[1];
        output.connector = "<b>&\"'\\\n\u{1b}\u{009b}\u{202e}\u{2028}".into();
        let active = &mut output.workspaces[1];
        active.subscriptions = vec!["</span>\r\n".into()];
        active.placements[0].tags = vec![
            "界".repeat(40),
            "x".into(),
            "x".into(),
            "y".into(),
            "z".into(),
            "excess".into(),
        ];
        let mut out = Vec::new();
        Bar::new(None).update(&mut out, Some(&state)).unwrap();
        let [line]: [Value; 1] = lines(&out).try_into().unwrap();
        let tooltip = line["tooltip"].as_str().unwrap();
        assert!(!tooltip.chars().any(char::is_control));
        assert!(!tooltip.contains(['<', '>', '\u{202e}', '\u{2028}']));
        assert!(tooltip.contains("&lt;b&gt;&amp;&quot;&apos;\\"));
        assert!(tooltip.contains("&lt;/span&gt;"));
        assert!(tooltip.ends_with(&format!("{}…, x, y, z, …", "界".repeat(32))));
    }
}
