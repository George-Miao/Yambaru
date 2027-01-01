use std::time::Duration;

use yambaru_core::control::{
    Change, Click, ColorKey, Content, Control, Feedback, Grab, Role, Target, Transfer, View,
};
use yambaru_core::geometry::{Point, Rect, Scale, Size};
use yambaru_core::layout::{Layout, Limits, Mode};
use yambaru_core::presented::{Fit, Hit, Surface};
use yambaru_core::{Desktop, Error, Placement, SavedOutput, Subscription, WindowId, WorkspaceId};

fn rect(x: i32, y: i32, width: u32, height: u32) -> Rect {
    Rect {
        origin: Point { x, y },
        size: Size::new(width, height).unwrap(),
    }
}

fn tiles(desktop: &Desktop, workspace: WorkspaceId, mode: Mode) -> Layout {
    let mut layout = Layout::default();
    layout.set_mode(mode);
    for window in desktop.eligible(workspace) {
        assert!(layout.insert(window, Limits::default()));
    }
    layout
}

fn solve<const N: usize>(
    desktop: &Desktop,
    workspace: WorkspaceId,
    layout: &mut Layout,
    area: Rect,
    units: u32,
    color: ColorKey,
    expected: [(WindowId, Rect); N],
) -> [View; N] {
    let output = desktop.output(workspace).unwrap();
    assert_eq!(desktop.active(output), Some(workspace));
    let plan = layout.solve(area).unwrap();
    assert_eq!(plan.slots.len(), N);
    assert!(
        desktop
            .eligible(workspace)
            .eq(plan.slots.iter().map(|s| s.window))
    );
    std::array::from_fn(|i| {
        let slot = &plan.slots[i];
        assert_eq!((slot.window, slot.rect), expected[i]);
        assert_eq!(slot.clip, Some(slot.rect));
        let placement = Placement {
            window: slot.window,
            workspace,
        };
        assert!(desktop.visible().any(|p| p == placement));
        View {
            target: Target { placement, output },
            tab: slot.tab_position(),
            slot: slot.rect,
            clip: slot.clip.unwrap(),
            scale: Scale::new(units).unwrap(),
            color,
            content: Content::Mapped,
        }
    })
}

fn owner(control: &Control, view: View) -> Feedback {
    let window = view.target.placement.window;
    assert_eq!(control.owner(window), Some(view.target));
    assert_eq!(control.role(view.target), Some(Role::Owner));
    let feedback = control.feedback(window).unwrap();
    assert_eq!(feedback.target, view.target);
    assert_eq!(feedback.size, view.slot.size);
    assert_eq!(feedback.scale, view.scale);
    assert_eq!(feedback.color, view.color);
    feedback
}

fn pair(control: &Control, active: View, preview: View) -> Feedback {
    let window = active.target.placement.window;
    let outputs: Vec<_> = control.outputs(window).collect();
    assert_eq!(outputs.len(), 2);
    assert!(outputs.contains(&active.target.output));
    assert!(outputs.contains(&preview.target.output));
    assert_eq!(control.role(preview.target), Some(Role::Preview));
    assert_eq!(control.view(active.target), Some(active));
    assert_eq!(control.view(preview.target), Some(preview));
    owner(control, active)
}

fn flip(surface: &mut Surface, control: &Control, target: Target) {
    let frame = surface.plan(control, target).unwrap();
    assert!(surface.submit(control, &frame));
    assert!(surface.present(frame));
}

fn transfer(surface: &Surface, control: &mut Control, target: Target, x: f64, y: f64) {
    assert_eq!(surface.hit(control, target, x, y), Some(Hit::Preview));
    assert_eq!(control.press(target, 1), Click::Consume);
    assert_eq!(control.release(1), Click::Consume);
}

fn local(hit: Option<Hit>, expected_x: f64, expected_y: f64) {
    let Some(Hit::Owner { x, y }) = hit else {
        panic!("expected a hit on the controlling placement, got {hit:?}");
    };
    assert!((x - expected_x).abs() < 1e-9, "x = {x}");
    assert!((y - expected_y).abs() < 1e-9, "y = {y}");
}

