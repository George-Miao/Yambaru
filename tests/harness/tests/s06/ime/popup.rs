use std::time::Instant;

use yambaru::TestInput::{Motion, RemoveOutput};
use yambaru_core::control::{Target, Transfer};
use yambaru_core::layout::Mode;
use yambaru_core::{Placement, Subscription};
use yambaru_harness::ime::Popup;

use super::super::common::TIMEOUT;
use super::super::{BLUE, attach, head, pixel};
use super::{
    Client, Event, GREEN, Provider, RED, Server, ZwpTextInputV3, activated, commit_enable,
    deactivated, editor, enable, left, provider, run,
};

const TAG: [u8; 3] = [0xbf, 0x9b, 0xff];
const OTHER: [u8; 3] = [255, 255, 0];

fn paint(ime: &mut Provider, popup: &mut Popup) -> [u64; 2] {
    [
        ime.marker(popup, GREEN).unwrap(),
        ime.paint(popup, 64, 32, BLUE).unwrap(),
    ]
}

fn presented<const N: usize>(ime: &mut Provider, ids: [u64; N]) -> Vec<Event> {
    let deadline = Instant::now() + TIMEOUT;
    let mut events = ime.sync().unwrap().to_vec();
    while !ids.iter().all(|id| events.contains(&Event::Frame(*id))) {
        events.extend_from_slice(ime.dispatch_until(deadline).unwrap());
    }
    events.extend_from_slice(ime.sync().unwrap());
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, Event::Frame(_)))
            .count(),
        N,
        "{events:?}"
    );
    events
}

fn reveal(app: &mut Client, text: &ZwpTextInputV3, ime: &mut Provider, ids: [u64; 2]) {
    commit_enable(app, text);
    // Activation and the pending frame callbacks can arrive in one batch.
    // Collect the callbacks on the first dispatch; method events stay queued.
    presented(ime, ids);
    activated(ime);
}

fn membership(ime: &mut Provider, popup: &Popup, expected: &[Event]) {
    let events = ime.take_membership();
    assert_eq!(events.len(), 2 * expected.len(), "{events:?}");
    for surface in [popup.surface(), popup.marker().unwrap()] {
        let edges = events
            .iter()
            .filter_map(|(role, event)| (role == surface).then_some(event));
        assert!(
            edges.eq(expected),
            "{surface:?}: {events:?}, expected {expected:?}"
        );
    }
}

