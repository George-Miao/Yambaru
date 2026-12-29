use super::{
    ALT, Pressed, Released, TAB, TestInput, across_workspaces, entry, events, gray, listen,
    render_desktop, selected, settle, tap, wait,
};

enum Withdrawal {
    DestroyBeforeSolve,
    UnmapAfterSubmit,
}

fn withdraw(when: Withdrawal) {
    render_desktop(async |session| {
        let mut tiles = across_workspaces(session).await;
        let mut bystander = listen(&tiles[0]);
        let mut origin = listen(&tiles[2]);
        let edges = entry(session, &mut tiles);
        let owner = tiles[2].owner;

        session.input(TestInput::Key(ALT, true, 20));
        tap(session, TAB, 21);
        let hud = wait(session, 0).await;
        selected(session, 255);
        assert!(session.flip(hud, session.state.started.elapsed(), hud.frame));
        settle(session).await;
        assert_eq!(entry(session, &mut tiles), edges);

        session.input(TestInput::Key(ALT, false, 23));
        let target = &mut tiles[1];
        let queued = match when {
            Withdrawal::DestroyBeforeSolve => {
                target.app.toplevel.take().unwrap().destroy();
                None
            }
            Withdrawal::UnmapAfterSubmit => {
                let destination = wait(session, 0).await;
                gray(session, 90, 255, 73);
                gray(session, 480, 240, 185);
                target.root.attach(None, 0, 0);
                target.root.commit();
                Some(destination)
            }
        };
        // Round-trip on the withdrawing connection before letting any flip
        // land.
        target.focus(session, false);
        tap(session, 30, 24);
        if let Some(frame) = queued {
            assert!(session.flip(frame, session.state.started.elapsed(), frame.frame));
        }
        settle(session).await;

        assert_eq!(
            session.displayed_workspace(owner.output).unwrap().0,
            owner.placement.workspace
        );
        assert_eq!(
            session
                .workspace_scene()
                .unwrap()
                .desktop()
                .active(owner.output),
            Some(owner.placement.workspace)
        );
        tap(session, 31, 26);
        let restored = entry(session, &mut tiles);
        // A transient keyboard enter followed by a leave is also a leak.
        assert_eq!(restored[0], edges[0]);
        assert_eq!(restored[1], edges[1]);
        assert!(events(&mut bystander).is_empty());
        assert_eq!(
            events(&mut origin),
            [
                (ALT, Pressed),
                (ALT, Released),
                (31, Pressed),
                (31, Released)
            ]
        );
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn destroying_the_recent_selection_before_solve_restores_the_origin() {
    withdraw(Withdrawal::DestroyBeforeSolve);
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn unmapping_the_recent_selection_during_a_queued_switch_cannot_focus_its_neighbor() {
    withdraw(Withdrawal::UnmapAfterSubmit);
}
