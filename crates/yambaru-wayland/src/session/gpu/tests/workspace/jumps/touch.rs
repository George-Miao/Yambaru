use super::super::{State, columns, run};
use super::{
    Session, TestInput, Tile, WorkspaceMode, gray, layout_shortcut, render_desktop, settle, tap,
    wait,
};
use crate::keyboard::Action;
use crate::native::Touch;

async fn split(session: &mut Session) -> [Tile; 2] {
    let tiles = columns(session).await;
    session.set_touch_capability(true);
    layout_shortcut(session, 48, 10);
    settle(session).await;
    tiles
}

fn send(session: &mut Session, phase: Touch) {
    for event in [phase, Touch::Frame] {
        session.workspace_touch(1, Some("Yambaru-0"), event);
    }
}

fn down(session: &mut Session, x: u32, y: u32, time: u32) {
    send(
        session,
        Touch::Down {
            slot: 0,
            position: (f64::from(x) / 640., f64::from(y) / 480.),
            time,
        },
    );
}

fn motion(session: &mut Session, x: u32, y: u32, time: u32) {
    send(
        session,
        Touch::Motion {
            slot: 0,
            position: (f64::from(x) / 640., f64::from(y) / 480.),
            time,
        },
    );
}

fn up(session: &mut Session, time: u32) {
    send(session, Touch::Up { slot: 0, time });
}

// The selected card fits the two equal halves into x = 224..416. Drop
// the right client on the left edge of its sibling, not above or below it.
fn reorder(session: &mut Session, time: u32) {
    down(session, 368, 240, time);
    motion(session, 248, 240, time + 1);
    up(session, time + 2);
}

fn card(session: &Session, left: u8, right: u8) {
    gray(session, 272, 240, left);
    gray(session, 368, 240, right);
}

