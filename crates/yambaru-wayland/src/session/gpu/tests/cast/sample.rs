use std::task::Poll;

use yambaru_color::Kind;

use super::{
    STAMP, Session, Target, TestInput, click, enter, screenshot, translucent, wait, workspace,
};
use crate::session::cast::Prompt;
use crate::{Feedback, GraphicsConfig, Picked};

async fn reference(session: &mut Session) -> [u8; 3] {
    let (receipt, image) = screenshot(session, 42).await;
    assert!(session.finish_screenshot(receipt));
    workspace::settle(session).await;
    let [b, g, r, _] = image.bgra.as_chunks::<4>().0[242 * 640 + 155];
    assert!(r > g && g > b);
    [r, g, b]
}

async fn preview(session: &mut Session, rgb: [u8; 3]) -> yambaru_render::Target {
    assert!(session.begin_color_pick());
    workspace::settle(session).await;
    click(session, 20);
    enter(session, 22);
    assert_eq!(session.poll_pick(), Poll::Pending);

    // The readback fence can finish either side of the waiting prompt's flip.
    // Hold the first frame that would actually disclose the value to the user.
    loop {
        let frame = wait(session, 0).await;
        let queued = &session.state.head(0).queued;
        let mark = queued.workspace.as_ref().unwrap().picker().unwrap();
        if mark.prompt == Prompt::ReadingColor {
            assert!(session.flip(frame, STAMP, frame.frame));
            continue;
        }
        assert_eq!(mark.prompt, Prompt::ShareColor(rgb));
        assert_eq!(session.feedback(), Feedback::Pending);
        assert_eq!(session.poll_pick(), Poll::Pending);
        assert!(session.take_screenshot().is_none());
        return frame;
    }
}

fn share(session: &mut Session, target: Target, rgb: [u8; 3]) {
    let (_, shown) = session.state.shown_picker().unwrap();
    assert_eq!(shown, Prompt::ShareColor(rgb));
    assert_eq!(session.poll_pick(), Poll::Pending);
    enter(session, 26);
    let picked = Picked::Color { target, rgb };
    assert_eq!(session.poll_pick(), Poll::Ready(Some(picked)));
    assert_eq!(session.poll_pick(), Poll::Ready(None));
    assert!(session.take_screenshot().is_none());
    assert!(session.take_export().is_none());
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn color_pick_needs_fresh_consent_after_a_rejected_preview() {
    translucent(async |session, target, _| {
        session.input(TestInput::Motion(155., 242., 1));
        workspace::settle(session).await;
        let rgb = reference(session).await;
        let rejected = preview(session, rgb).await;
        assert!(session.fail(rejected));
        enter(session, 24);
        assert_eq!(session.poll_pick(), Poll::Pending);
        workspace::settle(session).await;
        share(session, target, rgb);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn color_pick_revokes_a_shown_sample_when_the_underlay_briefly_becomes_private() {
    for (app, confirmed) in [("Reader", true), ("Private", false), ("Private", true)] {
        translucent(async |session, target, (conn, under)| {
            session
                .configure_graphics(GraphicsConfig {
                    private_apps: vec!["Private".into()],
                    ..Default::default()
                })
                .unwrap();
            session.input(TestInput::Motion(155., 242., 1));
            workspace::settle(session).await;
            let rgb = reference(session).await;
            let frame = preview(session, rgb).await;
            assert!(session.flip(frame, STAMP, frame.frame));
            let (_, shown) = session.state.shown_picker().unwrap();
            assert_eq!(shown, Prompt::ShareColor(rgb));
            if confirmed {
                enter(session, 26);
            }

            // Restore the public ID in the same dispatch, without a commit.
            under.set_app_id(app.into());
            under.set_app_id("Vault".into());
            conn.flush().unwrap();
            session.dispatch().unwrap();
            assert_eq!(session.state.focused_target(), Some(target));
            let expected = (app == "Reader").then_some(Picked::Color { target, rgb });
            assert_eq!(session.poll_pick(), Poll::Ready(expected));
            assert_eq!(session.poll_pick(), Poll::Ready(None));
        });
    }
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn color_pick_revokes_a_stale_preview_and_matches_masked_srgb_on_hdr() {
    translucent(async |session, target, _| {
        session.input(TestInput::Motion(155., 242., 1));
        workspace::settle(session).await;
        let public = reference(session).await;
        let stale = preview(session, public).await;
        // Only the backdrop becomes private. The same translucent window
        // remains under the pointer, but its old composite is no longer safe.
        session
            .configure_graphics(GraphicsConfig {
                private_apps: vec!["Vault".into()],
                ..Default::default()
            })
            .unwrap();
        assert!(session.flip(stale, STAMP, stale.frame));
        enter(session, 24);
        assert_eq!(session.poll_pick(), Poll::Ready(None));
        workspace::settle(session).await;
        let masked = reference(session).await;
        assert_ne!(masked, public);

        let pq = yambaru_color::Target::hdr10(203, 1000).unwrap();
        session.fixture_target(0, pq).unwrap();
        let shown = wait(session, 0).await;
        assert_eq!(session.resolved(0, Kind::Hdr10).unwrap().0, shown);
        assert!(session.flip(shown, STAMP, shown.frame));
        let consent = preview(session, masked).await;
        assert!(session.flip(consent, STAMP, consent.frame));
        share(session, target, masked);
    });
}
