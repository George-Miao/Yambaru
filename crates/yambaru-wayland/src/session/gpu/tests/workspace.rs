use std::time::Duration;

use compio::runtime::Runtime;
use compio::time::{sleep_until, timeout, timeout_at};
use smithay::backend::input::{Axis, AxisSource};
use smithay::input::pointer::AxisFrame;
use wayland_server::ListeningSocket;
use yambaru_core::layout::Mode;
use yambaru_render::Renderer;

use super::{Session, TestInput, attach, wait};
use crate::native::Event;
use crate::session::State;
use crate::{GraphicsConfig, SceneProfile, Timing, WindowConfig, WorkspaceMode};

pub(super) fn render(heads: usize, test: impl AsyncFnOnce(&mut Session)) {
    run(heads, State::enable_render_workspaces, test);
}

pub(super) fn render_desktop(test: impl AsyncFnOnce(&mut Session)) {
    run(1, State::enable_desktop, test);
}

fn run(
    heads: usize,
    enable: fn(&mut State) -> std::io::Result<()>,
    test: impl AsyncFnOnce(&mut Session),
) {
    let icd = std::env::var("VK_DRIVER_FILES").unwrap();
    assert!(icd.contains("lvp_icd") && !icd.contains(':'));
    Runtime::new().unwrap().block_on(async {
        timeout(Duration::from_secs(5), async {
            let dir = tempfile::tempdir().unwrap();
            let socket = ListeningSocket::bind_absolute(dir.path().join("scheduler")).unwrap();
            let mut session = Session::create(socket, "seat0", || {}).unwrap();
            let renderer = Renderer::new(None).unwrap();
            assert!(renderer.device_name().contains("llvmpipe"));
            session.enable_gpu(renderer, None).unwrap();
            enable(&mut session.state).unwrap();
            for id in 0..heads {
                session.add_render_workspace(id).unwrap();
            }
            session.workspace_time(Duration::ZERO).unwrap();
            test(&mut session).await;
            session.drain().await.unwrap();
        })
        .await
        .unwrap();
    });
}

fn exercise(test: impl AsyncFnOnce(&mut Session)) {
    render(2, async |session| {
        session
            .configure_scene(
                GraphicsConfig::default(),
                Some(WindowConfig {
                    background: Default::default(),
                    profile: SceneProfile {
                        timing: Timing::new(0, 200, 200, 0, 0).unwrap(),
                        style: Default::default(),
                    },
                    hook: None,
                }),
            )
            .unwrap();
        let file = tempfile::tempfile().unwrap();
        file.set_len(16384).unwrap();
        let _left = attach(session, &file);
        settle(session).await;
        session.workspace_open_on(1).unwrap();
        let _right = attach(session, &file);
        settle(session).await;
        test(session).await;
    });
}

pub(super) async fn settle(session: &mut Session) {
    loop {
        session.dispatch().unwrap();
        if let Some(target) = (0..2).find_map(|head| session.pending_target(head)) {
            assert!(session.flip(target, session.state.started.elapsed(), target.frame));
        } else if session.reset_metrics() {
            return;
        } else if let Some(at) = session.deadline() {
            if let Ok(result) = timeout_at(at, session.ready()).await {
                result.unwrap();
            }
        } else {
            session.ready().await.unwrap();
        }
    }
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn unanswered_resize_gates_only_the_affected_head() {
    exercise(async |session| {
        let view = |s: &Session, head| {
            let output = s.workspace_output(head).unwrap();
            s.workspace_scene().unwrap().views(output).next().unwrap()
        };
        let left = view(session, 0);
        let right = view(session, 1);
        let fit = |s: &Session| {
            s.workspace_surface(left.target.placement.window)
                .unwrap()
                .displayed(left.target.output)
                .unwrap()
                .fit()
        };
        let original = fit(session);
        let mut slot = left.slot;
        slot.origin.x = if slot.origin.x == 0 { 160 } else { 0 };
        session
            .workspace_float(left.target.placement, Some(slot))
            .unwrap();
        settle(session).await;
        assert_eq!(session.workspace_scene_active(0), Some(true));
        assert_eq!(fit(session), original);
        // Both heads are eligible for a new display frame. Hold the second
        // real XDG configure unanswered, with the first motion already due.
        let next = session
            .gpu
            .as_ref()
            .unwrap()
            .heads
            .iter()
            .map(|h| h.next)
            .max()
            .unwrap();
        sleep_until(next).await;
        session.workspace_time(Duration::from_millis(100)).unwrap();
        session
            .workspace_layout(right.target.placement.workspace, Mode::Master)
            .unwrap();
        session.dispatch().unwrap();
        let cap = session
            .state
            .workspace_barrier_for(1)
            .expect("unanswered resize");
        assert!(session.state.head(0).queued.workspace.is_some());
        assert!(session.state.head(1).queued.workspace.is_none());
        assert_eq!(session.gpu.as_ref().unwrap().heads[1].deadline(), Some(cap));
        assert_eq!(fit(session), original);
        let target = wait(session, 0).await;
        assert!(session.flip(target, session.state.started.elapsed(), target.frame));
        assert_ne!(fit(session), original);
        settle(session).await;
        assert!(session.reset_metrics());
        assert_eq!(session.deadline(), None);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn passive_receipts_follow_only_visible_or_authority_changes() {
    exercise(async |session| {
        session.input(TestInput::Motion(170., 120., 1));
        session.input(TestInput::Key(125, true, 2));
        session.input(TestInput::Key(24, true, 3));
        settle(session).await;
        assert_eq!(
            session.workspace_status(0).unwrap().mode,
            WorkspaceMode::Overview
        );
        // First remove the old cursor from the overview. A subsequent motion
        // wholly within the other head must not admit a new overview image.
        session.input(TestInput::Motion(750., 120., 4));
        settle(session).await;
        let overview = session.last_flip(0).unwrap().0;
        let other = session.last_flip(1).unwrap().0;
        session.input(TestInput::Motion(850., 120., 5));
        settle(session).await;
        assert_eq!(session.last_flip(0).unwrap().0, overview);
        assert_ne!(session.last_flip(1).unwrap().0, other);

        // A genuine selection change dirties the passive card stack without
        // conferring keyboard or hit authority on the thumbnail.
        session.workspace_input(Event::Axis {
            device: 5,
            frame: AxisFrame::new(6)
                .source(AxisSource::Finger)
                .value(Axis::Vertical, 48.),
        });
        let changed = wait(session, 0).await;
        assert_eq!(session.last_flip(0).unwrap().0, overview);
        assert!(session.flip(changed, session.state.started.elapsed(), changed.frame));
        assert_ne!(changed, overview);
        assert_eq!(
            session.workspace_status(0).unwrap().mode,
            WorkspaceMode::Overview
        );
    });
}
