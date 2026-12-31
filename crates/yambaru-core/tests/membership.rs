#[path = "membership/history.rs"]
mod history;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use history::History;
use yambaru_core::{
    Desktop, Error, OutputId, Placement, SavedOutput, Subscription, WindowId, WorkspaceId,
};

fn connect(desktop: &mut Desktop, name: &str) -> Result<OutputId, Error> {
    desktop.connect(SavedOutput::new(name, None))
}

fn tail(desktop: &Desktop, output: OutputId) -> WorkspaceId {
    *desktop.list(output).unwrap().last().unwrap()
}

fn toggle<T: Copy + Ord>(set: &mut BTreeSet<T>, item: T) -> bool {
    !set.remove(&item) && set.insert(item)
}

// The oracle stores only facts supplied by the trace. It never incrementally
// updates a placement, consults policy membership or assigns a layout order.
#[derive(Default)]
struct Facts {
    homes: BTreeMap<WindowId, WorkspaceId>,
    shared: BTreeSet<(WindowId, &'static str)>,
    included: BTreeSet<(WorkspaceId, &'static str)>,
    hidden: BTreeSet<Placement>,
    global: BTreeSet<WindowId>,
    minimized: BTreeSet<WindowId>,
    sleeping: bool,
}

impl Facts {
    fn member(&self, p: Placement) -> bool {
        self.homes[&p.window] == p.workspace
            || self.shared.iter().any(|&(window, tag)| {
                window == p.window && self.included.contains(&(p.workspace, tag))
            })
    }

    fn suppressed(&self, p: Placement) -> bool {
        self.global.contains(&p.window)
            || self.minimized.contains(&p.window)
            || self.hidden.contains(&p)
    }

    fn check(
        &self,
        desktop: &Desktop,
        heads: &[(OutputId, WorkspaceId)],
        visible: &mut Vec<Placement>,
        trace: fmt::Arguments<'_>,
    ) {
        let mut windows: Vec<_> = desktop.windows().collect();
        windows.sort_unstable();
        assert!(windows.iter().eq(self.homes.keys()), "{trace}: {windows:?}");
        for (&window, &home) in &self.homes {
            assert_eq!(desktop.home(window), Some(home), "{trace}");
        }
        visible.clear();
        for &(output, workspace) in heads {
            assert_eq!(desktop.active(output), Some(workspace), "{trace}");
            assert_eq!(desktop.list(output).unwrap().len(), 2, "{trace}");
            let mut members = Vec::new();
            let mut eligible = Vec::new();
            for &window in self.homes.keys() {
                let placement = Placement { window, workspace };
                let member = self.member(placement);
                assert_eq!(
                    desktop.is_member(placement),
                    member,
                    "{trace}: {placement:?}"
                );
                if !member {
                    continue;
                }
                members.push(window);
                if self.suppressed(placement) {
                    continue;
                }
                eligible.push(window);
                if !self.sleeping {
                    visible.push(placement);
                }
            }
            // Sort the policy result, not a set of it: duplicates must fail.
            let mut actual: Vec<_> = desktop.members(workspace).collect();
            actual.sort_unstable();
            assert_eq!(actual, members, "{trace}: members of {workspace:?}");
            let mut actual: Vec<_> = desktop.eligible(workspace).collect();
            actual.sort_unstable();
            assert_eq!(actual, eligible, "{trace}: eligible on {workspace:?}");
        }
        let mut actual: Vec<_> = desktop.visible().collect();
        actual.sort_unstable();
        visible.sort_unstable();
        assert_eq!(&actual, visible, "{trace}: visible placements");
    }
}

#[test]
fn generated_actions_match_the_home_and_tag_union() -> Result<(), Error> {
    const SEED: u32 = 0x5eed_0501;
    let mut desktop = Desktop::new(7);
    let mut facts = Facts::default();
    let mut heads = Vec::new();
    for name in ["left", "center", "right"] {
        let output = connect(&mut desktop, name)?;
        let workspace = desktop.active(output).unwrap();
        desktop.rename(workspace, Some(name))?;
        desktop.subscribe(workspace, "docs", Subscription::Saved)?;
        facts.included.insert((workspace, "docs"));
        heads.push((output, workspace));
    }
    let mut history = History::new(&heads);
    let mut clients = Vec::new();
    for &(_, home) in heads.iter().cycle().take(5) {
        let window = desktop.open(home)?;
        facts.homes.insert(window, home);
        clients.push(window);
    }

    history.check(&desktop, &facts, format_args!("open clients"));
    // The same ID pair, first suppressed and then retired and recreated
    // between two scenes. Only suppression preserves focus and usage.
    let window = clients[0];
    let home = Placement {
        window,
        workspace: heads[0].1,
    };
    let remote = Placement {
        window,
        workspace: heads[2].1,
    };
    desktop.share(window, "docs")?;
    facts.shared.insert((window, "docs"));
    history.check(&desktop, &facts, format_args!("initial"));
    history.input(&mut desktop, remote, true, format_args!("take remote"));
    for p in [remote, remote, home] {
        if toggle(&mut facts.hidden, p) {
            desktop.hide(p)?;
        } else {
            desktop.unhide(p)?;
        }
        history.check(&desktop, &facts, format_args!("toggle hide {p:?}"));
    }
    desktop.unshare(window, "docs")?;
    facts.shared.remove(&(window, "docs"));
    history.retire(&facts);
    desktop.share(window, "docs")?;
    facts.shared.insert((window, "docs"));
    history.check(&desktop, &facts, format_args!("batched re-entry"));
    desktop.unhide(home)?;
    facts.hidden.remove(&home);
    history.check(&desktop, &facts, format_args!("restore home"));

    let mut state = SEED;
    for step in 0..768 {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let index = (state >> 16) as usize % clients.len();
        let window = clients[index];
        let workspace = heads[(state >> 6) as usize % heads.len()].1;
        let placement = Placement { window, workspace };
        let tag = ["docs", "web", "chat"][(state >> 10) as usize % 3];
        let action = state >> 28;
        let trace =
            format_args!("seed {SEED:#x}, step {step}, action {action}, {placement:?}, {tag}");
        let result = match action {
            0..=3 => {
                if toggle(&mut facts.shared, (window, tag)) {
                    desktop.share(window, tag)
                } else {
                    desktop.unshare(window, tag)
                }
            }
            4..=6 => {
                if toggle(&mut facts.included, (workspace, tag)) {
                    desktop.subscribe(workspace, tag, Subscription::Saved)
                } else {
                    desktop.unsubscribe(workspace, tag)
                }
            }
            7 | 8 => {
                facts.homes.insert(window, workspace);
                desktop.move_home(window, workspace)
            }
            9 | 10 => {
                if facts.hidden.remove(&placement) {
                    desktop.unhide(placement)
                } else if facts.member(placement) {
                    facts.hidden.insert(placement);
                    desktop.hide(placement)
                } else {
                    assert_eq!(
                        desktop.hide(placement),
                        Err(Error::NotMember(placement)),
                        "{trace}"
                    );
                    Ok(())
                }
            }
            11 => desktop.set_hidden(window, toggle(&mut facts.global, window)),
            12 | 13 => desktop.set_minimized(window, toggle(&mut facts.minimized, window)),
            14 => {
                facts.sleeping = !facts.sleeping;
                desktop.set_sleeping(facts.sleeping);
                Ok(())
            }
            _ => {
                desktop
                    .close(window)
                    .unwrap_or_else(|err| panic!("{trace}: {err:?}"));
                facts.homes.remove(&window);
                facts.shared.retain(|&(client, _)| client != window);
                facts.hidden.retain(|p| p.window != window);
                facts.minimized.remove(&window);
                facts.global.remove(&window);
                history.check(&desktop, &facts, trace);
                let replacement = desktop
                    .open(workspace)
                    .unwrap_or_else(|err| panic!("{trace}: {err:?}"));
                assert_ne!(replacement, window, "{trace}");
                clients[index] = replacement;
                facts.homes.insert(replacement, workspace);
                assert_eq!(desktop.home(window), None, "{trace}");
                assert_eq!(
                    desktop.share(window, tag),
                    Err(Error::Window(window)),
                    "{trace}"
                );
                Ok(())
            }
        };
        result.unwrap_or_else(|err| panic!("{trace}: {err:?}"));
        history.check(&desktop, &facts, trace);
        if action == 15 {
            history.check_closed(&mut desktop, placement, trace);
        }
        if state & 2 != 0 && !history.visible.is_empty() {
            let at = (state >> 3) as usize % history.visible.len();
            let target = history.visible[at];
            let keyboard = state & 1 != 0;
            let input = format_args!("{trace}, input {target:?}, keyboard {keyboard}");
            history.input(&mut desktop, target, keyboard, input);
            history.check(&desktop, &facts, input);
        }
    }
    Ok(())
}

#[test]
fn last_matching_tag_removes_only_the_reference() -> Result<(), Error> {
    let mut d = Desktop::new(3);
    let left = connect(&mut d, "left")?;
    let right = connect(&mut d, "right")?;
    let a = tail(&d, left);
    let b = tail(&d, right);
    let window = d.open(a)?;
    let reference = Placement {
        window,
        workspace: b,
    };
    for tag in ["docs", "web"] {
        d.subscribe(a, tag, Subscription::Saved)?;
        d.subscribe(b, tag, Subscription::Saved)?;
        d.share(window, tag)?;
    }
    assert!(d.members(a).eq([window]));
    assert!(d.members(b).eq([window]));
    d.hide(reference)?;
    d.unshare(window, "docs")?;
    assert!(d.members(b).eq([window]));
    assert!(d.eligible(b).next().is_none());
    assert!(d.eligible(a).eq([window]));
    d.unshare(window, "web")?;
    assert!(!d.is_member(reference));
    assert!(d.members(a).eq([window]));
    assert_eq!(d.hide(reference), Err(Error::NotMember(reference)));
    d.share(window, "web")?;
    assert!(d.members(b).eq([window]));
    assert!(d.eligible(b).next().is_none());
    d.unhide(reference)?;
    d.move_home(window, b)?;
    d.unshare(window, "web")?;
    assert!(d.members(a).next().is_none());
    assert!(d.eligible(b).eq([window]));
    d.close(window)?;
    assert!(d.visible().next().is_none());
    assert_eq!(d.close(window), Err(Error::Window(window)));
    let missing = WindowId::new(3, u32::MAX, 1);
    assert_eq!(d.move_home(missing, b), Err(Error::Window(missing)));
    Ok(())
}

#[test]
fn only_persistent_reasons_consume_a_tail() -> Result<(), Error> {
    let mut d = Desktop::new(4);
    let output = connect(&mut d, "panel")?;
    let a = tail(&d, output);
    let window = d.open(a)?;
    d.share(window, "docs")?;
    let b = tail(&d, output);
    d.subscribe(b, "docs", Subscription::Temporary)?;
    assert!(d.members(b).eq([window]));
    assert_eq!(d.list(output).unwrap(), [a, b]);
    d.subscribe(b, "mail", Subscription::Saved)?;
    let c = tail(&d, output);
    assert_eq!(d.list(output).unwrap(), [a, b, c]);
    assert!(d.members(c).next().is_none());
    d.unsubscribe(b, "mail")?;
    assert_eq!(d.list(output).unwrap(), [a, c]);
    assert_eq!(d.open(b), Err(Error::Workspace(b)));
    d.rename(a, Some("editor"))?;
    d.close(window)?;
    assert_eq!(d.list(output).unwrap(), [a, c]);
    d.rename(a, None)?;
    assert_eq!(d.list(output).unwrap(), [c]);
    assert_eq!(d.active(output), Some(c));
    Ok(())
}

#[test]
fn detached_groups_restore_in_order_except_explicit_moves() -> Result<(), Error> {
    let mut d = Desktop::new(5);
    let left = connect(&mut d, "left")?;
    let right = connect(&mut d, "right")?;
    let a = tail(&d, left);
    let editor = d.open(a)?;
    let b = tail(&d, right);
    let browser = d.open(b)?;
    let moved = tail(&d, right);
    let chat = d.open(moved)?;
    let c = tail(&d, right);
    let terminal = d.open(c)?;
    d.activate(right, c)?;
    let end = tail(&d, left);
    d.disconnect(right)?;
    assert_eq!(d.list(left).unwrap(), [a, b, moved, c, end]);
    d.move_workspace(moved, left, 0)?;
    assert_eq!(d.list(left).unwrap(), [moved, a, b, c, end]);
    d.disconnect(left)?;
    assert!(d.outputs().next().is_none());
    assert!(d.visible().next().is_none());
    for (workspace, window) in [(a, editor), (b, browser), (moved, chat), (c, terminal)] {
        assert_eq!(d.output(workspace), None);
        assert_eq!(d.home(window), Some(workspace));
        assert!(d.members(workspace).eq([window]));
    }
    let panel = connect(&mut d, "left")?;
    let external = connect(&mut d, "right")?;
    assert_ne!(external, right);
    assert_eq!(d.disconnect(right), Err(Error::Output(right)));
    assert_eq!(d.list(panel).unwrap(), [moved, a, tail(&d, panel)]);
    assert_eq!(d.list(external).unwrap(), [b, c, tail(&d, external)]);
    assert_eq!(d.output(moved), Some(panel));
    assert_eq!(d.active(external), Some(c));
    assert!(d.visible().any(|p| p.window == terminal));
    Ok(())
}

#[test]
fn scratch_workspace_returns_to_live_history_with_independent_order_and_focus() -> Result<(), Error>
{
    let mut d = Desktop::new(6);
    let output = connect(&mut d, "panel")?;
    let home = tail(&d, output);
    let editor = d.open(home)?;
    let browser = d.open(home)?;
    d.focus(Placement {
        workspace: home,
        window: browser,
    })?;
    let transient = tail(&d, output);
    let last = d.open(transient)?;
    d.activate(output, transient)?;
    let end = tail(&d, output);
    let scratch = d.toggle_scratch_workspace(output)?;
    assert_eq!(d.list(output).unwrap(), [home, transient, scratch, end]);
    assert_eq!(d.active(output), Some(scratch));
    assert_eq!(d.previous(output), Some(transient));
    assert_eq!(d.name(scratch), None);
    assert!(d.subscriptions(scratch).next().is_none());
    assert!(d.members(scratch).next().is_none());

    let notes = d.open(scratch)?;
    let shell = d.open(scratch)?;
    d.focus(Placement {
        workspace: scratch,
        window: shell,
    })?;
    d.close(last)?;
    assert_eq!(d.toggle_scratch_workspace(output)?, home);
    assert!(d.members(home).eq([editor, browser]));
    assert_eq!(d.focused(home), Some(browser));
    d.move_before(scratch, home)?;
    d.activate(output, end)?;
    d.activate(output, scratch)?;
    assert_eq!(d.toggle_scratch_workspace(output)?, end);
    assert_eq!(d.toggle_scratch_workspace(output)?, scratch);
    assert_eq!(d.list(output).unwrap(), [scratch, home, end]);
    assert!(d.members(scratch).eq([notes, shell]));
    assert_eq!(d.focused(scratch), Some(shell));
    d.close(shell)?;
    d.move_home(notes, home)?;
    assert_eq!(d.list(output).unwrap(), [home, end]);
    assert_eq!(d.active(output), Some(end));
    assert_eq!(d.previous(output), Some(home));
    assert_eq!(d.activate(output, scratch), Err(Error::Workspace(scratch)));
    Ok(())
}

#[test]
fn scratch_workspace_never_consumes_or_pins_the_real_tail() -> Result<(), Error> {
    let mut d = Desktop::new(7);
    let output = connect(&mut d, "panel")?;
    let end = tail(&d, output);
    let unused = d.toggle_scratch_workspace(output)?;
    assert_ne!(unused, end);
    assert_eq!(d.list(output).unwrap(), [unused, end]);
    d.rename(unused, None)?;
    d.subscribe(unused, "docs", Subscription::Temporary)?;
    d.unsubscribe(unused, "docs")?;
    assert_eq!(d.toggle_scratch_workspace(output)?, end);
    assert_eq!(d.previous(output), None);
    assert_eq!(d.list(output).unwrap(), [end]);

    let scratch = d.toggle_scratch_workspace(output)?;
    assert_eq!(scratch.slot(), unused.slot());
    assert_ne!(scratch, unused);
    let window = d.open(scratch)?;
    assert_eq!(d.list(output).unwrap(), [scratch, end]);
    d.rename(scratch, Some("notes"))?;
    d.close(window)?;
    assert_eq!(d.toggle_scratch_workspace(output)?, end);
    d.subscribe(scratch, "docs", Subscription::Saved)?;
    d.rename(scratch, None)?;
    assert_eq!(d.toggle_scratch_workspace(output)?, scratch);
    d.subscribe(scratch, "docs", Subscription::Temporary)?;
    assert_eq!(d.list(output).unwrap(), [end]);
    assert_eq!(d.active(output), Some(end));

    let home = d.open(end)?;
    let fallback = tail(&d, output);
    let scratch = d.toggle_scratch_workspace(output)?;
    d.close(home)?;
    assert_eq!(d.previous(output), None);
    assert_eq!(d.toggle_scratch_workspace(output)?, fallback);
    assert_eq!(d.open(scratch), Err(Error::Workspace(scratch)));
    assert_eq!(d.list(output).unwrap(), [fallback]);
    Ok(())
}

#[test]
fn scratch_workspace_follows_saved_affinity_until_explicitly_moved() -> Result<(), Error> {
    let mut d = Desktop::new(8);
    let left = connect(&mut d, "left")?;
    let right = connect(&mut d, "right")?;
    let a = tail(&d, left);
    let b = tail(&d, right);
    d.open(a)?;
    d.open(b)?;
    let local = d.toggle_scratch_workspace(left)?;
    d.open(local)?;
    let guest = d.toggle_scratch_workspace(right)?;
    let window = d.open(guest)?;
    let end = tail(&d, left);
    d.disconnect(right)?;
    assert_eq!(d.active(left), Some(local));
    assert_eq!(d.output(guest), Some(left));
    let loan = connect(&mut d, "loan")?;
    assert_eq!(loan.slot(), right.slot());
    assert_eq!(d.toggle_scratch_workspace(right), Err(Error::Output(right)));
    let empty = d.toggle_scratch_workspace(loan)?;
    assert_ne!(empty, guest);
    d.disconnect(loan)?;
    assert_eq!(d.list(left).unwrap(), [a, local, b, guest, end]);

    d.activate(left, guest)?;
    assert_eq!(d.toggle_scratch_workspace(left)?, local);
    let right = connect(&mut d, "right")?;
    assert_eq!(d.active(left), Some(local));
    assert_eq!(d.active(right), Some(guest));
    assert_eq!(d.toggle_scratch_workspace(right)?, b);
    assert_eq!(d.toggle_scratch_workspace(right)?, guest);
    d.move_workspace(guest, left, 0)?;
    assert_eq!(d.active(right), Some(b));
    assert_eq!(d.affinity(guest), d.saved(left));
    assert_eq!(d.home(window), Some(guest));
    assert_eq!(d.toggle_scratch_workspace(left)?, a);
    assert_eq!(d.toggle_scratch_workspace(left)?, local);
    let replacement = d.toggle_scratch_workspace(right)?;
    assert_eq!(d.output(replacement), Some(right));
    d.move_workspace(replacement, left, 0)?;
    assert_eq!(d.active(right), Some(b));
    assert_eq!(d.list(left).unwrap(), [guest, a, local, end]);
    Ok(())
}

#[test]
fn scratch_workspace_final_detach_keeps_only_persistent_destinations() -> Result<(), Error> {
    let mut d = Desktop::new(9);
    let output = connect(&mut d, "panel")?;
    let home = tail(&d, output);
    d.open(home)?;
    let end = tail(&d, output);
    let unused = d.toggle_scratch_workspace(output)?;
    d.disconnect(output)?;
    assert_eq!(d.open(unused), Err(Error::Workspace(unused)));
    let output = connect(&mut d, "panel")?;
    assert_eq!(d.list(output).unwrap(), [home, end]);
    assert_eq!(d.active(output), Some(home));

    let scratch = d.toggle_scratch_workspace(output)?;
    let resident = d.open(scratch)?;
    d.disconnect(output)?;
    let loan = connect(&mut d, "loan")?;
    let other = d.toggle_scratch_workspace(loan)?;
    assert_ne!(other, scratch);
    d.open(other)?;
    let returned = connect(&mut d, "panel")?;
    assert_eq!(d.active(loan), Some(other));
    assert_eq!(d.active(returned), Some(scratch));
    assert_eq!(d.focused(scratch), Some(resident));
    assert_eq!(d.toggle_scratch_workspace(returned)?, home);
    d.close(resident)?;
    assert_eq!(d.previous(returned), None);
    assert_eq!(d.list(returned).unwrap(), [home, tail(&d, returned)]);
    Ok(())
}
