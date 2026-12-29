//! Offscreen pacing grants frame callbacks, not a presentation of the window.

use std::path::Path;
use std::time::Duration;

use yambaru::TestInput::{Key, Motion, RemoveOutput};
use yambaru_wayland::{Background, GraphicsConfig, SceneProfile, Style, Timing, WindowConfig};

use super::{
    Client, Event, GREEN, Pages, Phase, RED, Server, attach, delta, end, frame, head, overview,
    pixel, reset, run, status, swipe,
};

const GAME: &str = "org.example.Game";

fn games() -> Background {
    Background::new([(GAME.to_owned(), 5)].into()).unwrap()
}

fn configure(server: &Server, background: Option<Background>) {
    server.call(move |s| {
        let windows = background.map(|background| WindowConfig {
            profile: SceneProfile {
                timing: Timing::REDUCED,
                // Identify a passive card by its unmodified SHM content.
                style: Style {
                    preview_dim: 0,
                    ..Style::default()
                },
            },
            background,
            ..WindowConfig::default()
        });
        s.configure_scene(GraphicsConfig::default(), windows)
            .unwrap();
    });
}

fn hidden(runtime: &Path, server: &Server) -> Pages {
    server.call(|s| s.workspace_time(Duration::ZERO).unwrap());
    configure(server, Some(games()));
    let pages = Pages::new(runtime, server, 0);
    pages.green.client.set_app_id(GAME);
    pages
}

fn request(app: &mut Client) -> Event {
    Event::Frame(app.client.commit_acked(320, 480, GREEN).unwrap())
}