async fn confirm(session: &mut Session, left: u8, right: u8) {
    assert_eq!(
        session.workspace_status(0).unwrap().mode,
        WorkspaceMode::Overview
    );
    tap(session, 28, 100);
    let destination = wait(session, 0).await;
    gray(session, 160, 240, left);
    gray(session, 480, 240, right);
    assert!(session.flip(
        destination,
        session.state.started.elapsed(),
        destination.frame
    ));
    settle(session).await;
    assert_eq!(
        session.workspace_status(0).unwrap().mode,
        WorkspaceMode::Idle
    );
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn overview_touch_cannot_use_a_pending_or_rejected_first_card() {
    render_desktop(async |session| {
        let _tiles = split(session).await;
        layout_shortcut(session, 24, 20);
        let opening = wait(session, 0).await;
        card(session, 73, 185);
        down(session, 272, 240, 30);
        up(session, 31);
        reorder(session, 32);
        assert!(session.fail(opening));
        down(session, 272, 240, 40);
        up(session, 41);
        reorder(session, 42);
        let retry = wait(session, 0).await;
        card(session, 73, 185);

        // Presenting the retry cannot acquire an already held contact.
        down(session, 368, 240, 50);
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
        settle(session).await;
        motion(session, 248, 240, 51);
        up(session, 52);
        settle(session).await;
        confirm(session, 73, 185).await;
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_presented_pan_retires_an_overview_tap_or_drop_even_after_panning_back() {
    render_desktop(async |session| {
        let _tiles = split(session).await;
        session.input(TestInput::Motion(320., 240., 14));
        session.state.shortcut(Action::ZoomIn, None);
        layout_shortcut(session, 24, 20);
        let opening = wait(session, 0).await;
        // At 2x these are the same source and destination as in reorder().
        gray(session, 416, 240, 185);
        gray(session, 176, 240, 73);
        assert!(session.flip(opening, session.state.started.elapsed(), opening.frame));
        settle(session).await;

        down(session, 416, 240, 30);
        session.input(TestInput::Motion(560., 240., 31));
        let panned = wait(session, 0).await;
        // The right tile moved to the old drop point, leaving the
        // stationary fingertip outside the card.
        gray(session, 176, 240, 185);
        assert!(session.flip(panned, session.state.started.elapsed(), panned.frame));
        up(session, 32);
        settle(session).await;
        assert_eq!(
            session.workspace_status(0).unwrap().mode,
            WorkspaceMode::Overview
        );

        session.input(TestInput::Motion(320., 240., 33));
        settle(session).await;
        down(session, 416, 240, 34);
        motion(session, 176, 240, 35);
        session.input(TestInput::Motion(560., 240., 36));
        settle(session).await;
        session.input(TestInput::Motion(320., 240., 37));
        settle(session).await;
        up(session, 38);
        session.state.shortcut(Action::ResetZoom, None);
        settle(session).await;
        confirm(session, 73, 185).await;
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_rejected_zoom_and_a_peers_zoom_preserve_the_held_overview_drop() {
    run(2, State::enable_desktop, async |session| {
        let _tiles = split(session).await;
        layout_shortcut(session, 24, 20);
        settle(session).await;
        down(session, 368, 240, 30);
        motion(session, 248, 240, 31);
        session.state.shortcut(Action::ZoomIn, None);
        let rejected = wait(session, 0).await;
        assert!(session.fail(rejected));
        session.input(TestInput::Motion(800., 240., 32));
        settle(session).await;

        up(session, 33);
        let changed = wait(session, 0).await;
        card(session, 185, 73);
        assert!(session.flip(changed, session.state.started.elapsed(), changed.frame));
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn overview_touch_reorder_needs_a_fresh_card_before_confirmation() {
    render_desktop(async |session| {
        let _tiles = split(session).await;
        layout_shortcut(session, 24, 20);
        let opening = wait(session, 0).await;
        card(session, 73, 185);
        assert!(session.flip(opening, session.state.started.elapsed(), opening.frame));
        settle(session).await;
        reorder(session, 30);
        tap(session, 28, 33);
        let changed = wait(session, 0).await;
        card(session, 185, 73);
        down(session, 272, 240, 40);
        up(session, 41);
        assert!(session.fail(changed));
        tap(session, 28, 42);
        let retry = wait(session, 0).await;
        card(session, 185, 73);

        // This finger still went down on the old arrangement. Its release
        // must not close the newly presented, reordered overview.
        down(session, 272, 240, 50);
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
        settle(session).await;
        up(session, 51);
        settle(session).await;
        confirm(session, 185, 73).await;
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn overview_touch_drop_cannot_follow_an_unmapped_tile_to_its_replacement() {
    render_desktop(async |session| {
        let [mut left, _top] = split(session).await;
        let _bottom = Tile::map(session, 220).await;
        layout_shortcut(session, 24, 20);
        let opening = wait(session, 0).await;
        gray(session, 368, 276, 220);
        gray(session, 296, 216, 73);
        assert!(session.flip(opening, session.state.started.elapsed(), opening.frame));
        settle(session).await;
        down(session, 368, 276, 30);
        motion(session, 296, 216, 31);
        left.root.attach(None, 0, 0);
        left.root.commit();
        left.focus(session, false);
        let expanded = wait(session, 0).await;
        gray(session, 296, 216, 185);
        assert!(session.flip(expanded, session.state.started.elapsed(), expanded.frame));
        settle(session).await;
        up(session, 32);
        settle(session).await;
        assert_eq!(
            session.workspace_status(0).unwrap().mode,
            WorkspaceMode::Overview
        );
        tap(session, 28, 40);
        let destination = wait(session, 0).await;
        gray(session, 320, 120, 185);
        gray(session, 320, 360, 220);
        assert!(session.flip(
            destination,
            session.state.started.elapsed(),
            destination.frame
        ));
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn readback_loss_retires_the_held_card_even_when_its_replacement_looks_identical() {
    render_desktop(async |session| {
        let _tiles = split(session).await;
        layout_shortcut(session, 24, 20);
        settle(session).await;
        down(session, 368, 240, 30);
        session.input(TestInput::Motion(500., 410., 31));
        let queued = wait(session, 0).await;
        let gpu = session.gpu.as_mut().unwrap();
        assert!(gpu.discarded(&mut session.state, 0, queued.frame));
        gpu.retarget(&mut session.state, 0, Some(yambaru_color::Target::SDR));
        settle(session).await;
        up(session, 32);
        settle(session).await;
        confirm(session, 73, 185).await;
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn unmapping_a_composed_thumbnail_retires_the_unsent_image() {
    render_desktop(async |session| {
        let [mut left, _right] = split(session).await;
        layout_shortcut(session, 24, 20);
        // Compose without polling the fence. There must be no opportunity
        // to hand these pixels to KMS after the sampled surface disappears.
        let clock = session.state.effect_clock();
        let gpu = session.gpu.as_mut().unwrap();
        gpu.revision += 1;
        let head = &mut gpu.heads[0];
        let now = head.next.max(std::time::Instant::now());
        head.schedule(gpu.epoch, gpu.revision, now).unwrap();
        let (unsent, deadline) = head.queue.due(now).unwrap();
        head.compose(
            &mut session.state,
            unsent,
            deadline,
            &gpu.cursor,
            clock,
            Default::default(),
        )
        .unwrap();
        assert_eq!(session.state.head(0).queued.rendering, Some(unsent));
        left.root.attach(None, 0, 0);
        left.root.commit();
        left.focus(session, false);
        let next = wait(session, 0).await;
        assert_ne!(next, unsent);
        gray(session, 272, 240, 185);
        assert!(session.flip(next, session.state.started.elapsed(), next.frame));
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_visible_float_with_empty_input_does_not_expose_a_hidden_drop_edge() {
    use yambaru_core::geometry::{Point, Rect, Size};

    use super::super::{Client, sync};

    render_desktop(async |session| {
        let _tiles = split(session).await;
        let float = Tile::map(session, 220).await;
        let mut client = Client::default();
        let mut queue = float.conn.new_event_queue();
        let qh = queue.handle();
        float.conn.display().get_registry(&qh, ());
        sync(session, &float.conn, &mut queue, &mut client);
        let empty = client.compositor.as_ref().unwrap().create_region(&qh, ());
        float.root.set_input_region(Some(&empty));
        float.root.commit();
        sync(session, &float.conn, &mut queue, &mut client);
        let bounds = Rect {
            origin: Point { x: 16, y: 176 },
            size: Size::new(128, 128).unwrap(),
        };
        session
            .workspace_float(float.owner.placement, Some(bounds))
            .unwrap();
        settle(session).await;
        layout_shortcut(session, 24, 20);
        let open = wait(session, 0).await;
        card(session, 73, 185);
        gray(session, 248, 240, 220);
        assert!(session.flip(open, session.state.started.elapsed(), open.frame));
        settle(session).await;
        reorder(session, 30);
        settle(session).await;
        // Withdraw the float *after* admission. The old pixels still cover
        // the left edge on this flip, even though the live tree no longer
        // includes it. The pruned image cannot accept gestures or Enter.
        session.input(TestInput::Motion(510., 410., 35));
        let stale = wait(session, 0).await;
        gray(session, 248, 240, 220);
        float.root.attach(None, 0, 0);
        float.root.commit();
        sync(session, &float.conn, &mut queue, &mut client);
        assert!(session.flip(stale, session.state.started.elapsed(), stale.frame));
        reorder(session, 40);
        tap(session, 28, 44);
        let clean = wait(session, 0).await;
        card(session, 73, 185);
        gray(session, 248, 240, 73);
        assert!(session.flip(clean, session.state.started.elapsed(), clean.frame));
        settle(session).await;
        confirm(session, 73, 185).await;
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn withdrawing_an_invisible_split_leaf_renews_the_identical_inactive_card() {
    render_desktop(async |session| {
        let _tiles = split(session).await;
        let mut hidden = Tile::map(session, 220).await;
        hidden.app.toplevel.as_ref().unwrap().set_minimized();
        hidden.conn.flush().unwrap();
        settle(session).await;
        layout_shortcut(session, 109, 20);
        settle(session).await;
        let _current = Tile::map(session, 135).await;
        layout_shortcut(session, 24, 25);
        let opening = wait(session, 0).await;
        gray(session, 272, 80, 73);
        gray(session, 368, 80, 185);
        assert!(session.flip(opening, session.state.started.elapsed(), opening.frame));
        settle(session).await;
        // The window was already hidden. Only the tree revision changes.
        hidden.app.toplevel.take().unwrap().destroy();
        hidden.conn.flush().unwrap();
        settle(session).await;
        down(session, 368, 80, 30);
        motion(session, 248, 80, 31);
        up(session, 32);
        let reordered = wait(session, 0).await;
        gray(session, 272, 80, 185);
        gray(session, 368, 80, 73);
        gray(session, 272, 240, 135);
        assert!(session.flip(reordered, session.state.started.elapsed(), reordered.frame));
        assert_eq!(
            session.workspace_status(0).unwrap().mode,
            WorkspaceMode::Overview
        );
    });
}
