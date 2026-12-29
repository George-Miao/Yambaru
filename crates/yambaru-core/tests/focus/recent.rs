use yambaru_core::control::{Role, Target, Transfer};
use yambaru_core::layout::{ColumnEdit, Expansion, Mode};
use yambaru_core::scene::{Choice, Scene, WindowScope};
use yambaru_core::{Placement, Subscription};

use super::{clipped, connect, head, mapped, shared, strip};

#[test]
fn scopes_preserve_family_recency_and_prefer_the_controlling_copy() {
    let (mut scene, first, home, copy) = shared();
    let output = first.output;
    let workspace = *scene.desktop().list(output).unwrap().last().unwrap();
    let inactive = Target {
        output,
        placement: Placement {
            window: scene.desktop_mut().open(workspace).unwrap(),
            workspace,
        },
    };
    let remote = Target {
        output: home.output,
        placement: Placement {
            window: scene.desktop_mut().open(home.placement.workspace).unwrap(),
            workspace: home.placement.workspace,
        },
    };
    scene.solve(head, mapped).unwrap();
    let order = [inactive, copy, remote, first, home, inactive].map(|t| t.placement.window);
    let targets = |scope| {
        scene
            .choices(scope, output, order, |_| true)
            .into_iter()
            .map(Choice::target)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        targets(WindowScope::Global),
        [inactive, home, remote, first]
    );
    assert_eq!(targets(WindowScope::Output), [inactive, copy, first]);
    assert_eq!(targets(WindowScope::Workspace), [copy, first]);
    assert_eq!(
        scene.desktop().active(output),
        Some(first.placement.workspace)
    );
    assert_eq!(
        scene.desktop().focused(workspace),
        Some(inactive.placement.window)
    );

    let window = home.placement.window;
    let live = scene.choices(WindowScope::Global, output, [window], |id| {
        id != home.output
    });
    assert_eq!(live[0].target(), copy);
    let local = scene.choices(WindowScope::Workspace, output, [window], |_| true)[0];
    assert!(scene.choose(local).is_some());
    scene.solve(head, mapped).unwrap();
    assert_eq!(scene.control().role(copy), Some(Role::Preview));
    assert_eq!(scene.control().owner(window), Some(home));
    assert_eq!(scene.control_mut().keyboard(copy), Transfer::Applied);
    assert_eq!(
        scene.choices(WindowScope::App, home.output, [window], |_| true),
        [local]
    );
}

#[test]
fn active_copies_outrank_an_inactive_home_then_fall_back_to_other_shares() {
    let (mut scene, _, home, copy) = shared();
    let window = home.placement.window;
    let (output, workspace) = connect(&mut scene, "projector");
    let local = Placement { window, workspace };
    let extra = *scene.desktop().list(copy.output).unwrap().last().unwrap();
    for id in [workspace, extra] {
        scene
            .desktop_mut()
            .subscribe(id, "docs", Subscription::Saved)
            .unwrap();
    }
    let other = *scene.desktop().list(home.output).unwrap().last().unwrap();
    scene.desktop_mut().activate(home.output, other).unwrap();
    let best = |scene: &Scene| {
        scene.choices(WindowScope::Global, output, [window], |_| true)[0]
            .target()
            .placement
    };
    assert_eq!(best(&scene), local);
    scene.desktop_mut().hide(local).unwrap();
    assert_eq!(best(&scene), copy.placement);
    scene.desktop_mut().hide(copy.placement).unwrap();
    assert_eq!(best(&scene), home.placement);
    scene.desktop_mut().hide(home.placement).unwrap();
    assert_eq!(
        best(&scene),
        Placement {
            window,
            workspace: extra
        }
    );
}

