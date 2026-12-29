use std::path::Path;

use yambaru::TestInput::{Button, Key, Motion};
use yambaru_core::layout::Mode;
use yambaru_harness::ClientEvent as Event;

use super::{
    BTN_LEFT, Client, GREEN, GUIDE, RED, RIGHT, Server, client_click, head, hover, no_shell_edges,
    pixel, press, reset, run, window,
};

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn top_drop_and_constrained_divider() {
    run("drag::split::top_drop_and_constrained_divider", split);
}

fn split(runtime: &Path, server: &Server) {
    let mut target = window(runtime, server, 0, "Target", RED);
    let mut source = window(runtime, server, 0, "Source", GREEN);
    source.expect(Event::KeyboardFocus(true));
    server.refresh(|s| s.workspace_layout(head(s, 0).1, Mode::Split).unwrap());
    server.call(|s| {
        assert_eq!(pixel(s, 0, 319, 160), RED);
        assert_eq!(pixel(s, 0, 320, 160), GREEN);
    });
    reset(&mut target);
    reset(&mut source);

    // Grab low so the ghost ends at y=104. The guide fills only the top
    // half of the accepted left tile, not half of the future full-width pair.
    press(server, BTN_LEFT, 480., 440., 1);
    hover(server, 160., 64., 5);
    server.call(|s| {
        assert_eq!(pixel(s, 0, 120, 160), GUIDE);
        assert_eq!(pixel(s, 0, 319, 160), GUIDE);
        assert_eq!(pixel(s, 0, 320, 160), GREEN);
        assert_eq!(pixel(s, 0, 120, 239), GUIDE);
        assert_eq!(pixel(s, 0, 120, 240), RED);
    });
    server.input(Button(BTN_LEFT, false, 6));
    present(&mut source, &mut target, 240);
    boundary(server, 240);
    server.input(Motion(120., 160., 7));
    client_click(server, &mut source, 8);
    no_shell_edges(&mut target);

    // The lower sibling needs 180 pixels even though the upper tile owns
    // the grip. Neither a preview nor its cancellation may resize a client.
    target.client.shell().1.set_min_size(0, 180);
    target.client.surface().commit();
    reset(&mut target);
    reset(&mut source);
    preview(server, 10);
    server.refresh(|s| s.input(Key(1, true, 15)));
    server.input(Key(1, false, 16));
    server.input(Button(RIGHT, false, 17));
    boundary(server, 240);
    for app in [&mut source, &mut target] {
        no_shell_edges(app);
        assert!(
            !app.pending
                .iter()
                .any(|e| matches!(e, Event::Configure { .. })),
            "{} received a speculative configure: {:?}",
            app.name,
            app.pending
        );
    }

    preview(server, 20);
    server.input(Button(RIGHT, false, 25));
    present(&mut source, &mut target, 300);
    boundary(server, 300);
    server.input(Motion(120., 270., 26));
    client_click(server, &mut source, 27);
    no_shell_edges(&mut target);
}

fn preview(server: &Server, time: u32) {
    press(server, RIGHT, 420., 238., time);
    hover(server, 420., 358., time + 4);
    server.call(|s| {
        assert_eq!(pixel(s, 0, 120, 298), GUIDE);
        assert_eq!(pixel(s, 0, 120, 300), RED);
    });
}

fn present(top: &mut Client, bottom: &mut Client, height: i32) {
    // Submit both buffers before waiting for the joint presentation.
    let frames = [(top, GREEN, height), (bottom, RED, 480 - height)].map(|(app, color, h)| {
        app.configure(640, h);
        assert!(app.client.ack_configure());
        let id = app.client.commit_acked(640, h, color).unwrap();
        (app, id)
    });
    for (app, id) in frames {
        app.expect(Event::Frame(id));
    }
}

fn boundary(server: &Server, y: usize) {
    server.call(move |s| {
        for x in [120, 520] {
            assert_eq!(pixel(s, 0, x, y - 1), GREEN);
            assert_eq!(pixel(s, 0, x, y), RED);
        }
    });
}
