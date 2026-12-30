use wayland_client::protocol::wl_keyboard::KeyState::{Pressed, Released};

use super::super::{export, layer};
use super::jumps::{events, listen, tap};
use super::{
    Session, TestInput, Tile, columns, gray, layout_shortcut, pixel, render_desktop, settle, wait,
};

mod withdraw;

const ALT: u32 = 56;
const TAB: u32 = 15;

// Both alternatives share a workspace. Returning to it is not enough to
// distinguish a selected window from the last owner of that workspace.
async fn across_workspaces(session: &mut Session) -> [Tile; 3] {
    let [first, second] = columns(session).await;
    layout_shortcut(session, 109, 10);
    settle(session).await;
    let third = Tile::map(session, 135).await;
    assert_ne!(
        third.owner.placement.workspace,
        second.owner.placement.workspace
    );
    [first, second, third]
}

fn entry(session: &mut Session, tiles: &mut [Tile; 3]) -> [usize; 3] {
    let [first, second, third] = tiles;
    first.focus(session, false);
    second.focus(session, false);
    third.focus(session, true);
    tiles.each_ref().map(|tile| tile.app.focus_edges)
}

// Sample the selected row's blue edge over a neutral client, away from text.
fn selected(session: &Session, y: u32) {
    let [b, g, r, a] = pixel(session, 0, 90, y);
    assert!(
        b > g && g > r && b > 220 && a == 255,
        "row at {y}: {b}, {g}, {r}, {a}"
    );
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_rejected_first_hud_blocks_typing_until_the_clean_scanout() {
    render_desktop(async |session| {
        let mut tiles = across_workspaces(session).await;
        let remove = layer::overlay(session, [0, 0], [40, 32]);
        session.input(TestInput::Motion(90., 255., 18));
        settle(session).await;
        let mut old = listen(&tiles[2]);
        let edges = entry(session, &mut tiles);
        session.input(TestInput::Key(ALT, true, 20));
        tap(session, TAB, 21);
        let hud = wait(session, 0).await;
        selected(session, 255);
        tap(session, 1, 23);
        session.input(TestInput::Key(ALT, false, 25));
        remove(session);
        assert!(!session.flip(hud, session.state.started.elapsed(), hud.frame));
        tap(session, 30, 26);
        settle(session).await;
        tap(session, 31, 28);
        assert_eq!(entry(session, &mut tiles), edges);
        assert_eq!(
            events(&mut old),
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
fn failed_hdr_readback_cannot_expose_typing_before_the_sdr_repaint() {
    render_desktop(async |session| {
        let mut tiles = across_workspaces(session).await;
        let mut old = listen(&tiles[2]);
        let edges = entry(session, &mut tiles);
        session
            .fixture_target(0, yambaru_color::Target::hdr10(203, 1000).unwrap())
            .unwrap();
        session.input(TestInput::Key(ALT, true, 20));
        tap(session, TAB, 21);
        let queued = wait(session, 0).await;
        tap(session, 1, 23);
        session.input(TestInput::Key(ALT, false, 25));
        let gpu = session.gpu.as_mut().unwrap();
        assert!(gpu.discarded(&mut session.state, 0, queued.frame));
        gpu.retarget(&mut session.state, 0, Some(yambaru_color::Target::SDR));
        tap(session, 30, 26);
        settle(session).await;
        tap(session, 31, 28);
        assert_eq!(entry(session, &mut tiles), edges);
        assert_eq!(
            events(&mut old),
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
fn locking_during_the_destination_flip_restores_the_source_workspace() {
    render_desktop(async |session| {
        let tiles = across_workspaces(session).await;
        let owner = tiles[2].owner;
        session.input(TestInput::Key(ALT, true, 20));
        tap(session, TAB, 21);
        settle(session).await;
        session.input(TestInput::Key(ALT, false, 23));
        let queued = wait(session, 0).await;
        assert_eq!(
            session
                .workspace_scene()
                .unwrap()
                .desktop()
                .active(owner.output),
            Some(tiles[1].owner.placement.workspace)
        );
        assert!(session.request_lock());
        assert!(!session.flip(queued, session.state.started.elapsed(), queued.frame));
        assert_eq!(
            session
                .workspace_scene()
                .unwrap()
                .desktop()
                .active(owner.output),
            Some(owner.placement.workspace)
        );
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_withdrawn_choice_never_enters_the_tile_under_a_summoned_scratchpad() {
    render_desktop(async |session| {
        let [mut first, mut second, mut under] = across_workspaces(session).await;
        let mut pad = Tile::map(session, 160).await;
        session.input(TestInput::Key(125, true, 20));
        session.input(TestInput::Key(42, true, 21));
        tap(session, 12, 22);
        session.input(TestInput::Key(42, false, 24));
        session.input(TestInput::Key(125, false, 25));
        settle(session).await;
        layout_shortcut(session, 12, 26);
        settle(session).await;
        pad.focus(session, true);
        under.focus(session, false);
        let edges = under.app.focus_edges;
        let origin = session
            .workspace_scene()
            .unwrap()
            .desktop()
            .summoned()
            .unwrap();
        session.input(TestInput::Key(ALT, true, 30));
        tap(session, TAB, 31);
        tap(session, TAB, 33);
        settle(session).await;
        session.input(TestInput::Key(ALT, false, 35));
        assert_eq!(
            session
                .workspace_scene()
                .unwrap()
                .desktop()
                .active(second.owner.output),
            Some(second.owner.placement.workspace)
        );
        second.app.toplevel.take().unwrap().destroy();
        second.focus(session, false);
        settle(session).await;
        assert_eq!(
            session.workspace_scene().unwrap().desktop().summoned(),
            Some(origin)
        );
        pad.focus(session, true);
        first.focus(session, false);
        under.focus(session, false);
        assert_eq!(under.app.focus_edges, edges);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_panel_grab_between_alt_release_and_destination_flip_cancels_the_switch() {
    render_desktop(async |session| {
        let mut tiles = across_workspaces(session).await;
        let remove = layer::overlay(session, [0, 0], [40, 32]);
        session.input(TestInput::Motion(15., 15., 18));
        settle(session).await;
        let edges = entry(session, &mut tiles);
        session.input(TestInput::Key(ALT, true, 20));
        tap(session, TAB, 21);
        let hud = wait(session, 0).await;
        selected(session, 255);
        assert!(session.flip(hud, session.state.started.elapsed(), hud.frame));
        session.input(TestInput::Key(ALT, false, 23));
        let destination = wait(session, 0).await;
        session.input(TestInput::Button(0x110, true, 24));
        assert!(session.state.captured());
        assert!(session.flip(
            destination,
            session.state.started.elapsed(),
            destination.frame
        ));
        assert_eq!(entry(session, &mut tiles), edges);
        session.input(TestInput::Button(0x110, false, 25));
        remove(session);
        settle(session).await;
        assert_eq!(entry(session, &mut tiles), edges);
        assert_eq!(
            session
                .displayed_workspace(tiles[2].owner.output)
                .unwrap()
                .0,
            tiles[2].owner.placement.workspace
        );
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn early_alt_release_waits_for_both_selection_and_destination_flips() {
    render_desktop(async |session| {
        let mut tiles = across_workspaces(session).await;
        let mut old = listen(&tiles[2]);
        let mut new = listen(&tiles[1]);
        let edges = entry(session, &mut tiles);
        let origin = session.workspace_status(0).unwrap();
        let [_, target, owner] = tiles.each_ref().map(|tile| tile.owner);
        let mut pending = |s: &mut Session| {
            assert_eq!(entry(s, &mut tiles), edges);
            assert_eq!(s.workspace_status(0).unwrap(), origin);
        };

        // Release Alt before even requesting a frame. Tab stays physically
        // down through the keyboard enter, including a duplicate press.
        session.input(TestInput::Key(ALT, true, 20));
        session.input(TestInput::Key(TAB, true, 21));
        session.input(TestInput::Key(ALT, false, 22));
        let opening = wait(session, 0).await;
        selected(session, 255);
        pending(session);
        assert_eq!(events(&mut old), [(ALT, Pressed), (ALT, Released)]);
        assert!(session.fail(opening));
        pending(session);
        let retry = wait(session, 0).await;
        selected(session, 255);
        assert_eq!(
            session
                .workspace_scene()
                .unwrap()
                .desktop()
                .active(owner.output),
            Some(owner.placement.workspace)
        );
        assert!(!session.flip(opening, session.state.started.elapsed(), opening.frame));
        pending(session);
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));

        let destination = wait(session, 0).await;
        gray(session, 90, 255, 73);
        gray(session, 480, 240, 185);
        pending(session);
        tap(session, 30, 24);
        assert!(session.fail(destination));
        pending(session);
        let retry = wait(session, 0).await;
        gray(session, 90, 255, 73);
        gray(session, 480, 240, 185);
        pending(session);
        assert!(session.flip(retry, session.state.started.elapsed(), retry.frame));
        settle(session).await;
        assert_eq!(
            session.workspace_keyboard(),
            Some((target.output, Some(target)))
        );
        session.input(TestInput::Key(TAB, true, 30));
        session.input(TestInput::Key(TAB, false, 31));
        let [first, second, third] = &mut tiles;
        first.focus(session, false);
        second.focus(session, true);
        third.focus(session, false);
        assert_eq!(first.app.focus_edges, edges[0]);
        assert!(events(&mut old).is_empty());
        assert!(events(&mut new).is_empty());
        tap(session, TAB, 32);
        second.focus(session, true);
        assert_eq!(events(&mut new), [(TAB, Pressed), (TAB, Released)]);
    });
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn a_queued_row_cannot_confirm_a_later_tab_press() {
    render_desktop(async |session| {
        let mut tiles = across_workspaces(session).await;
        let edges = entry(session, &mut tiles);
        let origin = session.workspace_status(0).unwrap();
        session.input(TestInput::Key(ALT, true, 20));
        tap(session, TAB, 21);
        let stale = wait(session, 0).await;
        selected(session, 255);
        tap(session, TAB, 23);
        session.input(TestInput::Key(ALT, false, 25));
        assert!(session.flip(stale, session.state.started.elapsed(), stale.frame));
        let current = wait(session, 0).await;
        selected(session, 285);
        assert_eq!(entry(session, &mut tiles), edges);
        assert_eq!(session.workspace_status(0).unwrap(), origin);
        assert!(session.flip(current, session.state.started.elapsed(), current.frame));
        let destination = wait(session, 0).await;
        gray(session, 90, 285, 73);
        assert_eq!(entry(session, &mut tiles), edges);
        assert!(session.flip(
            destination,
            session.state.started.elapsed(),
            destination.frame
        ));
        settle(session).await;
        let [first, second, third] = &mut tiles;
        first.focus(session, true);
        second.focus(session, false);
        third.focus(session, false);
        assert_eq!(second.app.focus_edges, edges[1]);
    });
}

async fn capture(session: &mut Session) -> Vec<u8> {
    session.fixture_export(0).unwrap();
    export::ready(session).await;
    session.take_export().unwrap().unwrap().bgra
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn presented_switcher_stays_out_of_export_and_gates_even_a_visible_neighbor() {
    render_desktop(async |session| {
        let [mut first, mut second] = columns(session).await;
        let before = capture(session).await;
        session.input(TestInput::Key(ALT, true, 10));
        tap(session, TAB, 11);
        let preview = wait(session, 0).await;
        selected(session, 270);
        assert!(session.flip(preview, session.state.started.elapsed(), preview.frame));
        settle(session).await;
        // Compare two capture resolves, not the differently toned scanout.
        assert!(capture(session).await == before);
        first.focus(session, false);
        second.focus(session, true);

        session.input(TestInput::Key(ALT, false, 13));
        let closing = wait(session, 0).await;
        gray(session, 90, 270, 73);
        first.focus(session, false);
        second.focus(session, true);
        assert!(session.flip(closing, session.state.started.elapsed(), closing.frame));
        settle(session).await;
        first.focus(session, true);
        second.focus(session, false);
    });
}