// A display sync on either side of the clock change distinguishes callbacks
// from the preceding commit (including an early grant) from those due now.
// Server calls are separated by dispatch, not by forced repaints.
fn tick(server: &Server, app: &mut Client, ms: u64, due: &[Event]) {
    app.sync();
    assert!(
        !app.pending.iter().any(|e| matches!(e, Event::Frame(_))),
        "unexpected callback before {ms} ms: {:?}",
        app.pending
    );
    app.pending.clear();
    let before = server.call(move |s| {
        let before = s.workspace_frame().unwrap();
        s.workspace_time(Duration::from_millis(ms)).unwrap();
        before
    });
    server.call(move |s| assert_eq!(s.workspace_frame(), Some(before)));
    app.sync();
    // No buffer releases, focus, output or scale events caused by a tick.
    assert_eq!(app.pending, due, "at {ms} ms");
    app.pending.clear();
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn committed_prefix_and_cadence() {
    run("budget::committed_prefix_and_cadence", |runtime, server| {
        let mut pages = hidden(runtime, server);
        let game = &mut pages.green;
        let first = request(game);
        tick(server, game, 199, &[]);
        configure(server, Some(games()));
        let second = request(game);
        tick(server, game, 200, &[first, second]);
        let late = request(game);
        tick(server, game, 399, &[]);
        tick(server, game, 1_150, &[late]);
        let next = request(game);
        tick(server, game, 1_349, &[]);
        tick(server, game, 1_350, &[next]);
        tick(server, game, 5_000, &[]);
        pages.passive();
        assert_eq!(status(server, 0), pages.start);
        server.call(|s| assert_eq!(pixel(s, 0, 220, 190), RED));
    });
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn identity_and_reload_restart_eligibility() {
    run(
        "budget::identity_and_reload_restart_eligibility",
        |runtime, server| {
            server.call(|s| s.workspace_time(Duration::ZERO).unwrap());
            let mut pages = Pages::new(runtime, server, 0);
            let game = &mut pages.green;
            game.client.set_app_id(GAME);
            let pending = request(game);
            tick(server, game, 500, &[]);
            configure(server, Some(games()));
            tick(server, game, 699, &[]);
            game.client.set_app_id("org.example.game");
            game.client.surface().commit();
            tick(server, game, 1_000, &[]);
            game.client.set_app_id(GAME);
            tick(server, game, 1_500, &[]);
            game.client.surface().commit();
            tick(server, game, 1_699, &[]);
            configure(server, Some(Background::default()));
            tick(server, game, 2_000, &[]);
            configure(server, Some(games()));
            tick(server, game, 2_199, &[]);
            configure(server, None);
            tick(server, game, 2_500, &[]);
            configure(server, Some(games()));
            tick(server, game, 2_699, &[]);
            tick(server, game, 2_700, &[pending]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn passive_views_wait_for_control() {
    run(
        "budget::passive_views_wait_for_control",
        |runtime, server| {
            let mut pages = hidden(runtime, server);
            server.input(Motion(100., 80., 1));
            let pending = request(&mut pages.green);
            tick(server, &mut pages.green, 199, &[]);
            frame(
                server,
                [swipe(1, Phase::Begin, 2), swipe(1, delta(0., -120.), 3)],
            );
            server.call(|s| assert_eq!(pixel(s, 0, 220, 430), GREEN));
            tick(server, &mut pages.green, 500, &[]);
            frame(server, [swipe(1, end(true), 4)]);
            tick(server, &mut pages.green, 699, &[]);
            overview::shortcut(server, 5);
            server.call(|s| assert_eq!(pixel(s, 0, 260, 400), GREEN));
            tick(server, &mut pages.green, 1_000, &[]);
            pages.passive();
            server.refresh(|s| s.input(Key(overview::ESC, true, 9)));
            server.input(Key(overview::ESC, false, 10));
            assert_eq!(status(server, 0), pages.start);
            tick(server, &mut pages.green, 1_199, &[]);
            server.refresh(move |s| s.workspace_activate(pages.second).unwrap());
            pages.green.expect(pending);
            pages.green.expect(Event::KeyboardFocus(true));
            server.call(|s| assert_eq!(pixel(s, 0, 220, 190), GREEN));
            // A visible client can submit again immediately, without advancing
            // time.
            attach(&mut pages.green, 320, GREEN);
            tick(server, &mut pages.green, 1_200, &[]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn withdrawal_and_output_generation() {
    run(
        "budget::withdrawal_and_output_generation",
        |runtime, server| {
            let mut pages = hidden(runtime, server);
            let game = &mut pages.green;
            request(game);
            tick(server, game, 199, &[]);
            let root = game.client.surface();
            root.attach(None, 0, 0);
            root.commit();
            tick(server, game, 500, &[]);

            // Reuse the same role after a new initial configure on the other
            // head.
            server.call(|s| s.workspace_open_on(1).unwrap());
            game.client.set_app_id(GAME);
            game.client.surface().commit();
            game.configure(320, 480);
            assert!(game.client.ack_configure());
            attach(game, 320, GREEN);
            let old_global = game.output();
            reset(game);
            let (old, empty) = server.call(|s| {
                let (old, _) = head(s, 1);
                let desktop = s.workspace_scene().unwrap().desktop();
                (old, *desktop.list(old).unwrap().last().unwrap())
            });
            server.refresh(move |s| s.workspace_activate(empty).unwrap());
            let pending = request(game);
            tick(server, game, 699, &[]);
            server.input(RemoveOutput(0));
            server.input(RemoveOutput(1));
            tick(server, game, 1_000, &[]);
            assert!(game.client.outputs().is_empty());
            server.refresh(move |s| assert_ne!(s.workspace_replug(1).unwrap(), old));
            server.call(move |s| assert_eq!(head(s, 1).1, empty));
            // Binding the new global is itself a request. Wait for its scale
            // before measuring a timer dispatch, not just for the registry.
            let Event::OutputScale(global, 2) =
                game.take("replug scale", |e| matches!(e, Event::OutputScale(..)))
            else {
                panic!("unexpected dock scale");
            };
            assert_ne!(global, old_global);
            game.sync();
            assert_eq!(game.client.outputs()[&global].mode, Some((960, 720)));
            assert!(game.pending.is_empty(), "{:?}", game.pending);
            tick(server, game, 1_199, &[]);
            tick(server, game, 1_200, &[pending]);
        },
    );
}
