use std::io::Write;

use wayland_client::protocol::wl_keyboard::KeyState::{Pressed, Released};

use super::{State, Tile, columns, gray, run, settle, wait};
use crate::TestInput;
use crate::keyboard::{Action, Request};
use crate::session::tests::attach_peer;

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_terminal_and_its_viewer_each_wait_for_their_own_slot_to_flip() {
    run(2, State::enable_desktop, async |s| {
        let [mut neighbor, mut terminal] = columns(s).await;
        terminal
            .app
            .toplevel
            .as_ref()
            .unwrap()
            .set_app_id("test.terminal".into());
        terminal.root.commit();
        terminal.conn.flush().unwrap();
        settle(s).await;
        terminal.focus(s, true);
        let parent = terminal.owner.placement.window;
        let slot = |s: &crate::Session, id| {
            let control = s.workspace_scene().unwrap().control();
            control.view(control.owner(id).unwrap()).unwrap().slot
        };
        let original = slot(s, parent);
        let adjacent = slot(s, neighbor.owner.placement.window);
        let keys = |s: &mut crate::Session, time| {
            s.input(TestInput::Key(30, true, time));
            s.input(TestInput::Key(30, false, time + 1));
        };
        terminal.app.keys.clear();
        s.state.shortcut(
            Action::ReplaceTerminal {
                app_id: "test.terminal".into(),
                command: ["viewer".to_owned()].into(),
            },
            None,
        );
        let Some(Request::ReplaceTerminal { window, .. }) = s.take_desktop_request() else {
            panic!("terminal should launch a viewer")
        };
        assert_eq!(parent, window);
        let (peer, _program) = s.open_terminal_child(window).unwrap().unwrap();
        let mut image = tempfile::tempfile().unwrap();
        image.write_all(&[221; 16384]).unwrap();
        let (conn, queue, app, root) = attach_peer(s, &image, peer);
        app.seat.as_ref().unwrap().get_keyboard(&queue.handle(), ());
        conn.flush().unwrap();
        let initial = wait(s, 0).await;
        let scene = s.workspace_scene().unwrap();
        let child = scene
            .desktop()
            .windows()
            .find(|&id| scene.desktop().terminal_for(id) == Some(parent))
            .unwrap();
        let owner = scene.control().owner(child).unwrap();
        let mut viewer = Tile {
            conn,
            queue,
            app,
            root,
            owner,
        };
        assert_ne!(child, parent);
        assert_eq!(slot(s, child), original);
        assert_eq!(slot(s, neighbor.owner.placement.window), adjacent);
        gray(s, 480, 240, 221);
        assert!(s.fail(initial));
        let retry = wait(s, 0).await;
        keys(s, 5);
        terminal.focus(s, true);
        viewer.focus(s, false);
        assert!(terminal.app.keys.is_empty() && viewer.app.keys.is_empty());
        assert!(s.flip(retry, s.state.started.elapsed(), retry.frame));
        settle(s).await;
        keys(s, 7);
        terminal.focus(s, false);
        viewer.focus(s, true);
        assert_eq!(viewer.app.keys, [(30, Pressed), (30, Released)]);

        // A new output ID may resume this pair, not an outstanding flip.
        s.input(TestInput::RemoveOutput(0));
        settle(s).await;
        viewer.focus(s, false);
        let fresh = s.workspace_replug(0).unwrap();
        assert_ne!(fresh, owner.output);
        let restored = wait(s, 0).await;
        viewer.focus(s, false);
        gray(s, 480, 240, 221);
        assert!(s.flip(restored, s.state.started.elapsed(), restored.frame));
        settle(s).await;
        viewer.focus(s, true);
        assert_eq!(slot(s, child), original);
        assert_eq!(
            s.workspace_scene().unwrap().desktop().terminal_for(child),
            Some(parent)
        );

        // Closing a focused viewer should not momentarily focus its
        // neighbor while the original terminal is still hidden on screen.
        neighbor.app.keys.clear();
        let edges = neighbor.app.focus_edges;
        viewer.root.attach(None, 0, 0);
        viewer.root.commit();
        viewer.focus(s, false);
        let back = wait(s, 0).await;
        assert!(s.fail(back));
        let retry = wait(s, 0).await;
        gray(s, 480, 240, 185);
        keys(s, 11);
        terminal.focus(s, false);
        neighbor.focus(s, false);
        assert!(terminal.app.keys.is_empty() && neighbor.app.keys.is_empty());
        assert!(s.flip(retry, s.state.started.elapsed(), retry.frame));
        settle(s).await;
        assert_eq!(slot(s, parent), original);
        assert_eq!(slot(s, neighbor.owner.placement.window), adjacent);
        keys(s, 13);
        terminal.focus(s, true);
        neighbor.focus(s, false);
        assert_eq!(terminal.app.keys, [(30, Pressed), (30, Released)]);
        assert_eq!(neighbor.app.focus_edges, edges);
    });
}
