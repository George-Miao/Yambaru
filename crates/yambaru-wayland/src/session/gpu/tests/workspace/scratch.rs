use wayland_client::protocol::wl_keyboard::KeyState::{Pressed, Released};

use super::{State, Tile, columns, run, settle, wait};
use crate::TestInput;
use crate::keyboard::Action;

#[test]
#[ignore = "requires isolated Lavapipe"]
fn refusal_to_present_either_page_never_grants_the_new_keyboard() {
    run(2, State::enable_desktop, async |s| {
        let [mut other, mut home] = columns(s).await;
        let output = s.workspace_output(0).unwrap();
        let shown = |s: &crate::Session| s.displayed_workspace(output).unwrap().0;
        let original = shown(s);
        s.state.shortcut(Action::ToggleScratchWorkspace, None);
        let open = wait(s, 0).await;
        assert!(s.fail(open));
        assert_eq!(shown(s), original);
        home.focus(s, true);
        let first = wait(s, 0).await;
        assert!(s.flip(first, s.state.started.elapsed(), first.frame));
        settle(s).await;
        let scratch = shown(s);
        assert_ne!(scratch, original);
        home.focus(s, false);
        let mut app = Tile::map(s, 185).await;
        app.focus(s, true);
        assert_eq!(app.owner.placement.workspace, scratch);
        for (i, next) in [original, scratch].into_iter().enumerate() {
            let before = shown(s);
            let (old, new) = if next == original {
                (&mut app, &mut home)
            } else {
                (&mut home, &mut app)
            };
            old.app.keys.clear();
            new.app.keys.clear();
            s.state.shortcut(Action::ToggleScratchWorkspace, None);
            let frame = wait(s, 0).await;
            assert!(s.fail(frame));
            let retry = wait(s, 0).await;
            assert_eq!(shown(s), before);
            let time = 10 * i as u32 + 3;
            s.input(TestInput::Key(30, true, time));
            s.input(TestInput::Key(30, false, time + 1));
            old.focus(s, true);
            new.focus(s, false);
            assert!(old.app.keys.is_empty() && new.app.keys.is_empty());
            assert!(s.flip(retry, s.state.started.elapsed(), retry.frame));
            settle(s).await;
            assert_eq!(shown(s), next);
            s.input(TestInput::Key(30, true, time + 2));
            s.input(TestInput::Key(30, false, time + 3));
            new.focus(s, true);
            old.focus(s, false);
            assert_eq!(new.app.keys, [(30, Pressed), (30, Released)]);
            assert!(old.app.keys.is_empty());
            other.focus(s, false);
        }

        // Lose the departing surface while the compositor still holds
        // the return frame. Keep the actual connection and keyboard live.
        s.state.shortcut(Action::ToggleScratchWorkspace, None);
        let back = wait(s, 0).await;
        home.app.keys.clear();
        app.root.attach(None, 0, 0);
        app.root.commit();
        app.focus(s, false);
        s.input(TestInput::Key(31, true, 27));
        s.input(TestInput::Key(31, false, 28));
        home.focus(s, false);
        assert!(home.app.keys.is_empty());
        assert!(s.flip(back, s.state.started.elapsed(), back.frame));
        home.focus(s, true);
        s.input(TestInput::Key(31, true, 29));
        s.input(TestInput::Key(31, false, 30));
        home.focus(s, true);
        assert_eq!(home.app.keys, [(31, Pressed), (31, Released)]);
        assert_eq!(shown(s), original);
        assert!(
            !s.workspace_scene()
                .unwrap()
                .desktop()
                .list(output)
                .unwrap()
                .contains(&scratch)
        );
    });
}
