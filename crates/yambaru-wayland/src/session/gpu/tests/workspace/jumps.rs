use wayland_client::protocol::wl_keyboard::{Event, KeyState, WlKeyboard};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum};

use super::{
    Profile, Session, TestInput, Tile, WorkspaceMode, gray, layout_shortcut, pixel, render_desktop,
    settle, unshaded, wait,
};

mod touch;

async fn pages(session: &mut Session) -> [Tile; 3] {
    session.install_keyboard(Profile::desktop().prepare().unwrap());
    unshaded(session);
    session.input(TestInput::Motion(540., 410., 1));
    let first = Tile::map(session, 73).await;
    layout_shortcut(session, 109, 10);
    settle(session).await;
    let second = Tile::map(session, 135).await;
    layout_shortcut(session, 109, 20);
    settle(session).await;
    let third = Tile::map(session, 185).await;
    session
        .workspace_activate(first.owner.placement.workspace)
        .unwrap();
    settle(session).await;
    assert_eq!(
        session.workspace_keyboard(),
        Some((first.owner.output, Some(first.owner)))
    );
    [first, second, third]
}

pub(super) fn tap(session: &mut Session, code: u32, time: u32) {
    session.input(TestInput::Key(code, true, time));
    session.input(TestInput::Key(code, false, time + 1));
}

// A held jump may leak through the pressed array of a keyboard enter even
// when neither the original press nor its late release is forwarded.
#[derive(Default)]
pub(super) struct Keys(Vec<(u32, KeyState)>);

impl Dispatch<WlKeyboard, ()> for Keys {
    fn event(
        keys: &mut Self,
        _: &WlKeyboard,
        event: Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            Event::Enter { keys, .. } => assert!(keys.is_empty(), "held keys on enter: {keys:?}"),
            Event::Key {
                key,
                state: WEnum::Value(state),
                ..
            } => keys.0.push((key, state)),
            _ => {}
        }
    }
}

pub(super) fn listen(tile: &Tile) -> EventQueue<Keys> {
    let queue = tile.conn.new_event_queue();
    tile.app
        .seat
        .as_ref()
        .unwrap()
        .get_keyboard(&queue.handle(), ());
    queue
}

pub(super) fn events(queue: &mut EventQueue<Keys>) -> Vec<(u32, KeyState)> {
    let mut keys = Keys::default();
    queue.dispatch_pending(&mut keys).unwrap();
    keys.0
}

// Check the frame and dark backing independently of the ink. Compare only
// the central glyph, never counting the accent edge as a visible digit.
fn badge(session: &Session, y: u32) -> [u8; 18] {
    let [_, edge, _, _] = pixel(session, 0, 428, y);
    let [b, g, r, _] = pixel(session, 0, 434, y);
    assert!(
        b.max(g).max(r) < 100 && edge > g + 32,
        "chip at {y}: {edge} vs {b}, {g}, {r}"
    );
    let mut mask = [0; 18];
    for (row, bits) in mask.iter_mut().enumerate() {
        for col in 0..8 {
            let [b, g, r, _] = pixel(session, 0, 440 + col, y - 9 + row as u32);
            if b.min(g).min(r) > 180 {
                *bits |= 1 << col;
            }
        }
    }
    assert!(
        mask.iter().filter(|&&bits| bits != 0).count() >= 5,
        "missing digit at {y}: {mask:?}"
    );
    mask
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn overview_jump_waits_for_both_card_and_destination_receipts() {
    use KeyState::{Pressed, Released};

    render_desktop(async |session| {
        let [mut first, mut second, _third] = pages(session).await;
        let mut old = listen(&first);
        let mut new = listen(&second);
        first.focus(session, true);
        second.focus(session, false);
        let edges = (first.app.focus_edges, second.app.focus_edges);
        let origin = session.workspace_status(0).unwrap();
        layout_shortcut(session, 24, 200);
        let opening = wait(session, 0).await;
        tap(session, 3, 210);
        assert!(session.fail(opening));
        tap(session, 3, 212);
        let retry = wait(session, 0).await;
        assert_eq!(session.workspace_status(0).unwrap(), origin);
        assert_ne!(badge(session, 240), badge(session, 400));
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
        settle(session).await;
        let overview = session.workspace_status(0).unwrap();
        assert_eq!(overview.mode, WorkspaceMode::Overview);

        // Jump directly to the lower card. A new press on the old label
        // must not redirect the switch while the overview is disappearing.
        session.input(TestInput::Key(3, true, 220));
        let closing = wait(session, 0).await;
        gray(session, 160, 240, 135);
        tap(session, 2, 222);
        assert!(session.fail(closing));
        tap(session, 4, 224);
        let retry = wait(session, 0).await;
        gray(session, 160, 240, 135);
        assert_eq!(session.workspace_status(0).unwrap(), overview);
        first.focus(session, true);
        second.focus(session, false);
        assert_eq!((first.app.focus_edges, second.app.focus_edges), edges);
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
        settle(session).await;
        session.input(TestInput::Key(3, true, 230));
        session.input(TestInput::Key(3, false, 231));
        first.focus(session, false);
        second.focus(session, true);
        assert_eq!(
            session.workspace_keyboard(),
            Some((second.owner.output, Some(second.owner)))
        );
        assert_eq!(events(&mut old), [(125, Pressed), (125, Released)]);
        assert!(events(&mut new).is_empty());
        tap(session, 3, 232);
        second.focus(session, true);
        assert_eq!(events(&mut new), [(3, Pressed), (3, Released)]);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn overview_jump_cannot_use_a_rejected_selection() {
    render_desktop(async |session| {
        let [mut first, _second, mut third] = pages(session).await;
        let mut old = listen(&first);
        first.focus(session, true);
        layout_shortcut(session, 24, 200);
        let opening = wait(session, 0).await;
        let one = badge(session, 240);
        let two = badge(session, 400);
        assert_ne!(one, two);
        assert!(session.flip(opening, session.state.started.elapsed(), opening.frame));
        settle(session).await;
        let shown = session.workspace_status(0).unwrap();
        assert_eq!(shown.mode, WorkspaceMode::Overview);
        tap(session, 4, 210);
        tap(session, 108, 212);
        let selection = wait(session, 0).await;
        // Three exists on the proposed frame alone. Enter would confirm
        // two, which has not yet been presented as the selected card.
        tap(session, 4, 214);
        tap(session, 28, 216);
        assert!(session.fail(selection));
        tap(session, 28, 218);
        tap(session, 4, 220);
        let retry = wait(session, 0).await;
        assert_eq!(badge(session, 80), one);
        assert_eq!(badge(session, 240), two);
        let three = badge(session, 400);
        assert!(three != one && three != two);
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
        settle(session).await;
        assert_eq!(shown.overview_number, Some(1));
        let selected = session.workspace_status(0).unwrap();
        assert_eq!(
            selected,
            crate::WorkspaceStatus {
                overview_number: Some(2),
                ..shown
            }
        );
        first.focus(session, true);
        third.focus(session, false);
        assert_eq!(
            events(&mut old),
            [(125, KeyState::Pressed), (125, KeyState::Released)]
        );

        tap(session, 4, 222);
        let destination = wait(session, 0).await;
        gray(session, 160, 240, 185);
        assert_eq!(session.workspace_status(0).unwrap(), selected);
        assert!(session.flip(
            destination,
            session.state.started.elapsed(),
            destination.frame
        ));
        settle(session).await;
        first.focus(session, false);
        third.focus(session, true);
        assert_eq!(
            session.workspace_keyboard(),
            Some((third.owner.output, Some(third.owner)))
        );
    });
}