#[test]
fn rejoining_cannot_inherit_a_choice_or_its_controller_preference() {
    let (mut scene, first, home, copy) = shared();
    let window = home.placement.window;
    assert_eq!(scene.control_mut().keyboard(copy), Transfer::Applied);
    let old = scene.choices(WindowScope::Global, home.output, [window], |_| true)[0];
    assert_eq!(old.target(), copy);
    scene.desktop_mut().unshare(window, "docs").unwrap();
    scene.desktop_mut().share(window, "docs").unwrap();
    assert!(!scene.choice_current(old));
    assert!(scene.choose(old).is_none());
    assert_eq!(
        scene.desktop().focused(first.placement.workspace),
        Some(first.placement.window)
    );
    assert_eq!(
        scene.choices(WindowScope::Global, home.output, [window], |_| true)[0].target(),
        home
    );
    let fresh = scene.choices(WindowScope::Output, copy.output, [window], |_| true)[0];
    assert_eq!(fresh.target(), old.target());
    assert!(scene.choose(fresh).is_some());
}

#[test]
fn inactive_selection_preflights_grabs_sleep_and_output_replacement_before_activation() {
    let (mut scene, [first]) = strip();
    let output = first.output;
    let workspace = *scene.desktop().list(output).unwrap().last().unwrap();
    let resident = scene.desktop_mut().open(workspace).unwrap();
    let window = scene.desktop_mut().open(workspace).unwrap();
    scene.solve(head, mapped).unwrap();
    let choice = scene.choices(WindowScope::Output, output, [window], |_| true)[0];
    let blocked = |scene: &mut Scene| {
        assert!(
            scene
                .choices(WindowScope::Global, output, [window], |_| true)
                .is_empty()
        );
        assert!(!scene.choice_current(choice));
        assert!(scene.choose(choice).is_none());
        assert_eq!(
            scene.desktop().active(output),
            Some(first.placement.workspace)
        );
        assert_eq!(scene.desktop().focused(workspace), Some(resident));
    };
    let pan = scene.begin_pan(output).unwrap();
    blocked(&mut scene);
    scene.control_mut().end_grab(pan);
    scene.desktop_mut().set_sleeping(true);
    blocked(&mut scene);
    scene.desktop_mut().set_sleeping(false);
    scene.desktop_mut().disconnect(output).unwrap();
    assert!(scene.choose(choice).is_none());
    let (fresh, _) = connect(&mut scene, "panel");
    assert!(scene.choose(choice).is_none());
    assert_eq!(
        scene.desktop().active(fresh),
        Some(first.placement.workspace)
    );
    assert_eq!(scene.desktop().focused(workspace), Some(resident));
    let next = scene.choices(WindowScope::Output, fresh, [window], |_| true)[0];
    assert!(scene.choose(next).is_some());
    assert_eq!(scene.desktop().active(fresh), Some(workspace));
    assert_eq!(
        scene.desktop().previous(fresh),
        Some(first.placement.workspace)
    );
    assert_eq!(scene.desktop().focused(workspace), Some(window));
    assert_eq!(scene.control().owner(window), None);
    scene.solve(head, mapped).unwrap();
    assert!(scene.control().view(next.target()).is_some());
}

#[test]
fn rollback_reverses_only_its_own_shared_projection() {
    for intervening in [false, true] {
        let (mut scene, _, home, copy) = shared();
        let window = home.placement.window;
        let choice = scene.choices(WindowScope::Output, copy.output, [window], |_| true)[0];
        let mut visit = scene.choose(choice).unwrap();
        scene.solve(head, mapped).unwrap();
        assert_eq!(scene.control().owner(window), Some(home));
        assert!(scene.project_visit(&mut visit));
        assert_eq!(scene.control().owner(window), Some(copy));
        if intervening {
            assert_eq!(scene.control_mut().keyboard(home), Transfer::Applied);
            assert_eq!(scene.control_mut().keyboard(copy), Transfer::Applied);
        }
        scene.cancel_visit(visit);
        assert_eq!(
            scene.control().owner(window),
            Some(if intervening { copy } else { home })
        );
    }
}

