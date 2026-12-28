use yambaru_core::{Desktop, Error, Placement, SavedOutput, Subscription};

#[test]
fn attention_survives_local_focus_suppression_and_detachment() -> Result<(), Error> {
    let mut desktop = Desktop::new(6);
    let panel = desktop.connect(SavedOutput::new("panel", None))?;
    let dock = desktop.connect(SavedOutput::new("dock", None))?;
    let a = desktop.active(panel).unwrap();
    let b = desktop.active(dock).unwrap();
    let owner = desktop.open(a)?;
    let window = desktop.open(a)?;
    let preview = Placement {
        window,
        workspace: b,
    };
    desktop.share(window, "mail")?;
    desktop.subscribe(b, "mail", Subscription::Saved)?;
    desktop.set_urgent(window, true)?;
    assert_eq!(desktop.focused(a), Some(owner));
    desktop.focus(preview)?;
    assert!(desktop.urgent(window));
    desktop.hide(preview)?;
    desktop.set_minimized(window, true)?;
    desktop.set_sleeping(true);
    desktop.disconnect(dock)?;
    desktop.disconnect(panel)?;
    assert!(desktop.urgent(window));
    assert_eq!(desktop.output(b), None);

    let replacement = desktop.connect(SavedOutput::new("dock", None))?;
    assert_ne!(replacement, dock);
    desktop.set_minimized(window, false)?;
    desktop.unhide(preview)?;
    assert!(!desktop.is_visible(preview));
    desktop.set_sleeping(false);
    assert!(desktop.is_visible(preview));
    assert!(desktop.urgent(window));
    desktop.set_urgent(window, false)?;
    assert!(!desktop.urgent(window));
    assert_eq!(desktop.focused(a), Some(owner));
    assert_eq!(desktop.focused(b), Some(window));
    Ok(())
}

#[test]
fn indicator_labels_follow_shares_and_subscriptions_not_inferred_membership() -> Result<(), Error> {
    let mut desktop = Desktop::new(7);
    let panel = desktop.connect(SavedOutput::new("panel", None))?;
    let a = desktop.active(panel).unwrap();
    let window = desktop.open(a)?;
    let b = desktop.list(panel).unwrap()[1];
    desktop.subscribe(a, "tools", Subscription::Saved)?;
    desktop.subscribe(b, "tools", Subscription::Temporary)?;
    desktop.subscribe(b, "docs", Subscription::Temporary)?;
    desktop.share(window, "tools")?;
    desktop.share(window, "tools")?;
    desktop.share(window, "chat")?;
    assert!(desktop.tags(window).eq(["chat", "tools"]));
    assert!(desktop.subscriptions(b).eq([
        ("docs", Subscription::Temporary),
        ("tools", Subscription::Temporary),
    ]));
    assert_eq!(desktop.home(window), Some(a));
    assert_eq!(desktop.list(panel).unwrap(), [a, b]);
    desktop.set_urgent(window, true)?;
    desktop.share(window, "docs")?;
    desktop.move_home(window, b)?;
    desktop.move_home(window, b)?;
    assert_eq!(desktop.home(window), Some(b));
    assert!(desktop.urgent(window));
    assert!(desktop.tags(window).eq(["chat", "docs", "tools"]));
    assert!(desktop.members(a).eq([window]));
    assert!(desktop.members(b).eq([window]));
    let tail = desktop.list(panel).unwrap()[2];
    desktop.subscribe(b, "docs", Subscription::Saved)?;
    desktop.unsubscribe(b, "tools")?;
    desktop.unshare(window, "docs")?;
    assert!(desktop.subscriptions(b).eq([("docs", Subscription::Saved)]));
    assert!(desktop.tags(window).eq(["chat", "tools"]));
    assert!(desktop.members(b).eq([window]));
    assert_eq!(desktop.list(panel).unwrap(), [a, b, tail]);
    Ok(())
}

#[test]
fn retired_slots_do_not_transfer_attention_or_labels() -> Result<(), Error> {
    let mut desktop = Desktop::new(8);
    let panel = desktop.connect(SavedOutput::new("panel", None))?;
    let home = desktop.active(panel).unwrap();
    let window = desktop.open(home)?;
    let workspace = desktop.list(panel).unwrap()[1];
    desktop.subscribe(workspace, "mail", Subscription::Temporary)?;
    desktop.set_urgent(window, true)?;
    desktop.share(window, "mail")?;
    desktop.close(window)?;
    let replacement = desktop.open(workspace)?;
    let new_tail = desktop.list(panel).unwrap()[1];
    assert_eq!(replacement.slot(), window.slot());
    assert_eq!(new_tail.slot(), home.slot());
    assert!(!desktop.urgent(window));
    assert!(!desktop.urgent(replacement));
    assert_eq!(desktop.set_urgent(window, true), Err(Error::Window(window)));
    assert!(!desktop.urgent(replacement));
    desktop.share(replacement, "tools")?;
    desktop.subscribe(new_tail, "tools", Subscription::Temporary)?;
    assert!(desktop.tags(window).next().is_none());
    assert!(desktop.subscriptions(home).next().is_none());
    assert!(desktop.members(new_tail).eq([replacement]));
    Ok(())
}
