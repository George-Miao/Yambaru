use std::cmp::Reverse;
use std::collections::BTreeMap;
use std::fmt;

use yambaru_core::control::{Click, ColorKey, Content, Control, Role, Target, Transfer, View};
use yambaru_core::geometry::{Point, Rect, Scale, Size};
use yambaru_core::{Desktop, Error, OutputId, Placement, WindowId, WorkspaceId};

use super::Facts;

// Rank from trace timestamps, not from the order of either policy iterator.
#[derive(Default)]
struct Times {
    joined: u32,
    focused: u32,
    used: u32,
    owner: bool,
}

pub(super) struct History<'a> {
    heads: &'a [(OutputId, WorkspaceId)],
    control: Control,
    now: u32,
    times: BTreeMap<Placement, Times>,
    pub(super) visible: Vec<Placement>,
}

impl<'a> History<'a> {
    pub(super) fn new(heads: &'a [(OutputId, WorkspaceId)]) -> Self {
        Self {
            heads,
            control: Control::default(),
            now: 0,
            times: BTreeMap::new(),
            visible: Vec::new(),
        }
    }

    pub(super) fn retire(&mut self, facts: &Facts) {
        self.times
            .retain(|p, _| facts.homes.contains_key(&p.window) && facts.member(*p));
    }

    pub(super) fn check(&mut self, desktop: &Desktop, facts: &Facts, trace: fmt::Arguments<'_>) {
        facts.check(desktop, self.heads, &mut self.visible, trace);
        self.retire(facts);
        self.now += 1;
        for &(_, workspace) in self.heads {
            let mut focus = None;
            for &window in facts.homes.keys() {
                let p = Placement { window, workspace };
                if !facts.member(p) {
                    continue;
                }
                let times = self.times.entry(p).or_insert(Times {
                    joined: self.now,
                    ..Times::default()
                });
                if !facts.suppressed(p) {
                    let rank = (Reverse(times.focused), times.joined, window);
                    focus = Some(focus.map_or(rank, |old| rank.min(old)));
                }
            }
            let expected = focus.map(|(_, _, window)| window);
            assert_eq!(
                desktop.focused(workspace),
                expected,
                "{trace}: {workspace:?}"
            );
        }

        // Duplicate each full slot and reverse traversal so neither duplicate
        // suppression nor the stable-ID tie break can rely on input order.
        let views = self.visible.iter().rev().flat_map(|&p| {
            let target = target(self.heads, p);
            let slot = Rect {
                origin: Point {
                    x: p.window.slot() as i32 * 100,
                    y: 0,
                },
                size: Size::new(100, 100).unwrap(),
            };
            [View {
                target,
                slot,
                clip: slot,
                tab: None,
                content: Content::Mapped,
                scale: Scale::new(120).unwrap(),
                color: ColorKey(1),
            }; 2]
        });
        self.control.reconcile(desktop, views);
        for (&window, &home) in &facts.homes {
            let owner = self
                .visible
                .iter()
                .copied()
                .filter(|p| p.window == window)
                .max_by_key(|p| {
                    let t = &self.times[p];
                    (t.owner, p.workspace == home, t.used, Reverse(p.workspace))
                });
            let expected = owner.map(|p| target(self.heads, p));
            assert_eq!(self.control.owner(window), expected, "{trace}: {window:?}");
            self.record(window, owner);
            let mut outputs = 0;
            for &(output, workspace) in self.heads {
                let placement = Placement { window, workspace };
                let target = Target { placement, output };
                let role = if Some(placement) == owner {
                    Some(Role::Owner)
                } else if self.visible.contains(&placement) {
                    Some(Role::Preview)
                } else {
                    None
                };
                assert_eq!(self.control.role(target), role, "{trace}: {placement:?}");
                outputs += usize::from(role.is_some());
            }
            assert_eq!(self.control.outputs(window).count(), outputs, "{trace}");
        }
    }

    fn record(&mut self, window: WindowId, owner: Option<Placement>) {
        for (p, t) in &mut self.times {
            if p.window == window {
                t.owner = Some(*p) == owner;
                if t.owner {
                    t.used = self.now;
                }
            }
        }
    }

    pub(super) fn input(
        &mut self,
        desktop: &mut Desktop,
        p: Placement,
        keyboard: bool,
        trace: fmt::Arguments<'_>,
    ) {
        self.now += 1;
        let target = target(self.heads, p);
        if keyboard {
            assert_eq!(desktop.focus(p), Ok(()), "{trace}");
            assert_eq!(self.control.keyboard(target), Transfer::Applied, "{trace}");
            self.times.get_mut(&p).unwrap().focused = self.now;
        } else {
            let click = if self.times[&p].owner {
                Click::Forward
            } else {
                Click::Consume
            };
            assert_eq!(self.control.press(target, 1), click, "{trace}");
            assert_eq!(self.control.release(1), click, "{trace}");
        }
        assert_eq!(self.control.owner(p.window), Some(target), "{trace}");
        self.record(p.window, Some(p));
    }

    pub(super) fn check_closed(
        &mut self,
        desktop: &mut Desktop,
        p: Placement,
        trace: fmt::Arguments<'_>,
    ) {
        assert_eq!(desktop.focus(p), Err(Error::Window(p.window)), "{trace}");
        assert_eq!(self.control.owner(p.window), None, "{trace}");
        let result = self.control.keyboard(target(self.heads, p));
        assert_eq!(result, Transfer::Rejected, "{trace}");
    }
}

fn target(heads: &[(OutputId, WorkspaceId)], placement: Placement) -> Target {
    let &(output, _) = heads.iter().find(|h| h.1 == placement.workspace).unwrap();
    Target { placement, output }
}
