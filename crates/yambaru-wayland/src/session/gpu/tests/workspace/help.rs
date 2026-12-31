use wayland_client::protocol::wl_keyboard::KeyState::{Pressed, Released};
use yambaru_color::Kind;

use super::super::cast;
use super::jumps::{events, listen, tap};
use super::{
    Profile, Session, State, TestInput, Tile, WorkspaceMode, columns, columns_with, gray,
    layout_shortcut, render_desktop, run, settle, unshaded, wait,
};
use crate::keyboard::{Action, Binding, Key, Modifiers, Trigger};
use crate::session::cast::tests::Portal;

fn modes() -> Profile {
    let command = |code, action, label: &str| Binding {
        key: Key::Code(code),
        modifiers: Modifiers::default(),
        action,
        trigger: Trigger::Press,
        cooldown_ms: 0,
        label: Some(label.into()),
    };
    let mut profile = Profile::desktop();
    let mut prefix = command(32, Action::EnterMode("Arrange".into()), "Arrange windows");
    prefix.modifiers.logo = true;
    profile.bindings.as_mut().unwrap().push(prefix);
    profile.modes.insert(
        "Arrange".into(),
        vec![
            command(
                34,
                Action::TogglePresentation,
                "Private presentation controls",
            ),
            command(
                50,
                Action::EnterMode("More".into()),
                "More private commands",
            ),
        ],
    );
    profile.modes.insert(
        "More".into(),
        vec![command(34, Action::TogglePresentation, "Present")],
    );
    profile
}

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

