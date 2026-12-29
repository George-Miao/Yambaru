use wayland_client::protocol::wl_keyboard::KeyState::{Pressed, Released};
use yambaru_color::Kind;

use super::super::cast;
use super::jumps::{events, listen, tap};
use super::{Session, WorkspaceMode, columns, gray, layout_shortcut, render_desktop, settle, wait};
use crate::session::cast::tests::Portal;

// Both tiles are darker than the lettering. Ignore the outer sharing
// indicator and the cursor in the lower right when counting visible ink.
fn ink(session: &Session) -> usize {
    let (_, image) = session.resolved(0, Kind::Sdr).unwrap();
    let (pixels, _) = image.as_chunks::<4>();
    let (rows, _) = pixels.as_chunks::<640>();
    rows[12..468]
        .iter()
        .flat_map(|row| &row[12..520])
        .filter(|p| p[0].min(p[1]).min(p[2]) > 200)
        .count()
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn filtering_help_changes_scanout_but_not_screencast_or_export() {
    render_desktop(async |session| {
        let _tiles = columns(session).await;
        let mut portal = Portal::new(session);
        portal.start(session, 0, true);
        portal.capture(session);
        let indicator = wait(session, 0).await;
        let clean = ink(session);
        assert!(session.flip(indicator, session.state.started.elapsed(), indicator.frame));
        cast::receive(session, &mut portal).await;
        let public = cast::capture(session).await;
        let mut stream = vec![0; public.len()];
        portal.read_pixels(&mut stream);
        assert!(stream == public);
        assert!(portal.pixel(160, 240)[0] < portal.pixel(480, 240)[0]);

        layout_shortcut(session, 59, 10);
        let mut rows = 0;
        for filtered in [false, true] {
            if filtered {
                // No default binding or mode contains "zzzz".
                for time in [20, 22, 24, 26] {
                    tap(session, 44, time);
                }
            }
            let frame = wait(session, 0).await;
            let visible = ink(session);
            assert!(visible > clean, "missing help lettering");
            if filtered {
                assert!(
                    visible + 100 < rows,
                    "rows still visible: {visible} vs {rows}"
                );
            } else {
                rows = visible;
            }
            let stamp = session.state.started.elapsed();
            assert!(session.flip(frame, stamp, frame.frame));
            assert_eq!(
                session.workspace_status(0).unwrap().mode,
                WorkspaceMode::Help
            );
            portal.capture(session);
            cast::receive(session, &mut portal).await;
            assert_eq!(portal.presented(), Some(stamp));
            portal.read_pixels(&mut stream);
            assert!(stream == public);
            assert!(cast::capture(session).await == public);
        }

        tap(session, 1, 30);
        let closing = wait(session, 0).await;
        assert_eq!(ink(session), clean);
        gray(session, 160, 240, 73);
        gray(session, 480, 240, 185);
        assert!(session.flip(closing, session.state.started.elapsed(), closing.frame));
        assert_ne!(
            session.workspace_status(0).unwrap().mode,
            WorkspaceMode::Help
        );
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn rejected_and_stale_help_flips_cannot_publish_mode_or_release_typing() {
    render_desktop(async |session| {
        let [_first, mut owner] = columns(session).await;
        let mut keys = listen(&owner);
        owner.focus(session, true);
        let origin = session.workspace_status(0).unwrap().mode;
        layout_shortcut(session, 59, 10);
        let rejected = wait(session, 0).await;
        assert!(session.fail(rejected));
        let opening = wait(session, 0).await;
        assert!(!session.flip(rejected, session.state.started.elapsed(), rejected.frame));
        assert_eq!(session.workspace_status(0).unwrap().mode, origin);
        assert!(session.flip(opening, session.state.started.elapsed(), opening.frame));
        assert_eq!(
            session.workspace_status(0).unwrap().mode,
            WorkspaceMode::Help
        );
        tap(session, 30, 20);
        settle(session).await;
        tap(session, 1, 22);
        let closing = wait(session, 0).await;
        assert!(session.fail(closing));
        let retry = wait(session, 0).await;
        assert!(!session.flip(closing, session.state.started.elapsed(), closing.frame));
        assert_eq!(
            session.workspace_status(0).unwrap().mode,
            WorkspaceMode::Help
        );
        tap(session, 31, 24);
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
        settle(session).await;
        assert_eq!(session.workspace_status(0).unwrap().mode, origin);
        tap(session, 32, 26);
        owner.focus(session, true);
        assert_eq!(
            events(&mut keys),
            [
                (125, Pressed),
                (125, Released),
                (32, Pressed),
                (32, Released)
            ]
        );
    });
}