#[test]
fn cancelling_a_visit_restores_the_summoned_window_by_identity() {
    let (mut scene, [source, pad, other]) = strip();
    let output = source.output;
    let original = source.placement.workspace;
    let area = head(output).area;
    assert!(scene.register_scratchpad(pad.placement.window, "pad".into(), area, area.size));
    scene.toggle_named_scratchpad(original, "pad").unwrap();
    scene.focus(pad.placement).unwrap();
    let destination = *scene.desktop().list(output).unwrap().last().unwrap();
    let window = scene.desktop_mut().open(destination).unwrap();
    let choice = scene.choices(WindowScope::Global, output, [window], |_| true)[0];
    let visit = scene.choose(choice).unwrap();
    assert_eq!(scene.desktop().summoned(), None);
    // A named client can arrive while the destination is being configured.
    assert!(scene.register_scratchpad(other.placement.window, "other".into(), area, area.size));
    scene.desktop_mut().close(window).unwrap();
    scene.cancel_visit(visit);
    assert_eq!(scene.desktop().active(output), Some(original));
    assert_eq!(scene.desktop().summoned(), Some(pad.placement));
    assert_eq!(
        scene.desktop().focused(original),
        Some(pad.placement.window)
    );
}

#[test]
fn suppression_and_expansion_revoke_previewed_placements() {
    let (mut scene, slots @ [top, local, hidden, minimized, pad, under]) = strip();
    let workspace = top.placement.workspace;
    let order = slots.map(|t| t.placement.window);
    let before = scene.choices(WindowScope::Global, top.output, order, |_| true);
    scene.desktop_mut().hide(local.placement).unwrap();
    scene
        .desktop_mut()
        .set_hidden(hidden.placement.window, true)
        .unwrap();
    scene
        .desktop_mut()
        .set_minimized(minimized.placement.window, true)
        .unwrap();
    let area = head(top.output).area;
    assert!(scene.register_scratchpad(pad.placement.window, "note".into(), area, area.size));
    assert!(
        scene
            .layout_mut(workspace)
            .unwrap()
            .expand(Some((top.placement.window, Expansion::Fullscreen)))
    );
    assert_eq!(
        scene.choices(WindowScope::Global, top.output, order, |_| true),
        [before[0]]
    );
    for &choice in &before[1..] {
        assert!(scene.choose(choice).is_none());
    }
    scene.desktop_mut().hide(top.placement).unwrap();
    assert_eq!(
        scene.choices(WindowScope::Global, top.output, order, |_| true),
        [before[5]]
    );
    assert_eq!(before[5].target(), under);
}

#[test]
fn switching_reveals_clipped_columns_unselected_tabs_and_monocle_siblings() {
    let (mut scene, [a, b, c]) = strip();
    let workspace = a.placement.workspace;
    let reveal = |scene: &mut Scene, target: Target| {
        assert_eq!(scene.control().view(target), None);
        let choice = scene.choices(
            WindowScope::Workspace,
            a.output,
            [target.placement.window],
            |_| true,
        )[0];
        assert!(scene.choose(choice).is_some());
        assert_eq!(scene.control().view(target), None);
        scene.solve(head, mapped).unwrap();
        assert!(scene.control().view(target).is_some());
    };
    reveal(&mut scene, c);
    scene.focus(b.placement).unwrap();
    scene.solve(head, mapped).unwrap();
    let owner = scene.control().lifetime(b).unwrap();
    for edit in [ColumnEdit::StackLeft, ColumnEdit::ToggleTabs] {
        assert!(scene.edit_column(owner, edit, |_| true));
        scene.solve(head, mapped).unwrap();
    }
    reveal(&mut scene, a);
    assert_eq!(scene.control().view(a).unwrap().tab, Some((1, 2)));
    scene.layout_mut(workspace).unwrap().set_mode(Mode::Monocle);
    scene.focus(a.placement).unwrap();
    scene.solve(head, mapped).unwrap();
    reveal(&mut scene, b);
    assert_eq!(scene.control().view(a), None);
}

#[test]
fn only_an_accepted_switch_on_another_head_supersedes_a_pending_reveal() {
    for blocked in [true, false] {
        let (mut scene, first, preview, request) = clipped();
        let window = preview.placement.window;
        let choice = scene.choices(WindowScope::Global, first.output, [window], |_| true)[0];
        assert_ne!(choice.target().output, first.output);
        assert!(scene.reveal(&request));
        if blocked {
            scene.control_mut().consume(0x110);
        }
        assert_eq!(scene.choose(choice).is_some(), !blocked);
        scene.solve(head, mapped).unwrap();
        assert_eq!(scene.revealed(request), blocked.then_some(preview));
    }
}