async fn private_pages(session: &mut Session, prefix: u32, keys: &[u32], mode: WorkspaceMode) {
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

    layout_shortcut(session, prefix, 10);
    let mut rows = 0;
    for changed in [false, true] {
        if changed {
            for (i, &code) in keys.iter().enumerate() {
                tap(session, code, 20 + 2 * i as u32);
            }
        }
        let frame = wait(session, 0).await;
        let visible = ink(session);
        assert!(visible > clean, "missing dialog lettering");
        if changed {
            assert!(
                visible + 100 < rows,
                "rows still visible: {visible} vs {rows}"
            );
        } else {
            rows = visible;
        }
        let stamp = session.state.started.elapsed();
        assert!(session.flip(frame, stamp, frame.frame));
        assert_eq!(session.workspace_status(0).unwrap().mode, mode);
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
    assert_ne!(session.workspace_status(0).unwrap().mode, mode);
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn filtering_help_changes_scanout_but_not_screencast_or_export() {
    render_desktop(async |session| {
        let _tiles = columns(session).await;
        // No default binding or mode contains "zzzz".
        private_pages(session, 59, &[44; 4], WorkspaceMode::Help).await;
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn key_mode_pages_change_scanout_but_not_screencast_or_export() {
    render_desktop(async |session| {
        let _tiles = columns_with(session, modes()).await;
        private_pages(session, 32, &[50], WorkspaceMode::KeyMode).await;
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

#[test]
#[ignore = "requires isolated Lavapipe"]
fn key_mode_requires_open_and_clean_flips_on_the_keyboard_output() {
    run(2, State::enable_desktop, async |session| {
        session.install_keyboard(modes().prepare().unwrap());
        unshaded(session);
        settle(session).await;
        let right = session.workspace_output(1).unwrap();
        let workspace = session
            .workspace_scene()
            .unwrap()
            .desktop()
            .active(right)
            .unwrap();
        session.workspace_activate(workspace).unwrap();
        session.input(TestInput::Motion(1180., 410., 1));
        settle(session).await;
        let mut owner = Tile::map(session, 135).await;
        assert_eq!(owner.owner.output, right);
        let mut keys = listen(&owner);
        owner.focus(session, true);

        // Move the cursor to the other head. Its real flip cannot grant the
        // keyboard permission to use a list still queued on the right.
        session.input(TestInput::Motion(540., 410., 2));
        layout_shortcut(session, 32, 10);
        let left = wait(session, 0).await;
        assert!(session.flip(left, session.state.started.elapsed(), left.frame));
        assert_eq!(
            session.workspace_status(0).unwrap().mode,
            WorkspaceMode::Idle
        );
        let opening = wait(session, 1).await;
        tap(session, 34, 20);
        assert!(session.fail(opening));
        let retry = wait(session, 1).await;
        assert!(!session.flip(opening, session.state.started.elapsed(), opening.frame));
        assert_eq!(
            session.workspace_status(1).unwrap().mode,
            WorkspaceMode::Idle
        );
        tap(session, 34, 22);
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
        settle(session).await;
        assert!(!session.presenting());
        assert_eq!(
            session.workspace_status(1).unwrap().mode,
            WorkspaceMode::KeyMode
        );
        assert_eq!(
            session.workspace_status(0).unwrap().mode,
            WorkspaceMode::Idle
        );

        tap(session, 34, 24);
        let closing = wait(session, 1).await;
        assert!(!session.presenting());
        assert!(session.fail(closing));
        let retry = wait(session, 1).await;
        assert!(!session.flip(closing, session.state.started.elapsed(), closing.frame));
        tap(session, 34, 26);
        session.dispatch().unwrap();
        assert!(!session.presenting());
        assert_eq!(
            session.workspace_status(1).unwrap().mode,
            WorkspaceMode::KeyMode
        );
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
        assert_eq!(
            session.workspace_status(1).unwrap().mode,
            WorkspaceMode::Idle
        );
        assert!(!session.presenting());
        settle(session).await;
        assert!(session.presenting());
        tap(session, 31, 28);
        owner.focus(session, true);
        assert!(session.presenting());
        assert_eq!(
            events(&mut keys),
            [
                (125, Pressed),
                (125, Released),
                (31, Pressed),
                (31, Released)
            ]
        );
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn escape_revokes_a_key_mode_choice_during_a_failed_dismissal() {
    render_desktop(async |session| {
        let [_first, mut owner] = columns_with(session, modes()).await;
        let mut keys = listen(&owner);
        owner.focus(session, true);
        layout_shortcut(session, 32, 10);
        settle(session).await;
        assert_eq!(
            session.workspace_status(0).unwrap().mode,
            WorkspaceMode::KeyMode
        );

        // Both pages bind G. The first page's receipt cannot authorize the
        // second, even though the externally visible mode stays the same.
        tap(session, 50, 20);
        let nested = wait(session, 0).await;
        tap(session, 34, 22);
        assert!(session.flip(nested, session.state.started.elapsed(), nested.frame));
        settle(session).await;
        assert_eq!(
            session.workspace_status(0).unwrap().mode,
            WorkspaceMode::KeyMode
        );
        assert!(!session.presenting());

        tap(session, 34, 24);
        let closing = wait(session, 0).await;
        assert!(session.fail(closing));
        let retry = wait(session, 0).await;
        tap(session, 1, 26);
        assert!(!session.flip(closing, session.state.started.elapsed(), closing.frame));
        tap(session, 30, 28);
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
        settle(session).await;
        assert_eq!(
            session.workspace_status(0).unwrap().mode,
            WorkspaceMode::Idle
        );
        assert!(!session.presenting());
        tap(session, 31, 30);
        owner.focus(session, true);
        assert_eq!(
            events(&mut keys),
            [
                (125, Pressed),
                (125, Released),
                (31, Pressed),
                (31, Released)
            ]
        );
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_clipped_key_mode_cannot_publish_or_dispatch_a_command() {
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
        session.install_keyboard(modes().prepare().unwrap());
        unshaded(session);
        let mut owner = Tile::map(session, 135).await;
        let mut keys = listen(&owner);
        owner.focus(session, true);

        layout_shortcut(session, 32, 10);
        let clipped = wait(session, 0).await;
        assert!(session.flip(clipped, session.state.started.elapsed(), clipped.frame));
        assert_eq!(
            session.workspace_status(0).unwrap().mode,
            WorkspaceMode::Idle
        );
        tap(session, 34, 20);
        settle(session).await;
        assert!(!session.presenting());
        tap(session, 31, 22);
        owner.focus(session, true);
        assert_eq!(
            events(&mut keys),
            [
                (125, Pressed),
                (125, Released),
                (31, Pressed),
                (31, Released)
            ]
        );
    });
}
