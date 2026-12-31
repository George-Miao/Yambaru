use yambaru_core::control::Transfer;

use super::{State, columns, run, settle, wait};
use crate::keyboard::Action;
use crate::{OverviewCorners, TestInput, WorkspaceGroups};

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_peer_scanout_cannot_confirm_the_group_owners_keyboard() {
    use wayland_client::protocol::wl_keyboard::KeyState::{Pressed, Released};

    run(2, State::enable_desktop, async |s| {
        let [mut first, mut other] = columns(s).await;
        let outputs = [0, 1].map(|head| s.workspace_output(head).unwrap());
        let homes = outputs.map(|id| s.workspace_scene().unwrap().desktop().active(id).unwrap());
        s.workspace_move_home(other.owner.placement.window, homes[1])
            .unwrap();
        settle(s).await;
        assert_eq!(s.workspace_focus(first.owner).unwrap(), Transfer::Applied);
        settle(s).await;
        first.focus(s, true);
        other.focus(s, false);
        let mut groups = WorkspaceGroups::default();
        for name in ["Yambaru-0", "Yambaru-1"] {
            groups.try_insert(name.into(), "work".into()).unwrap();
        }
        s.install_workspace_groups(groups);
        let tails = outputs.map(|id| s.workspace_scene().unwrap().desktop().list(id).unwrap()[1]);
        let shown = |s: &crate::Session| outputs.map(|id| s.displayed_workspace(id).unwrap().0);
        s.state.shortcut(Action::NextWorkspace, None);
        let left = wait(s, 0).await;
        let right = wait(s, 1).await;
        assert_eq!(shown(s), homes);
        assert!(s.flip(left, s.state.started.elapsed(), left.frame));
        assert_eq!(shown(s), [tails[0], homes[1]]);
        first.focus(s, false);
        assert_eq!(s.workspace_keyboard(), Some((outputs[0], None)));
        assert!(s.fail(right));
        let retry = wait(s, 1).await;
        assert_eq!(shown(s), [tails[0], homes[1]]);
        // With the keyboard head explicitly cleared, pointer fallback
        // must not dispatch from the unpresented workspace under it.
        s.input(TestInput::Motion(160., 240., 3));
        s.input(TestInput::Button(0x110, true, 4));
        s.input(TestInput::Button(0x110, false, 5));
        assert!(s.workspace_keyboard().is_none());
        let mut corners = OverviewCorners::default();
        corners
            .try_insert("Yambaru-1".into(), &["top-left".into()])
            .unwrap();
        s.install_overview_corners(corners);
        s.input(TestInput::Motion(641., 1., 6));
        assert!(s.state.corner_deadline().is_none());
        s.state.shortcut(Action::PreviousWorkspace, None);
        assert_eq!(
            outputs.map(|id| s.workspace_scene().unwrap().desktop().active(id).unwrap()),
            tails
        );
        assert!(s.flip(retry, s.state.started.elapsed(), retry.frame));
        settle(s).await;
        assert_eq!(shown(s), tails);
        assert!(s.workspace_keyboard().is_none());
        s.input(TestInput::Motion(800., 240., 7));
        s.input(TestInput::Motion(641., 1., 8));
        assert!(s.state.corner_deadline().is_some());
        s.input(TestInput::Motion(160., 240., 9));

        // Reverse the flip order on the way back. The peer displays its
        // client, but cannot restore the other head's keyboard too early.
        s.state.shortcut(Action::PreviousWorkspace, None);
        let left = wait(s, 0).await;
        let right = wait(s, 1).await;
        assert!(s.flip(right, s.state.started.elapsed(), right.frame));
        assert_eq!(shown(s), [tails[0], homes[1]]);
        assert!(s.fail(left));
        let retry = wait(s, 0).await;
        first.app.keys.clear();
        other.app.keys.clear();
        s.input(TestInput::Key(30, true, 20));
        s.input(TestInput::Key(30, false, 21));
        first.focus(s, false);
        other.focus(s, false);
        assert!(first.app.keys.is_empty() && other.app.keys.is_empty());
        assert_eq!(shown(s), [tails[0], homes[1]]);
        assert!(s.flip(retry, s.state.started.elapsed(), retry.frame));
        settle(s).await;
        assert_eq!(shown(s), homes);
        s.input(TestInput::Key(30, true, 22));
        s.input(TestInput::Key(30, false, 23));
        first.focus(s, true);
        other.focus(s, false);
        assert_eq!(first.app.keys, [(30, Pressed), (30, Released)]);
        assert!(other.app.keys.is_empty());

        // Present the source first on return to populated pages. A
        // failed peer may neither block typing nor take a mouse click.
        s.state.shortcut(Action::NextWorkspace, None);
        settle(s).await;
        first.focus(s, false);
        s.state.shortcut(Action::PreviousWorkspace, None);
        let left = wait(s, 0).await;
        let right = wait(s, 1).await;
        assert!(s.flip(left, s.state.started.elapsed(), left.frame));
        assert!(s.fail(right));
        let retry = wait(s, 1).await;
        assert_eq!(shown(s), [homes[0], tails[1]]);
        first.focus(s, true);
        let edges = first.app.focus_edges;
        first.app.keys.clear();
        s.input(TestInput::Motion(800., 240., 30));
        s.input(TestInput::Button(0x110, true, 31));
        s.input(TestInput::Button(0x110, false, 32));
        s.input(TestInput::Key(30, true, 33));
        s.input(TestInput::Key(30, false, 34));
        first.focus(s, true);
        other.focus(s, false);
        assert_eq!(first.app.keys, [(30, Pressed), (30, Released)]);
        assert_eq!(first.app.focus_edges, edges);
        assert!(s.flip(retry, s.state.started.elapsed(), retry.frame));
        settle(s).await;
        assert_eq!(shown(s), homes);
        s.input(TestInput::Button(0x110, true, 40));
        s.input(TestInput::Button(0x110, false, 41));
        settle(s).await;
        other.focus(s, true);
        first.focus(s, false);
    });
}