fn hidden(ime: &mut Provider) {
    let events = ime.sync().unwrap();
    assert!(
        !events.iter().any(|e| matches!(e, Event::Frame(_))),
        "hidden callback: {events:?}"
    );
    assert!(ime.take_rectangles().is_empty());
    assert!(ime.take_membership().is_empty());
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn sibling_roles_survive_independently() {
    run(
        "ime::popup::sibling_roles_survive_independently",
        |runtime, server| {
            server.input(Motion(275., 390., 1));
            let mut ime = provider(server);
            let (mut app, text) = editor(runtime, server, RED);
            let output = *app
                .client
                .outputs()
                .iter()
                .find(|(_, info)| info.scale == Some(1))
                .unwrap()
                .0;
            let list = ime.create_popup().unwrap();
            let preview = ime.create_popup().unwrap();
            let list_id = ime.paint(&list, 64, 32, BLUE).unwrap();
            let preview_id = ime.paint(&preview, 32, 16, GREEN).unwrap();
            attach(&mut app, 320, RED);
            hidden(&mut ime);
            reveal(&mut app, &text, &mut ime, [list_id, preview_id]);
            let enters = ime.take_membership();
            assert_eq!(enters.len(), 2, "{enters:?}");
            let rectangles = ime.take_rectangles();
            for (popup, y) in [(&list, -28), (&preview, -12)] {
                assert!(
                    enters.contains(&(popup.surface().clone(), Event::EnteredOutput(output))),
                    "{enters:?}"
                );
                assert!(
                    rectangles.contains(&(popup.surface().clone(), (0, y, 1, 12))),
                    "{rectangles:?}"
                );
            }
            server.call(|s| {
                assert_eq!(pixel(s, 0, 40, 40), GREEN);
                assert_eq!(pixel(s, 0, 40, 52), BLUE);
                assert_eq!(pixel(s, 0, 80, 83), BLUE);
                assert_eq!(pixel(s, 0, 80, 84), RED);
            });

            preview.destroy();
            let id = ime.paint(&list, 64, 32, BLUE).unwrap();
            presented(&mut ime, [id]);
            assert!(ime.take_membership().is_empty());
            assert_eq!(
                ime.take_rectangles(),
                [(list.surface().clone(), (0, -12, 1, 12))]
            );
            server.call(|s| {
                assert_eq!(pixel(s, 0, 40, 40), BLUE);
                assert_eq!(pixel(s, 0, 80, 83), RED);
            });

            let (_other, _input) = editor(runtime, server, OTHER);
            left(&mut app);
            deactivated(&mut ime);
            assert_eq!(
                ime.take_membership(),
                [(list.surface().clone(), Event::LeftOutput(output))]
            );
            ime.paint(&list, 64, 32, BLUE).unwrap();
            attach(&mut app, 320, RED);
            hidden(&mut ime);
            list.destroy();
            ime.sync().unwrap();
            server.call(|s| assert_eq!(pixel(s, 0, 40, 40), RED));
        },
    );
}

fn panel(server: &Server, color: [u8; 3]) {
    server.call(move |s| {
        assert_eq!(pixel(s, 0, 31, 36), RED);
        assert_eq!(pixel(s, 0, 32, 35), RED);
        assert_eq!(pixel(s, 0, 32, 36), color);
        assert_eq!(pixel(s, 0, 43, 47), GREEN);
        assert_eq!(pixel(s, 0, 95, 67), color);
        assert_eq!(pixel(s, 0, 96, 67), RED);
    });
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn candidate_tree_follows_only_the_controlling_projection() {
    run(
        "ime::popup::candidate_tree_follows_only_the_controlling_projection",
        |runtime, server| {
            // Keep the real software cursor away from the sampled caret.
            server.input(Motion(275., 390., 1));
            let mut ime = provider(server);
            let (mut app, text) = editor(runtime, server, RED);
            let (dock, other) = server.call(|s| head(s, 1));
            let window = server.call(|s| {
                s.workspace_scene()
                    .unwrap()
                    .desktop()
                    .windows()
                    .next()
                    .unwrap()
            });
            server.refresh(move |s| {
                s.workspace_layout(other, Mode::Master).unwrap();
                s.workspace_subscribe(other, "docs", Subscription::Saved)
                    .unwrap();
                s.workspace_share(window, "docs").unwrap();
            });
            let right = app.output();
            let left = *app
                .client
                .outputs()
                .iter()
                .find(|(_, info)| info.scale == Some(1))
                .unwrap()
                .0;
            assert_ne!(left, right);
            enable(&mut app, &text, &mut ime);
            let mut popup = ime.create_popup().unwrap();
            let ids = paint(&mut ime, &mut popup);
            let events = presented(&mut ime, ids);
            assert!(events.contains(&Event::PreferredScale(120)), "{events:?}");
            membership(&mut ime, &popup, &[Event::EnteredOutput(left)]);
            assert_eq!(
                ime.take_rectangles(),
                [(popup.surface().clone(), (0, -12, 1, 12))]
            );
            panel(server, BLUE);
            // A 320-wide preview in a 640-wide placement has a 160 logical
            // pixel bar. Neither the list nor its marker can appear here.
            server.call(|s| {
                assert_eq!(pixel(s, 1, 294, 60), RED);
                assert_eq!(pixel(s, 1, 306, 72), RED);
            });

            let target = Target {
                placement: Placement {
                    window,
                    workspace: other,
                },
                output: dock,
            };
            server.refresh(move |s| {
                assert_eq!(s.workspace_focus(target).unwrap(), Transfer::Applied)
            });
            app.expect(Event::PreferredScale(180));
            app.take("full dock configure", |e| {
                matches!(e, Event::Configure { width: 640, .. })
            });
            assert!(app.client.ack_configure());
            attach(&mut app, 640, RED);
            assert!(app.client.take_text().is_empty());
            let transferred = ime.sync().unwrap();
            assert!(
                transferred.contains(&Event::PreferredScale(180)),
                "{transferred:?}"
            );
            assert!(ime.take_method().is_empty());
            membership(
                &mut ime,
                &popup,
                &[Event::LeftOutput(left), Event::EnteredOutput(right)],
            );
            let ids = paint(&mut ime, &mut popup);
            presented(&mut ime, ids);
            membership(&mut ime, &popup, &[]);
            server.call(|s| {
                // The tag badge starts at this very row. Its border is
                // visible immediately left of, but not above, the list.
                assert_eq!(pixel(s, 1, 47, 54), TAG);
                assert_eq!(pixel(s, 1, 48, 53), RED);
                assert_eq!(pixel(s, 1, 48, 54), BLUE);
                assert_eq!(pixel(s, 1, 66, 72), GREEN);
                assert_eq!(pixel(s, 1, 143, 101), BLUE);
                assert_eq!(pixel(s, 1, 144, 101), RED);
                // The passively fitted editor has half scale and a 120px bar.
                assert_eq!(pixel(s, 0, 19, 140), RED);
                assert_eq!(pixel(s, 0, 22, 144), RED);
            });

            // A pending caret cannot move the list. Commit near the lower right
            // to force both a flip above the line and a horizontal fit.
            text.set_cursor_rectangle(632, 464, 1, 12);
            app.sync();
            let ids = paint(&mut ime, &mut popup);
            presented(&mut ime, ids);
            assert!(ime.take_rectangles().is_empty());
            server.call(|s| assert_eq!(pixel(s, 1, 66, 72), GREEN));
            text.commit();
            app.sync();
            let ids = paint(&mut ime, &mut popup);
            presented(&mut ime, ids);
            assert_eq!(
                ime.take_rectangles(),
                [(popup.surface().clone(), (56, 32, 1, 12))]
            );
            server.call(|s| {
                assert_eq!(pixel(s, 1, 48, 54), TAG);
                assert_eq!(pixel(s, 1, 143, 101), RED);
                assert_eq!(pixel(s, 1, 864, 648), BLUE);
                assert_eq!(pixel(s, 1, 882, 666), GREEN);
                assert_eq!(pixel(s, 1, 959, 695), BLUE);
                assert_eq!(pixel(s, 1, 959, 696), RED);
            });
            membership(&mut ime, &popup, &[]);
            server.call(|s| {
                s.input(RemoveOutput(1));
                s.input(RemoveOutput(0));
            });
            app.expect(Event::KeyboardFocus(false));
            super::left(&mut app);
            ime.sync().unwrap();
            membership(&mut ime, &popup, &[Event::LeftOutput(right)]);
            paint(&mut ime, &mut popup);
            hidden(&mut ime);
            popup.destroy();
            ime.sync().unwrap();
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn hidden_frames_require_a_live_editor() {
    run(
        "ime::popup::hidden_frames_require_a_live_editor",
        |runtime, server| {
            // Keep the real software cursor away from the sampled caret.
            server.input(Motion(275., 390., 1));
            let mut ime = provider(server);
            let (mut app, text) = editor(runtime, server, RED);
            let output = *app
                .client
                .outputs()
                .iter()
                .find(|(_, info)| info.scale == Some(1))
                .unwrap()
                .0;
            let mut popup = ime.create_popup().unwrap();
            let ids = paint(&mut ime, &mut popup);
            hidden(&mut ime);
            attach(&mut app, 320, RED);
            hidden(&mut ime);
            reveal(&mut app, &text, &mut ime, ids);
            panel(server, BLUE);
            membership(&mut ime, &popup, &[Event::EnteredOutput(output)]);
            assert_eq!(
                ime.take_rectangles(),
                [(popup.surface().clone(), (0, -12, 1, 12))]
            );
            text.disable();
            text.commit();
            app.sync();
            deactivated(&mut ime);
            attach(&mut app, 320, RED);
            server.call(|s| assert_eq!(pixel(s, 0, 43, 47), RED));
            ime.sync().unwrap();
            membership(&mut ime, &popup, &[Event::LeftOutput(output)]);
            let ids = paint(&mut ime, &mut popup);
            attach(&mut app, 320, RED);
            hidden(&mut ime);
            reveal(&mut app, &text, &mut ime, ids);
            panel(server, BLUE);
            membership(&mut ime, &popup, &[Event::EnteredOutput(output)]);
            assert_eq!(
                ime.take_rectangles(),
                [(popup.surface().clone(), (0, -12, 1, 12))]
            );
            let (_other, _input) = editor(runtime, server, OTHER);
            left(&mut app);
            deactivated(&mut ime);
            membership(&mut ime, &popup, &[Event::LeftOutput(output)]);
            // Focus changes at the presentation introducing the second
            // editor. Inspect the first frame submitted after that change.
            attach(&mut app, 320, RED);
            server.call(|s| {
                assert_eq!(pixel(s, 0, 43, 47), RED);
                assert_eq!(pixel(s, 0, 363, 47), OTHER);
            });
            paint(&mut ime, &mut popup);
            hidden(&mut ime);
            popup.destroy();
            ime.sync().unwrap();
        },
    );
}
