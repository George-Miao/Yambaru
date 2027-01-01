use std::path::Path;

use super::{accept, advance, enable, motion};
use crate::scene::rect;
use crate::{BLUE, Client, Event, GREEN, Pages, Server, head, pixel, reset, run, window};

// Green covers the entering edge of the second page. Its remembered keyboard
// owner is the blue float covering only the lower half of that column.
fn stacked(runtime: &Path, server: &Server) -> (Pages, Client) {
    motion(server);
    let pages = Pages::new(runtime, server, 0);
    server.refresh(move |s| s.workspace_activate(pages.second).unwrap());
    let mut blue = window(runtime, server, 0, "Lower", BLUE);
    blue.expect(Event::KeyboardFocus(true));
    server.call(|s| {
        let owner = s.workspace_keyboard().unwrap().1.unwrap();
        s.workspace_float(owner.placement, Some(rect(0, 240, 320, 240)))
            .unwrap();
    });
    accept(&mut blue, 320, 240, BLUE);
    server.call(|s| {
        assert_eq!(pixel(s, 0, 120, 239), GREEN);
        assert_eq!(pixel(s, 0, 120, 240), BLUE);
    });
    (pages, blue)
}

fn enter_second(server: &Server, pages: &mut Pages, blue: &mut Client) {
    let (first, second) = (pages.first, pages.second);
    server.refresh(move |s| s.workspace_activate(first).unwrap());
    for client in [&mut pages.red, &mut pages.green, blue] {
        reset(client);
    }
    enable(server);
    server.refresh(move |s| s.workspace_activate(second).unwrap());
    advance(server, 40);
    server.call(|s| assert_eq!(pixel(s, 0, 120, 479), GREEN));
}

fn focus(client: &mut Client, expected: &[bool]) {
    client.sync();
    let events = client.pending.iter().filter_map(|event| match event {
        Event::KeyboardFocus(entered) => Some(*entered),
        _ => None,
    });
    assert!(
        events.eq(expected.iter().copied()),
        "{}: {:?}",
        client.name,
        client.pending
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn remembered_owner_waits_for_its_first_visible_frame() {
    run(
        "scene::transitions::focus::remembered_owner_waits_for_its_first_visible_frame",
        |runtime, server| {
            let (mut pages, mut blue) = stacked(runtime, server);
            enter_second(server, &mut pages, &mut blue);
            // The last seat resource is held until the replacement is
            // presented. The hidden owner must not receive new keystrokes.
            server.input(yambaru::TestInput::Key(30, true, 8));
            server.input(yambaru::TestInput::Key(30, false, 9));
            for client in [&mut pages.red, &mut pages.green, &mut blue] {
                focus(client, &[]);
                assert!(
                    !client
                        .pending
                        .iter()
                        .any(|event| matches!(event, Event::Key { .. }))
                );
            }

            advance(server, 60);
            server.call(|s| assert_eq!(pixel(s, 0, 120, 479), BLUE));
            focus(&mut blue, &[true]);
            advance(server, 200);
            focus(&mut blue, &[true]);
            focus(&mut pages.green, &[]);
            focus(&mut pages.red, &[false]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn retarget_reveals_the_cropped_owner_without_focusing_it() {
    run(
        "scene::transitions::focus::retarget_reveals_the_cropped_owner_without_focusing_it",
        |runtime, server| {
            let (mut pages, mut blue) = stacked(runtime, server);
            let third = server.call(|s| {
                *s.workspace_scene()
                    .unwrap()
                    .desktop()
                    .list(head(s, 0).0)
                    .unwrap()
                    .last()
                    .unwrap()
            });
            server.refresh(move |s| s.workspace_activate(third).unwrap());
            let yellow = [255, 255, 0];
            let mut last = window(runtime, server, 0, "Third", yellow);
            enter_second(server, &mut pages, &mut blue);
            reset(&mut last);
            server.refresh(move |s| s.workspace_activate(third).unwrap());
            advance(server, 100);
            server.call(move |s| {
                assert_eq!(pixel(s, 0, 120, 40), GREEN);
                assert_eq!(pixel(s, 0, 120, 240), BLUE);
                assert_eq!(pixel(s, 0, 120, 479), yellow);
            });
            focus(&mut blue, &[]);
            focus(&mut pages.green, &[]);
            focus(&mut last, &[true]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn centered_modal_takes_focus_when_its_own_pixels_arrive() {
    use yambaru_harness::Surface;

    run(
        "scene::transitions::focus::centered_modal_takes_focus_when_its_own_pixels_arrive",
        |runtime, server| {
            motion(server);
            let mut pages = Pages::new(runtime, server, 0);
            server.refresh(move |s| s.workspace_activate(pages.second).unwrap());
            let dialog = pages
                .green
                .client
                .show_dialog(None, true, (80, 80), BLUE)
                .unwrap();
            pages.green.expect(Event::Frame(dialog));
            pages.green.sync();
            assert_eq!(
                pages.green.client.keyboard_focus(),
                Some(Surface::Dialog(dialog))
            );
            server.refresh(move |s| s.workspace_activate(pages.first).unwrap());
            reset(&mut pages.green);
            enable(server);
            server.refresh(move |s| s.workspace_activate(pages.second).unwrap());
            advance(server, 40);
            server.call(|s| assert_eq!(pixel(s, 0, 160, 479), GREEN));
            pages.green.sync();
            assert_eq!(pages.green.client.keyboard_focus(), None);
            advance(server, 60);
            server.call(|s| assert_eq!(pixel(s, 0, 160, 460), BLUE));
            pages.green.sync();
            assert_eq!(
                pages.green.client.keyboard_focus(),
                Some(Surface::Dialog(dialog))
            );
        },
    );
}
