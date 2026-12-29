use super::{
    A, Client, Event, GREEN, Key, Motion, PAGE_DOWN, PAGE_UP, SHIFT, SUPER, Server, Surface,
    desktop, editor, head, keys, pair, pixel, reset, tap,
};

const T: u32 = 20;

fn toggle(server: &Server, time: u32) {
    server.input(Key(SUPER, true, time));
    server.input(Key(SHIFT, true, time + 1));
    tap(server, T, time + 2);
    server.input(Key(SHIFT, false, time + 4));
    server.input(Key(SUPER, false, time + 5));
}

fn switch(server: &Server, app: &mut Client, key: u32, height: i32, time: u32) {
    server.input(Key(SUPER, true, time));
    tap(server, key, time + 1);
    // Activation and the new placement can configure the same size. Only
    // acknowledge the latest serial after the switch has been dispatched.
    app.sync();
    let serial = app.client.pending_configure().expect("placement configure");
    app.expect(Event::Configure {
        serial,
        width: 320,
        height,
    });
    assert!(!app.client.maximized());
    assert!(!app.client.fullscreen_configured());
    assert!(app.client.ack_configure());
    let frame = app.client.commit_acked(320, height, GREEN).unwrap();
    app.expect(Event::Frame(frame));
    server.input(Key(SUPER, false, time + 3));
    reset(app);
    assert_eq!(app.client.keyboard_focus(), Some(Surface::Toplevel));
    tap(server, A, time + 4);
    pair(app, A, time + 4);
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn unstick_on_the_empty_tail_keeps_the_home_tile() {
    desktop(
        "keyboard::actions::sticky::unstick_on_the_empty_tail_keeps_the_home_tile",
        |runtime, server| {
            let mut app = editor(runtime, server, GREEN);
            let (output, home, tail, window) = server.call(|s| {
                let (output, home) = head(s, 0);
                let d = s.workspace_scene().unwrap().desktop();
                let tail = d.list(output).unwrap()[1];
                assert_eq!(d.members(tail).next(), None);
                (output, home, tail, d.focused(home).unwrap())
            });
            server.input(Motion(800., 240., 1));
            let view = |workspace| {
                server.call(move |s| {
                    let d = s.workspace_scene().unwrap().desktop();
                    assert_eq!(d.home(window), Some(home));
                    assert_eq!(d.list(output).unwrap(), &[home, tail]);
                    assert_eq!(head(s, 0), (output, workspace));
                    [
                        (159, 240),
                        (160, 60),
                        (479, 419),
                        (480, 240),
                        (240, 59),
                        (240, 420),
                    ]
                    .map(|(x, y)| pixel(s, 0, x, y) == GREEN)
                })
            };
            let tile = view(home);
            assert_eq!(tile, [true, true, false, false, true, true]);
            toggle(server, 2);
            keys(
                &mut app,
                &[
                    (SUPER, true, 2),
                    (SHIFT, true, 3),
                    (SHIFT, false, 6),
                    (SUPER, false, 7),
                ],
            );
            assert_eq!(view(home), tile);
            switch(server, &mut app, PAGE_DOWN, 360, 8);
            let float = view(tail);
            assert_eq!(float, [false, true, true, false, false, false]);
            switch(server, &mut app, PAGE_UP, 480, 14);
            assert_eq!(view(home), tile);
            switch(server, &mut app, PAGE_DOWN, 360, 20);
            assert_eq!(view(tail), float);

            toggle(server, 26);
            app.expect(Event::KeyboardFocus(false));
            app.take("left empty tail", |e| matches!(e, Event::LeftOutput(_)));
            reset(&mut app);
            tap(server, A, 32);
            keys(&mut app, &[]);
            assert_eq!(app.client.keyboard_focus(), None);
            assert_eq!(view(tail), [false; 6]);
            switch(server, &mut app, PAGE_UP, 480, 34);
            assert_eq!(view(home), tile);
        },
    );
}
