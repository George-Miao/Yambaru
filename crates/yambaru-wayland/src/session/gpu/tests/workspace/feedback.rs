use super::jumps::tap;
use super::{
    Profile, Session, TestInput, Tile, WorkspaceMode, columns, gray, layout_shortcut, pixel,
    render_desktop, settle, unshaded, wait,
};
use crate::Feedback;

// Never print the payload, even when a privacy regression fails the test.
#[track_caller]
fn announced(session: &Session, expected: &str) -> Feedback {
    let feedback = session.feedback();
    assert!(
        matches!(feedback, Feedback::Say(message) if message.to_string() == expected),
        "expected announcement: {expected}"
    );
    feedback
}

// A pending frame may leave the previous confirmed state authoritative.
#[track_caller]
fn unchanged(session: &Session, previous: Feedback) {
    let feedback = session.feedback();
    assert!(feedback == Feedback::Pending || feedback == previous);
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn workspace_and_overview_numbers_follow_the_displayed_selection() {
    render_desktop(async |session| {
        let [_first, mut second] = columns(session).await;
        let focus = announced(session, "Display 1. Workspace 1. Window 2 focused.");
        let head = second.owner.output;
        let home = second.owner.placement.workspace;
        let tail = session
            .workspace_scene()
            .unwrap()
            .desktop()
            .list(head)
            .unwrap()[1];
        layout_shortcut(session, 109, 10);
        let proposed = wait(session, 0).await;
        assert_eq!(
            session.workspace_scene().unwrap().desktop().active(head),
            Some(tail)
        );
        assert_eq!(session.displayed_workspace(head).unwrap().0, home);
        unchanged(session, focus);
        assert!(session.fail(proposed));
        unchanged(session, focus);
        let retry = wait(session, 0).await;
        unchanged(session, focus);
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
        settle(session).await;
        second.focus(session, false);
        assert_eq!(session.displayed_workspace(head).unwrap().0, tail);
        announced(session, "Display 1. Workspace 2. No window focused.");

        let mut third = Tile::map(session, 135).await;
        let focus = announced(session, "Display 1. Workspace 2. Window 3 focused.");
        layout_shortcut(session, 24, 20);
        let opening = wait(session, 0).await;
        unchanged(session, focus);
        assert!(session.flip(opening, session.state.started.elapsed(), opening.frame));
        settle(session).await;
        let overview = announced(session, "Overview. Workspace 2 selected.");
        tap(session, 103, 30);
        let selection = wait(session, 0).await;
        assert!(session.fail(selection));
        let retry = wait(session, 0).await;
        assert_eq!(
            session.workspace_status(0).unwrap().overview_number,
            Some(2)
        );
        unchanged(session, overview);
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
        settle(session).await;
        assert_eq!(
            session.workspace_status(0).unwrap().overview_number,
            Some(1)
        );
        third.focus(session, true);
        announced(session, "Overview. Workspace 1 selected.");
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn overview_announces_only_confirmed_selections_even_without_jump_badges() {
    render_desktop(async |session| {
        let [_first, mut second] = columns(session).await;
        let head = second.owner.output;
        let tail = session
            .workspace_scene()
            .unwrap()
            .desktop()
            .list(head)
            .unwrap()[1];
        // This non-exclusive panel covers only the centered number, not
        // the card or its selection border. The numeric shortcut must stay off.
        let remove = super::super::layer::overlay(session, [428, 226], [32, 28]);
        settle(session).await;
        layout_shortcut(session, 24, 10);
        let opening = wait(session, 0).await;
        assert_eq!(pixel(session, 0, 442, 239), [0, 0, 255, 255]);
        assert!(session.flip(opening, session.state.started.elapsed(), opening.frame));
        settle(session).await;
        let status = session.workspace_status(0).unwrap();
        assert_eq!(status.mode, WorkspaceMode::Overview);
        assert_eq!(status.overview_number, None);
        let first = announced(session, "Overview. Workspace 1 selected.");
        tap(session, 3, 20);
        settle(session).await;
        assert_eq!(session.workspace_status(0).unwrap(), status);
        assert!(session.feedback() == first);

        tap(session, 108, 30);
        let proposed = wait(session, 0).await;
        unchanged(session, first);
        assert!(session.fail(proposed));
        unchanged(session, first);
        settle(session).await;
        assert_eq!(session.workspace_status(0).unwrap().overview_number, None);
        announced(session, "Overview. Workspace 2 selected.");
        second.focus(session, true);
        tap(session, 28, 40);
        settle(session).await;
        assert_eq!(session.displayed_workspace(head).unwrap().0, tail);
        second.focus(session, false);
        announced(session, "Display 1. Workspace 2. No window focused.");
        remove(session);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_late_switcher_row_cannot_announce_either_choice() {
    render_desktop(async |session| {
        let [mut first, mut second] = columns(session).await;
        let role = first.app.toplevel.as_ref().unwrap();
        role.set_app_id("private.application".into());
        role.set_title("Private document".into());
        first.root.commit();
        first.conn.flush().unwrap();
        settle(session).await;
        layout_shortcut(session, 109, 10);
        settle(session).await;
        let mut third = Tile::map(session, 135).await;
        let origin = announced(session, "Display 1. Workspace 2. Window 3 focused.");

        // The frozen order is third, second, first. Change rows after the
        // second window's preview has been submitted but before it flips.
        session.input(TestInput::Key(56, true, 20));
        tap(session, 15, 21);
        let stale = wait(session, 0).await;
        unchanged(session, origin);
        tap(session, 15, 23);
        assert!(session.flip(stale, session.state.started.elapsed(), stale.frame));
        unchanged(session, origin);
        let current = wait(session, 0).await;
        unchanged(session, origin);
        assert!(session.flip(current, session.state.started.elapsed(), current.frame));
        settle(session).await;
        let selection = announced(session, "Window switcher. Window 1, item 3 of 3.");
        third.focus(session, true);

        session.input(TestInput::Key(56, false, 25));
        let destination = wait(session, 0).await;
        gray(session, 90, 285, 73);
        unchanged(session, selection);
        assert!(session.fail(destination));
        let retry = wait(session, 0).await;
        first.focus(session, false);
        third.focus(session, true);
        unchanged(session, selection);
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
        settle(session).await;
        first.focus(session, true);
        second.focus(session, false);
        third.focus(session, false);
        announced(session, "Display 1. Workspace 1. Window 1 focused.");
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn help_requires_a_readable_flip_and_filtering_never_reannounces_it() {
    render_desktop(async |session| {
        let [_first, mut owner] = columns(session).await;
        let focus = announced(session, "Display 1. Workspace 1. Window 2 focused.");
        layout_shortcut(session, 59, 10);
        let failed = wait(session, 0).await;
        unchanged(session, focus);
        assert!(session.fail(failed));
        let retry = wait(session, 0).await;
        assert!(!session.flip(failed, session.state.started.elapsed(), failed.frame));
        unchanged(session, focus);
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
        settle(session).await;
        assert_eq!(
            session.workspace_status(0).unwrap().mode,
            WorkspaceMode::Help
        );
        let help = "Shortcut help. Type to filter. Escape closes.";
        let shown = announced(session, help);

        // Filter to no matches. A new private page receipt is not a new
        // announcement, even though the query and visible rows changed.
        for time in [20, 22, 24, 26] {
            tap(session, 44, time);
        }
        let filtered = wait(session, 0).await;
        unchanged(session, shown);
        assert!(session.flip(filtered, session.state.started.elapsed(), filtered.frame));
        settle(session).await;
        assert!(announced(session, help) == shown);

        tap(session, 1, 30);
        let closing = wait(session, 0).await;
        assert!(session.fail(closing));
        let clean = wait(session, 0).await;
        unchanged(session, shown);
        assert!(session.flip(clean, session.state.started.elapsed(), clean.frame));
        settle(session).await;
        owner.focus(session, true);
        assert!(session.feedback() == focus);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_clipped_help_flip_never_announces_the_dialog() {
    render_desktop(async |session| {
        session.input(TestInput::RemoveOutput(0));
        let mode = smithay::output::Mode {
            size: (128, 96).into(),
            refresh: 60_000,
        };
        let head = session
            .state
            .map_scanout(0, "software", "Small", mode, &Default::default())
            .unwrap();
        session.add_gpu_output(0, head).unwrap();
        session.install_keyboard(Profile::desktop().prepare().unwrap());
        unshaded(session);
        let mut owner = Tile::map(session, 135).await;
        let focus = session.feedback();
        assert!(matches!(focus, Feedback::Say(_)));
        layout_shortcut(session, 59, 10);
        let clipped = wait(session, 0).await;
        unchanged(session, focus);
        assert!(session.flip(clipped, session.state.started.elapsed(), clipped.frame));
        unchanged(session, focus);
        assert_eq!(
            session.workspace_status(0).unwrap().mode,
            WorkspaceMode::Idle
        );
        settle(session).await;
        owner.focus(session, true);
        assert!(session.feedback() == focus);
    });
}