#[test]
fn mixed_scale_control_survives_late_commits_and_unplug() -> Result<(), Error> {
    let mut desktop = Desktop::new(9);
    let panel = desktop.connect(SavedOutput::new("panel", None))?;
    let dock = desktop.connect(SavedOutput::new("dock", None))?;
    let a = desktop.active(panel).unwrap();
    let b = desktop.active(dock).unwrap();
    let browser = desktop.open(a)?;
    let editor = desktop.open(a)?;
    let mail = desktop.open(b)?;
    let previous = *desktop.list(dock).unwrap().last().unwrap();
    desktop.rename(previous, Some("notes"))?;
    desktop.activate(dock, previous)?;
    desktop.activate(dock, b)?;
    assert_eq!(desktop.previous(dock), Some(previous));
    desktop.subscribe(b, "docs", Subscription::Saved)?;
    desktop.share(browser, "docs")?;

    let mut strip = tiles(&desktop, a, Mode::Scroll);
    let mut master = tiles(&desktop, b, Mode::Master);
    let left = |desktop: &Desktop, layout: &mut Layout| {
        solve(
            desktop,
            a,
            layout,
            rect(17, 29, 1001, 701),
            120,
            ColorKey(1),
            [
                (browser, rect(17, 29, 500, 701)),
                (editor, rect(517, 29, 500, 701)),
            ],
        )
    };
    let right = |desktop: &Desktop, layout: &mut Layout| {
        solve(
            desktop,
            b,
            layout,
            rect(1020, 41, 907, 803),
            180,
            ColorKey(2),
            [
                (mail, rect(1020, 41, 453, 803)),
                (browser, rect(1473, 41, 454, 803)),
            ],
        )
    };
    let [home, text] = left(&desktop, &mut strip);
    let [inbox, shared] = right(&desktop, &mut master);
    assert_eq!(shared.scale.pixels(inbox.slot).right, 2210);
    assert_eq!(shared.scale.pixels(shared.slot).left, 2210);
    let mut control = Control::default();
    let provisional = |view: View| View {
        content: Content::Provisional,
        ..view
    };
    let pending = [inbox, provisional(shared), provisional(home), text];
    let changes = control.reconcile(&desktop, pending);
    assert!(!changes.contains(&Change::Enter(browser, panel)));
    assert!(!changes.contains(&Change::Enter(browser, dock)));
    assert!(control.outputs(browser).next().is_none());
    assert_eq!(control.owner(browser), None);
    assert_eq!(control.press(shared.target, 1), Click::Reject);
    assert!(control.outputs(editor).eq([panel]));
    assert!(control.outputs(mail).eq([dock]));
    let initial = control.feedback(browser).unwrap();
    assert_eq!(initial.target, home.target);
    let mut surface = Surface::new(browser, Duration::from_millis(50));
    let ms = Duration::from_millis;
    let first = surface.sync(&control, 1, ms(0)).unwrap().unwrap();
    assert_eq!(first.feedback, initial);
    surface.ack(browser, first.serial).unwrap();
    for view in [home, shared] {
        assert_eq!(control.role(view.target), None);
        assert!(surface.plan(&control, view.target).is_none());
    }
    let small = rect(0, 0, 500, 701);
    let tall = rect(7, 11, 454, 803);
    let original = surface.commit(browser, 1, small).unwrap();
    for view in [home, shared] {
        assert!(Fit::new(original.geometry, view.slot, view.clip).is_some());
    }
    let changes = control.reconcile(&desktop, [inbox, shared, home, text]);
    assert!(changes.contains(&Change::Enter(browser, panel)));
    assert!(changes.contains(&Change::Enter(browser, dock)));
    assert_eq!(pair(&control, home, shared), initial);
    assert!(surface.sync(&control, 2, ms(1)).unwrap().is_none());
    flip(&mut surface, &control, home.target);
    flip(&mut surface, &control, shared.target);

    // The preview is letterboxed; neither a bar nor the far edge takes input.
    let fit = surface.displayed(dock).unwrap().fit();
    let (x, y) = fit.map(0., 0.);
    assert!((x - 1473.).abs() < 1e-9);
    assert!((y - 124.246).abs() < 1e-9);
    assert_eq!(surface.hit(&control, shared.target, 1700., 124.), None);
    assert_eq!(
        surface.hit(&control, shared.target, 1700., 125.),
        Some(Hit::Preview)
    );
    assert_eq!(surface.hit(&control, shared.target, 1927., 442.5), None);
    transfer(&surface, &mut control, shared.target, 1700., 442.5);
    let second = surface.sync(&control, 3, ms(10)).unwrap().unwrap();
    assert_eq!(second.feedback, pair(&control, shared, home));
    surface.ack(browser, second.serial).unwrap();
    assert_eq!(surface.barrier(ms(59)), Some(ms(60)));
    assert_eq!(surface.barrier(ms(60)), None);
    flip(&mut surface, &control, shared.target);
    assert_eq!(surface.displayed(dock).unwrap().commit(), original);
    local(
        surface.hit(&control, shared.target, 1700., 442.5),
        250.,
        350.5,
    );
    local(
        surface.hit(&control, shared.target, 1586.5, 442.5),
        125.,
        350.5,
    );
    assert_eq!(surface.hit(&control, shared.target, 1700., 42.), None);
    assert_eq!(control.press(shared.target, 1), Click::Forward);
    assert_eq!(control.release(1), Click::Forward);

    transfer(&surface, &mut control, home.target, 267., 379.5);
    let third = surface.sync(&control, 4, ms(70)).unwrap().unwrap();
    assert_eq!(third.feedback, initial);
    assert_eq!(pair(&control, home, shared), initial);
    assert_eq!(desktop.home(browser), Some(a));

    // B answers after control returned to A. Only the flip changes hit testing.
    let late = surface.commit(browser, 2, tall).unwrap();
    assert_eq!(late.serial, second.serial);
    assert_eq!(surface.requested(), Some(third));
    assert_eq!(surface.barrier(ms(71)), Some(third.deadline));
    assert!(surface.commit(browser, 1, small).is_err());
    assert_eq!(surface.committed(), Some(late));
    let next = surface.plan(&control, home.target).unwrap();
    assert!(surface.submit(&control, &next));
    local(surface.hit(&control, home.target, 34., 380.), 17., 351.);
    assert!(surface.present(next));
    assert_eq!(surface.hit(&control, home.target, 34., 380.), None);
    local(surface.hit(&control, home.target, 267., 379.5), 234., 412.5);
    flip(&mut surface, &control, shared.target);
    assert_eq!(
        surface.hit(&control, shared.target, 1700., 42.),
        Some(Hit::Preview)
    );
    assert_eq!(pair(&control, home, shared), initial);
    surface.ack(browser, third.serial).unwrap();
    let current = surface.commit(browser, 3, small).unwrap();
    assert_eq!(current.serial, third.serial);
    assert_eq!(surface.barrier(ms(72)), None);
    flip(&mut surface, &control, home.target);
    flip(&mut surface, &control, shared.target);
    local(surface.hit(&control, home.target, 34., 380.), 17., 351.);
    assert_eq!(left(&desktop, &mut strip), [home, text]);
    assert_eq!(right(&desktop, &mut master), [inbox, shared]);

    desktop.unshare(browser, "docs")?;
    assert!(master.remove(browser));
    let area = rect(1020, 41, 907, 803);
    let [alone] = solve(
        &desktop,
        b,
        &mut master,
        area,
        180,
        ColorKey(2),
        [(mail, area)],
    );
    let changes = control.reconcile(&desktop, [home, text, alone]);
    assert_eq!(changes, [Change::Leave(browser, dock)]);
    assert!(surface.sync(&control, 5, ms(80)).unwrap().is_none());
    assert_eq!(owner(&control, home), initial);
    assert!(control.outputs(browser).eq([panel]));
    assert_eq!(surface.displayed(dock).unwrap().commit(), current);
    assert_eq!(surface.hit(&control, shared.target, 1700., 442.5), None);
    assert_eq!(control.keyboard(shared.target), Transfer::Rejected);
    let exclusion = surface.submit_exclusion(&control, dock).unwrap();
    assert_eq!(surface.displayed(dock).unwrap().commit(), current);
    assert!(surface.present(exclusion));
    assert!(surface.displayed(dock).is_none());

    desktop.share(browser, "docs")?;
    assert!(master.insert(browser, Limits::default()));
    let restored = right(&desktop, &mut master);
    assert_eq!(restored, [inbox, shared]);
    let changes = control.reconcile(&desktop, [home, text, restored[0], restored[1]]);
    assert_eq!(changes, [Change::Enter(browser, dock)]);
    assert!(surface.sync(&control, 6, ms(90)).unwrap().is_none());
    assert_eq!(pair(&control, home, shared), initial);
    flip(&mut surface, &control, shared.target);
    assert_eq!(control.keyboard(shared.target), Transfer::Applied);
    let request = surface.sync(&control, 7, ms(100)).unwrap().unwrap();
    assert_eq!(request.feedback, pair(&control, shared, home));
    let grab = control.begin_grab(shared.target, Grab::Pointer).unwrap();
    assert_eq!(control.keyboard(home.target), Transfer::Deferred);
    assert_eq!(pair(&control, shared, home), request.feedback);
    let stale = surface.plan(&control, shared.target).unwrap();
    assert!(surface.submit(&control, &stale));

    desktop.disconnect(dock)?;
    surface.retire(dock);
    let remaining = left(&desktop, &mut strip);
    let changes = control.reconcile(&desktop, remaining);
    assert_eq!(changes.first(), Some(&Change::Cancelled(grab)));
    assert!(changes.contains(&Change::Leave(browser, dock)));
    assert_eq!(control.end_grab(grab), None);
    assert_eq!(owner(&control, home), initial);
    assert!(control.outputs(browser).eq([panel]));
    let request = surface.sync(&control, 8, ms(110)).unwrap().unwrap();
    assert_eq!(request.feedback, initial);
    assert!(surface.displayed(dock).is_none());
    desktop.disconnect(panel)?;
    surface.retire(panel);
    assert!(desktop.visible().next().is_none());
    control.reconcile(&desktop, []);
    assert!(surface.sync(&control, 9, ms(120)).unwrap().is_none());
    assert_eq!(control.owner(browser), None);
    assert_eq!(control.feedback(browser), None);
    assert!(control.outputs(browser).next().is_none());
    assert_eq!(surface.requested(), None);
    assert_eq!(surface.barrier(ms(121)), None);
    for (target, x, y) in [(home.target, 267., 379.5), (shared.target, 1700., 442.5)] {
        assert!(surface.displayed(target.output).is_none());
        assert!(surface.plan(&control, target).is_none());
        assert_eq!(surface.hit(&control, target, x, y), None);
        assert_eq!(control.keyboard(target), Transfer::Rejected);
    }

    // Restore the guest group first. Its previous workspace must not be
    // displaced by the panel's active workspace in the detached list.
    let dock2 = desktop.connect(SavedOutput::new("dock", None))?;
    assert_eq!(desktop.active(dock2), Some(b));
    assert_eq!(desktop.previous(dock2), Some(previous));
    let panel2 = desktop.connect(SavedOutput::new("panel", None))?;
    assert_eq!(panel2.slot(), dock.slot());
    assert_ne!(panel2.generation(), dock.generation());
    assert_eq!(desktop.previous(dock2), Some(previous));
    assert_eq!(desktop.output(previous), Some(dock2));
    assert_eq!(desktop.home(browser), Some(a));
    let [new_home, text] = left(&desktop, &mut strip);
    let [inbox, new_shared] = right(&desktop, &mut master);
    assert_eq!(new_home.target.output, panel2);
    assert_eq!(new_shared.target.output, dock2);
    control.reconcile(&desktop, [new_home, text, inbox, new_shared]);
    let request = surface.sync(&control, 10, ms(130)).unwrap().unwrap();
    assert_eq!(request.feedback, pair(&control, new_home, new_shared));
    flip(&mut surface, &control, new_shared.target);
    let fresh = surface.plan(&control, new_home.target).unwrap();
    assert!(surface.submit(&control, &fresh));
    assert!(!surface.present(stale));
    assert!(surface.displayed(dock).is_none());
    assert!(surface.displayed(panel2).is_none());
    assert!(surface.present(fresh));
    assert_eq!(surface.displayed(panel2).unwrap().target(), new_home.target);
    assert_eq!(
        surface.displayed(dock2).unwrap().target(),
        new_shared.target
    );
    assert_eq!(surface.hit(&control, shared.target, 1700., 442.5), None);
    assert_eq!(
        surface.hit(&control, new_shared.target, 1700., 442.5),
        Some(Hit::Preview)
    );
    local(
        surface.hit(&control, new_home.target, 267., 379.5),
        250.,
        350.5,
    );
    Ok(())
}
