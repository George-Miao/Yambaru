//! Ordinary XDG clients and private desktop clients share a real session, not
//! a connection. Probe the physical scanout and each client's protocol queue.

use std::io::ErrorKind;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Command;

use client::{Cover, Shell};
use common::{BTN_LEFT, Client, DISPLAY, isolated};
use server::{Server, attach, head, pixel};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::Layer;
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{
    Anchor, Error, KeyboardInteractivity,
};
use yambaru::TestInput::{Button, Key, Motion, RemoveOutput};
use yambaru_core::Subscription;
use yambaru_core::layout::Mode;
use yambaru_harness::ClientEvent as Event;
use yambaru_wayland::keyboard::Profile;
use yambaru_wayland::{Session, WorkspaceMode};

mod client;
#[path = "../support/common.rs"]
mod common;
#[path = "../support/server.rs"]
mod server;

const RED: [u8; 3] = [255, 0, 0];
const GREEN: [u8; 3] = [0, 255, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const YELLOW: [u8; 3] = [255, 255, 0];
const F1: u32 = 59;
const SUPER: u32 = 125;
const SHIFT: u32 = 42;
const F: u32 = 33;
const O: u32 = 24;
const ESC: u32 = 1;

fn run(name: &str, test: fn(&Path, &Server)) {
    isolated(
        name,
        |_, exe| Command::new(exe),
        |runtime| server::run(runtime, |server| test(runtime, server)),
    );
}

fn window(runtime: &Path, server: &Server, output: usize, color: [u8; 3]) -> (Client, u32) {
    server.call(move |s| s.workspace_open_on(output).unwrap());
    let mut app = Client::configured(runtime, "Document", 320, 480);
    assert!(app.client.ack_configure());
    attach(&mut app, 320, color);
    let global = app.output();
    app.expect(Event::PreferredScale(if output == 0 { 120 } else { 180 }));
    app.sync();
    app.pending.clear();
    (app, global)
}

fn resize(app: &mut Client, height: i32) {
    app.configure(320, height);
    assert!(app.client.ack_configure());
    let id = app.client.commit_acked(320, height, BLUE).unwrap();
    app.expect(Event::Frame(id));
}

fn unchanged(app: &mut Client, expected: i32) {
    app.sync();
    for event in &app.pending {
        if let Event::Configure { width, height, .. } = *event {
            assert_eq!((width, height), (320, expected), "unexpected work area");
        }
    }
}

fn panel(shell: &mut Shell) -> u32 {
    shell
        .role
        .set_anchor(Anchor::Top | Anchor::Left | Anchor::Right);
    shell.role.set_margin(4, 0, 0, 0);
    shell.role.set_size(0, 28);
    shell.role.set_exclusive_zone(28);
    let serial = shell.configure((640, 28));
    shell.solid(640, 28, 0xff00ff00);
    serial
}

fn notice(server: &Server, output: u32) -> Shell {
    let mut shell = Shell::new(server, Some(output), Layer::Overlay);
    shell.role.set_anchor(Anchor::Top | Anchor::Left);
    shell.role.set_margin(0, 0, 0, 64);
    shell.role.set_size(160, 96);
    shell.configure((160, 96));
    shell.notification();
    shell.show();
    shell
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn admission_and_bad_commits_are_peer_local() {
    run(
        "admission_and_bad_commits_are_peer_local",
        |runtime, server| {
            // Even the ordinary connection with matching PID, title and app ID
            // cannot bind the private global. A named endpoint is not a pair.
            let mut app = Client::configured(runtime, "waybar", 320, 480);
            app.client.set_app_id("waybar");
            app.present(320, 480);
            let output = app.output();
            // Activation can repeat the initial size. Validate those events
            // now so they cannot stand in for the later 448 -> 480 resize.
            unchanged(&mut app, 480);
            app.pending
                .retain(|event| !matches!(event, Event::Configure { .. }));
            let stream = UnixStream::connect(runtime.join(DISPLAY)).unwrap();
            let error = server.call(move |s| s.admit_shell(stream)).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidInput);
            client::check_public(runtime, &app, server, output);

            let invalid = Shell::new(server, Some(output), Layer::Top);
            invalid.role.set_anchor(Anchor::Top);
            invalid.role.set_size(0, 28);
            invalid.surface.commit();
            invalid.rejected(Error::InvalidSize);

            let mut shell = Shell::new(server, Some(output), Layer::Top);
            let serial = panel(&mut shell);
            shell.show();
            resize(&mut app, 448);
            shell.role.ack_configure(serial);
            shell.rejected(Error::InvalidSurfaceState);
            // The error kills the shell connection, including its live
            // reservation.
            resize(&mut app, 480);
            server.call(|s| assert_eq!(pixel(s, 0, 120, 18), BLUE));
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn panel_reserves_only_while_mapped_on_its_head() {
    run(
        "panel_reserves_only_while_mapped_on_its_head",
        |runtime, server| {
            let (mut left, _) = window(runtime, server, 0, RED);
            let (mut right, output) = window(runtime, server, 1, BLUE);
            let mut bar = Shell::new(server, Some(output), Layer::Top);
            let first = panel(&mut bar);
            bar.sync();
            unchanged(&mut right, 480);
            bar.show();
            resize(&mut right, 448);
            server.call(|s| {
                // The panel occupies physical rows [6,48). The same points
                // show bare XDG content when the bar retires.
                assert_eq!(pixel(s, 1, 120, 30), GREEN);
                assert_eq!(pixel(s, 1, 180, 30), GREEN);
                assert_eq!(pixel(s, 1, 900, 30), GREEN);
                assert_eq!(pixel(s, 1, 120, 54), BLUE);
                assert_eq!(pixel(s, 0, 120, 20), RED);
            });
            // The new zone cannot affect XDG geometry until the surface commit.
            right.sync();
            right.pending.clear();
            bar.role.set_exclusive_zone(44);
            bar.sync();
            unchanged(&mut right, 448);
            bar.show();
            resize(&mut right, 432);
            bar.surface.attach(None, 0, 0);
            bar.surface.commit();
            bar.sync();
            resize(&mut right, 480);
            server.call(|s| assert_eq!(pixel(s, 1, 180, 30), BLUE));
            assert_ne!(panel(&mut bar), first);
            bar.show();
            resize(&mut right, 448);
            // Destroy the role alone. Keeping the wl_surface alive must not
            // preserve a hit target or reserve the old rows.
            bar.role.destroy();
            bar.sync();
            resize(&mut right, 480);
            server.call(|s| assert_eq!(pixel(s, 1, 180, 30), BLUE));
            click(server, 720., 20., 1);
            right.left_button(true, 2);
            right.left_button(false, 3);
            bar.buttons(&[]);
            unchanged(&mut left, 480);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn implicit_panel_moves_to_the_survivor_and_releases_on_disconnect() {
    run(
        "implicit_panel_moves_to_the_survivor_and_releases_on_disconnect",
        |runtime, server| {
            let mut bar = Shell::new(server, None, Layer::Top);
            let first = panel(&mut bar);
            bar.show();
            let (mut app, _) = window(runtime, server, 1, BLUE);
            server.call(|s| {
                assert_eq!(pixel(s, 0, 120, 20), GREEN);
                assert_eq!(pixel(s, 1, 180, 30), BLUE);
            });
            server.input(RemoveOutput(0));
            // The logical size is unchanged, but the panel has a new target and
            // scale. A new configure must not depend on reattaching the buffer.
            assert_ne!(bar.acknowledge((640, 28)), first);
            bar.show();
            resize(&mut app, 448);
            server.refresh(|s| {
                s.workspace_replug(0).unwrap();
            });
            server.call(|s| {
                assert_ne!(pixel(s, 0, 120, 20), GREEN);
                assert_eq!(pixel(s, 1, 180, 30), GREEN);
            });
            drop(bar);
            resize(&mut app, 480);
            server.call(|s| assert_eq!(pixel(s, 1, 180, 30), BLUE));
        },
    );
}

fn click(server: &Server, x: f64, y: f64, time: u32) {
    server.input(Motion(x, y, time));
    server.input(Button(BTN_LEFT, true, time + 1));
    server.input(Button(BTN_LEFT, false, time + 2));
}

fn pair(code: u32, time: u32) -> [(u32, bool, u32); 2] {
    [(code, true, time), (code, false, time + 1)]
}

fn tap(server: &Server, time: u32) {
    server.input(Key(F1, true, time));
    server.input(Key(F1, false, time + 1));
}

fn app_input(app: &mut Client, expected: &[(u32, bool, u32)]) {
    app.sync();
    let keys = app.pending.iter().filter_map(|e| match *e {
        Event::Key {
            key, pressed, time, ..
        } => Some((key, pressed, time)),
        Event::Button { .. } | Event::EnterKey(_) => panic!("unexpected input: {e:?}"),
        _ => None,
    });
    assert!(keys.eq(expected.iter().copied()), "{:?}", app.pending);
    app.pending.clear();
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn composition_and_hits_share_the_presented_tree() {
    run("composition_and_hits_share_the_presented_tree", composition);
}

fn composition(runtime: &Path, server: &Server) {
    let (mut app, output) = window(runtime, server, 1, BLUE);
    let mut bar = Shell::new(server, Some(output), Layer::Top);
    panel(&mut bar);
    bar.show();
    resize(&mut app, 448);
    let child = bar.child();
    bar.sync();
    // At logical y=36 the synced child extends below the panel (y=32).
    server.call(|s| assert_eq!(pixel(s, 1, 390, 54), BLUE));
    bar.show();
    let mut toast = notice(server, output);
    server.call(|s| {
        // Logical origin (64,32), including the bar's margin. The notification
        // must reveal the real XDG blue through its transparent left stripe.
        assert_eq!(pixel(s, 1, 168, 30), GREEN);
        assert_eq!(pixel(s, 1, 120, 135), BLUE);
        assert_eq!(pixel(s, 1, 168, 135), RED);
        assert_eq!(pixel(s, 1, 276, 135), [0, 128, 127]);
        assert_eq!(pixel(s, 1, 168, 204), BLUE);
        assert_eq!(pixel(s, 1, 390, 54), YELLOW);
    });
    click(server, 900., 48., 1);
    bar.buttons(&pair(BTN_LEFT, 2));
    assert_eq!(bar.pointer(), Some((&child, 20., 32.)));
    click(server, 752., 90., 4);
    toast.buttons(&pair(BTN_LEFT, 5));
    assert_eq!(toast.pointer(), Some((&toast.surface, 48., 58.)));
    tap(server, 7);
    app_input(&mut app, &pair(F1, 7));
    bar.keys(&[]);
    toast.keys(&[]);

    // A visible, translucent pixel outside the input region passes through.
    click(server, 824., 90., 9);
    app.expect(Event::PointerEnter { x: 184., y: 58. });
    app.left_button(true, 10);
    app.left_button(false, 11);
    toast.buttons(&[]);
    assert!(toast.pointer().is_none());
    bar.buttons(&[]);

    // Ignore reservations, then lower the same buffer beneath the desktop.
    // Neither transition needs a fresh attachment.
    toast.role.set_exclusive_zone(-1);
    toast.show();
    server.call(|s| assert_eq!(pixel(s, 1, 168, 30), RED));
    toast.role.set_layer(Layer::Bottom);
    toast.show();
    server.call(|s| {
        assert_eq!(pixel(s, 1, 168, 30), GREEN);
        assert_eq!(pixel(s, 1, 168, 120), BLUE);
    });
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn overlay_confinement_tracks_input_and_escapes_with_exclusive_keyboard() {
    run(
        "overlay_confinement_tracks_input_and_escapes_with_exclusive_keyboard",
        |runtime, server| {
            let profile = Profile::desktop().prepare().unwrap();
            server.call(move |s| s.install_keyboard(profile));
            let (mut app, output) = window(runtime, server, 1, BLUE);
            let mut menu = notice(server, output);
            menu.role.set_margin(24, 0, 0, 64);
            menu.show();

            // The overlay starts at (704,24). Only local x in [32,96)
            // accepts input, independently of keyboard focus.
            server.input(Motion(752., 64., 1));
            menu.sync();
            assert_eq!(menu.pointer(), Some((&menu.surface, 48., 40.)));
            assert_eq!(menu.keyboard(), None);
            let constraint = menu.confine();
            menu.confinement(&[true]);
            server.input(Motion(768., 72., 2));
            menu.sync();
            assert_eq!(menu.pointer(), Some((&menu.surface, 64., 48.)));

            menu.surface.set_input_region(None);
            menu.role
                .set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
            menu.sync();
            server.input(Motion(720., 72., 3));
            menu.confinement(&[]);
            assert_eq!(menu.pointer(), Some((&menu.surface, 32., 48.)));
            menu.show();
            server.input(Motion(720., 72., 4));
            menu.confinement(&[]);
            assert_eq!(menu.keyboard(), Some(&menu.surface));
            assert_eq!(menu.pointer(), Some((&menu.surface, 16., 48.)));

            server.input(Key(SUPER, true, 5));
            server.input(Key(SHIFT, true, 6));
            server.input(Key(ESC, true, 7));
            server.input(Key(ESC, false, 8));
            server.input(Key(SHIFT, false, 9));
            server.input(Motion(680., 72., 10));
            menu.confinement(&[]);
            assert_eq!(menu.pointer(), Some((&menu.surface, 0., 48.)));

            server.input(Key(ESC, true, 11));
            menu.confinement(&[false]);
            assert_eq!(menu.pointer(), Some((&menu.surface, 0., 48.)));
            server.input(Key(ESC, false, 12));
            server.input(Key(SUPER, false, 13));
            server.input(Motion(680., 72., 14));
            menu.confinement(&[]);
            assert_eq!(menu.pointer(), None);
            app.expect(Event::PointerEnter { x: 40., y: 72. });

            server.input(Motion(752., 64., 15));
            menu.confinement(&[true]);
            assert_eq!(menu.pointer(), Some((&menu.surface, 48., 40.)));
            constraint.destroy();
            menu.sync();
        },
    );
}

fn expanded(app: &mut Client, height: i32) {
    app.configure(640, height);
    assert_eq!(app.client.fullscreen_configured(), height == 480);
    assert_eq!(app.client.maximized(), height == 448);
    assert!(app.client.ack_configure());
    let id = app.client.commit_acked(640, height, BLUE).unwrap();
    app.expect(Event::Frame(id));
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn fullscreen_hides_only_the_controlling_heads_panel_tree() {
    run(
        "fullscreen_hides_only_the_controlling_heads_panel_tree",
        fullscreen,
    );
}

fn fullscreen(runtime: &Path, server: &Server) {
    let (mut app, output) = window(runtime, server, 1, BLUE);
    server.call(|s| {
        let (_, preview) = head(s, 0);
        let id = s
            .workspace_scene()
            .unwrap()
            .desktop()
            .windows()
            .next()
            .unwrap();
        s.workspace_subscribe(preview, "docs", Subscription::Saved)
            .unwrap();
        s.workspace_share(id, "docs").unwrap();
    });
    let preview = app.output();
    assert_ne!(preview, output);
    let mut other = Shell::new(server, Some(preview), Layer::Top);
    panel(&mut other);
    other.show();
    let mut bar = Shell::new(server, Some(output), Layer::Top);
    panel(&mut bar);
    let child = bar.child();
    bar.show();
    resize(&mut app, 448);
    let mut toast = notice(server, output);

    app.client.maximize(true).unwrap();
    expanded(&mut app, 448);
    let panels = |s: &mut Session| {
        assert_eq!(pixel(s, 0, 180, 20), GREEN);
        assert_eq!(pixel(s, 1, 540, 30), GREEN);
        assert_eq!(pixel(s, 1, 390, 54), YELLOW);
        assert_eq!(pixel(s, 1, 168, 135), RED);
    };
    server.call(panels);
    click(server, 900., 48., 1);
    bar.buttons(&pair(BTN_LEFT, 2));
    assert_eq!(bar.pointer(), Some((&child, 20., 32.)));

    // A fullscreen hint naming the tagged preview cannot move control.
    // The panel and its overhanging child both leave the 150% head.
    app.client.fullscreen(Some(preview)).unwrap();
    expanded(&mut app, 480);
    bar.sync();
    assert!(bar.pointer().is_none());
    bar.reset_activity();
    bar.submit();
    bar.sync();
    click(server, 1000., 20., 4);
    app.left_button(true, 5);
    app.left_button(false, 6);
    click(server, 900., 48., 7);
    app.left_button(true, 8);
    app.left_button(false, 9);
    click(server, 752., 90., 10);
    toast.buttons(&pair(BTN_LEFT, 11));
    click(server, 240., 20., 13);
    other.buttons(&pair(BTN_LEFT, 14));
    bar.hidden();
    server.call(|s| {
        assert_eq!(pixel(s, 0, 180, 20), GREEN);
        assert_eq!(pixel(s, 1, 540, 30), BLUE);
        assert_eq!(pixel(s, 1, 390, 54), BLUE);
        assert_eq!(pixel(s, 1, 168, 135), RED);
    });

    // The original reservation, callback and subsurface survive the
    // fullscreen round trip without reattaching either panel buffer.
    app.client.fullscreen(None).unwrap();
    expanded(&mut app, 448);
    bar.presented();
    server.call(panels);
    click(server, 900., 48., 16);
    bar.buttons(&pair(BTN_LEFT, 17));
    assert_eq!(bar.pointer(), Some((&child, 20., 32.)));

    // Transfer control to the tagged copy. The old workspace retains its
    // fullscreen slot, but it now displays a preview, not the owner.
    app.client.fullscreen(Some(output)).unwrap();
    expanded(&mut app, 480);
    bar.submit();
    bar.sync();
    click(server, 160., 240., 19);
    app.expect(Event::PreferredScale(120));
    resize(&mut app, 448);
    assert!(!app.client.fullscreen_configured());
    bar.presented();
    server.call(panels);
    click(server, 1000., 20., 22);
    bar.buttons(&pair(BTN_LEFT, 23));
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn fullscreen_retires_panel_grabs_and_old_popup_serials() {
    run(
        "fullscreen_retires_panel_grabs_and_old_popup_serials",
        |runtime, server| {
            let (mut app, output) = window(runtime, server, 0, BLUE);
            let mut menu = notice(server, output);
            menu.role.set_layer(Layer::Top);
            menu.show();
            click(server, 112., 40., 1);
            menu.buttons(&pair(BTN_LEFT, 2));
            app.client.fullscreen(Some(output)).unwrap();
            expanded(&mut app, 480);
            app.client.fullscreen(None).unwrap();
            resize(&mut app, 480);
            // No intervening key or click replaced this serial. A new display
            // of the same mapped surface must not bring its old grant back.
            let denied = menu.denied_popup();
            menu.dismiss(denied);

            click(server, 112., 40., 4);
            menu.buttons(&pair(BTN_LEFT, 5));
            let popup = menu.popup();
            server.call(|s| assert_eq!(pixel(s, 0, 128, 112), YELLOW));
            app.client.fullscreen(Some(output)).unwrap();
            expanded(&mut app, 480);
            menu.popup_done();
            click(server, 128., 112., 7);
            app.left_button(true, 8);
            app.left_button(false, 9);
            menu.buttons(&[]);
            app.client.fullscreen(None).unwrap();
            resize(&mut app, 480);
            server.call(|s| assert_eq!(pixel(s, 0, 112, 120), BLUE));
            menu.dismiss(popup);

            // A panel press still held when its tree disappears cannot move
            // to the window, nor may it block the next real click.
            server.input(Motion(112., 40., 10));
            server.input(Button(BTN_LEFT, true, 11));
            menu.buttons(&[(BTN_LEFT, true, 11)]);
            app.client.fullscreen(Some(output)).unwrap();
            expanded(&mut app, 480);
            server.input(Button(BTN_LEFT, false, 12));
            click(server, 112., 40., 13);
            app.left_button(true, 14);
            app.left_button(false, 15);
            menu.buttons(&[]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn fullscreen_preserves_exclusive_shell_and_passive_overview_panels() {
    isolated(
        "fullscreen_preserves_exclusive_shell_and_passive_overview_panels",
        |_, exe| Command::new(exe),
        |runtime| {
            server::run_with(runtime, Session::bind_desktop_headless, |server| {
                let profile = Profile::desktop().prepare().unwrap();
                server.call(move |s| s.install_keyboard(profile));
                let (mut app, output) = window(runtime, server, 0, BLUE);
                app.client.fullscreen(Some(output)).unwrap();
                expanded(&mut app, 480);
                let mut menu = notice(server, output);
                menu.role.set_layer(Layer::Top);
                menu.role
                    .set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
                menu.show();
                app.expect(Event::KeyboardFocus(false));
                server.call(|s| assert_eq!(pixel(s, 0, 112, 40), RED));
                tap(server, 1);
                menu.keys(&pair(F1, 1));
                menu.role
                    .set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
                menu.submit();
                menu.sync();
                app.expect(Event::KeyboardFocus(true));
                menu.keys(&[]);
                server.call(|s| assert_eq!(pixel(s, 0, 112, 40), BLUE));

                server.input(Motion(192., 192., 3));
                server.input(Key(SUPER, true, 4));
                server.refresh(|s| s.input(Key(O, true, 5)));
                server.input(Key(O, false, 6));
                server.input(Key(SUPER, false, 7));
                menu.presented();
                server.call(|s| {
                    assert_eq!(s.workspace_status(0).unwrap().mode, WorkspaceMode::Overview);
                    assert_eq!(pixel(s, 0, 112, 40), RED);
                });
                server.refresh(|s| s.input(Key(ESC, true, 8)));
                server.input(Key(ESC, false, 9));
                server.call(|s| {
                    assert_eq!(s.workspace_status(0).unwrap().mode, WorkspaceMode::Idle);
                    assert_eq!(pixel(s, 0, 112, 40), BLUE);
                });
                menu.keys(&[]);
                toggle_fullscreen(server, 10);
                resize(&mut app, 480);
                assert!(!app.client.fullscreen_configured());
                server.call(|s| assert_eq!(pixel(s, 0, 112, 40), RED));
                menu.keys(&[]);

                simulated_fullscreen(server, &mut app, output);
            })
        },
    );
}

fn toggle_fullscreen(server: &Server, time: u32) {
    server.input(Key(SUPER, true, time));
    server.input(Key(F, true, time + 1));
    server.input(Key(F, false, time + 2));
    server.input(Key(SUPER, false, time + 3));
}

fn simulated_fullscreen(server: &Server, app: &mut Client, output: u32) {
    let mut bar = Shell::new(server, Some(output), Layer::Top);
    panel(&mut bar);
    bar.show();
    resize(app, 448);
    // Discard focus configures from the earlier exclusive keyboard handoff.
    app.pending.clear();

    server.input(Key(SUPER, true, 14));
    server.input(Key(SHIFT, true, 15));
    server.input(Key(F, true, 16));
    server.input(Key(F, false, 17));
    server.input(Key(SHIFT, false, 18));
    server.input(Key(SUPER, false, 19));
    resize(app, 448);
    assert!(app.client.fullscreen_configured());
    assert!(!app.client.maximized());
    server.call(|s| {
        assert_eq!(pixel(s, 0, 280, 20), GREEN);
        assert_eq!(pixel(s, 0, 280, 36), BLUE);
    });
    click(server, 280., 20., 20);
    bar.buttons(&pair(BTN_LEFT, 21));
    click(server, 280., 36., 23);
    app.expect(Event::PointerEnter { x: 280., y: 4. });
    app.left_button(true, 24);
    app.left_button(false, 25);

    toggle_fullscreen(server, 26);
    expanded(app, 480);
    server.call(|s| assert_eq!(pixel(s, 0, 280, 20), BLUE));
    click(server, 280., 20., 30);
    app.left_button(true, 31);
    app.left_button(false, 32);
    bar.buttons(&[]);
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn keyboard_follows_committed_intent_and_real_clicks() {
    run(
        "keyboard_follows_committed_intent_and_real_clicks",
        |runtime, server| {
            let (mut app, output) = window(runtime, server, 0, BLUE);
            let mut menu = notice(server, output);
            menu.role
                .set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
            menu.show();
            tap(server, 1);
            app_input(&mut app, &pair(F1, 1));
            menu.keys(&[]);
            click(server, 112., 40., 3);
            menu.buttons(&pair(BTN_LEFT, 4));
            tap(server, 6);
            app_input(&mut app, &[]);
            menu.keys(&pair(F1, 6));
            click(server, 120., 200., 8);
            app.left_button(true, 9);
            app.left_button(false, 10);
            menu.role
                .set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
            menu.sync();
            tap(server, 11);
            app_input(&mut app, &pair(F1, 11));
            menu.keys(&[]);
            menu.show();
            tap(server, 13);
            menu.keys(&pair(F1, 13));
            app_input(&mut app, &[]);
            menu.role.destroy();
            menu.sync();
            app.expect(Event::KeyboardFocus(true));
            tap(server, 15);
            app_input(&mut app, &pair(F1, 15));
            menu.keys(&[]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn retired_tile_keeps_the_lower_panel_inert_until_the_next_frame() {
    use wayland_client::protocol::wl_touch::Event::{Down, Frame, Up};
    use yambaru_wayland::native::Touch;
    run(
        "retired_tile_keeps_the_lower_panel_inert_until_the_next_frame",
        |runtime, server| {
            server.call(|s| s.set_touch_capability(true));
            let (app, output) = window(runtime, server, 0, BLUE);
            let (_other, _) = window(runtime, server, 0, GREEN);
            let mut panel = notice(server, output);
            panel.role.set_layer(Layer::Bottom);
            panel
                .role
                .set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
            panel.show();
            panel.listen_touch();
            let tap = |s: &mut Session, time| {
                for phase in [
                    Touch::Down {
                        slot: 0,
                        position: (112. / 640., 40. / 480.),
                        time,
                    },
                    Touch::Frame,
                    Touch::Up {
                        slot: 0,
                        time: time + 1,
                    },
                    Touch::Frame,
                ] {
                    s.workspace_touch(8, Some("Yambaru-0"), phase);
                }
            };
            let mut menu = notice(server, output);
            menu.role.set_margin(0, 0, 0, 400);
            menu.show();
            click(server, 448., 40., 1);
            menu.buttons(&pair(BTN_LEFT, 2));
            let popup = menu.popup();
            let surface = app.client.surface().clone();
            let conn = app.client.connection().clone();
            // Withhold the survivor's full-width configure. Input at the
            // layout deadline still sees the old first tile, not the panel.
            server.at_deadline(
                move |s| {
                    assert_eq!(pixel(s, 0, 112, 40), BLUE);
                    s.workspace_layout(head(s, 0).1, Mode::Master).unwrap();
                    surface.attach(None, 0, 0);
                    surface.commit();
                    conn.flush().unwrap();
                },
                move |s| {
                    assert_eq!(pixel(s, 0, 112, 40), BLUE);
                    // The first touch dismisses the unrelated menu, but
                    // neither it nor a fresh touch may reach the panel.
                    tap(s, 5);
                    tap(s, 7);
                },
            );
            menu.dismiss(popup);
            assert!(panel.touches().is_empty());
            assert_eq!(panel.keyboard(), None);
            server.refresh(|s| {
                let (output, _) = head(s, 0);
                let empty = *s
                    .workspace_scene()
                    .unwrap()
                    .desktop()
                    .list(output)
                    .unwrap()
                    .last()
                    .unwrap();
                s.workspace_activate(empty).unwrap();
            });
            server.call(move |s| {
                assert_eq!(pixel(s, 0, 112, 40), RED);
                tap(s, 9);
            });
            assert!(
                matches!(panel.touches().as_slice(), [Down { surface, x: 48., y: 40., .. }, Frame, Up { .. }, Frame] if *surface == panel.surface)
            );
            assert_eq!(panel.keyboard(), Some(&panel.surface));
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn touch_targets_the_presented_menu_and_consumes_its_outside_dismissal() {
    use wayland_client::protocol::wl_touch::Event::{Down, Frame, Up};
    use yambaru_wayland::native::Touch;

    run(
        "touch_targets_the_presented_menu_and_consumes_its_outside_dismissal",
        |runtime, server| {
            server.call(|s| s.set_touch_capability(true));
            let (mut app, output) = window(runtime, server, 1, BLUE);
            let mut menu = notice(server, output);
            menu.listen_touch();
            let touch = |x: f64, y: f64, time| {
                server.call(move |s| {
                    for phase in [
                        Touch::Down {
                            slot: 0,
                            position: (x / 640., y / 480.),
                            time,
                        },
                        Touch::Frame,
                        Touch::Up {
                            slot: 0,
                            time: time + 1,
                        },
                        Touch::Frame,
                    ] {
                        s.workspace_touch(8, Some("Yambaru-1"), phase);
                    }
                });
            };
            // The same tap that produces the layer's press serial must not be
            // seen by the underlying client, even at 150% scale.
            touch(112., 40., 1);
            assert!(
                matches!(menu.touches().as_slice(), [Down {surface, x: 48., y: 40., ..}, Frame, Up {..}, Frame] if *surface == menu.surface)
            );
            let popup = menu.popup();
            touch(128., 112., 3);
            assert!(
                matches!(menu.touches().as_slice(), [Down {surface, x: 24., y: 16., ..}, Frame, Up {..}, Frame] if *surface == popup.surface)
            );
            touch(128., 200., 5);
            menu.dismiss(popup);
            app.sync();
            assert!(!app.pending.iter().any(|ev| matches!(
                ev,
                Event::TouchDown { .. }
                    | Event::TouchUp { .. }
                    | Event::TouchFrame
                    | Event::Button { .. }
            )));
            // A fresh contact in the transparent padding goes through the
            // panel's input region, not through its opaque action button.
            touch(80., 40., 7);
            app.sync();
            assert!(app.pending.iter().any(|ev| matches!(
                ev,
                Event::TouchDown {
                    time: 7,
                    x: 80.,
                    y: 40.,
                    ..
                }
            )));
            assert!(menu.touches().is_empty());
            menu.buttons(&[]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn grabbed_layer_popup_consumes_only_the_dismissing_click() {
    run(
        "grabbed_layer_popup_consumes_only_the_dismissing_click",
        |runtime, server| {
            let (mut app, output) = window(runtime, server, 1, BLUE);
            let mut menu = notice(server, output);
            click(server, 752., 40., 1);
            menu.buttons(&pair(BTN_LEFT, 2));
            let popup = menu.popup();
            // This point is below the parent, inside its grabbed popup on the
            // 150% head. Pointer-only parents cannot use a grab to steal keys.
            server.call(|s| assert_eq!(pixel(s, 1, 192, 168), YELLOW));
            click(server, 768., 112., 4);
            menu.buttons(&pair(BTN_LEFT, 5));
            assert_eq!(menu.pointer(), Some((&popup.surface, 24., 16.)));
            tap(server, 7);
            menu.keys(&[]);
            app_input(&mut app, &pair(F1, 7));

            click(server, 768., 200., 9);
            menu.dismiss(popup);
            menu.buttons(&[]);
            app_input(&mut app, &[]);
            server.call(|s| assert_eq!(pixel(s, 1, 192, 168), BLUE));
            click(server, 768., 200., 12);
            app.left_button(true, 13);
            app.left_button(false, 14);
            menu.buttons(&[]);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn above_layer_click_preserves_overview() {
    run("above_layer_click_preserves_overview", overview);
}

fn overview(runtime: &Path, server: &Server) {
    use yambaru_wayland::native::Touch;

    const BTN_RIGHT: u32 = 0x111;
    let (mut left, primary) = window(runtime, server, 0, GREEN);
    let mut panel = notice(server, primary);
    let (mut blue, _) = window(runtime, server, 1, BLUE);
    let (first, second) = server.call(|s| {
        let (output, first) = head(s, 1);
        let pages = s.workspace_scene().unwrap().desktop().list(output).unwrap();
        (first, *pages.last().unwrap())
    });
    assert_ne!(first, second);
    server.refresh(move |s| s.workspace_activate(second).unwrap());
    let (mut green, output) = window(runtime, server, 1, GREEN);
    let mut menu = notice(server, output);
    server.input(Motion(742., 168., 1));
    server.input(Key(SUPER, true, 2));
    server.refresh(|s| s.input(Key(O, true, 3)));
    server.input(Key(O, false, 4));
    server.input(Key(SUPER, false, 5));
    let (shown, heads) = server.call(move |s| {
        let status = s.workspace_status(1).unwrap();
        assert_eq!(status.mode, WorkspaceMode::Overview);
        assert_eq!(head(s, 1).1, second);
        // At 150%, the previous card covers (260,80) and the current
        // card covers (260,240) in output-local logical coordinates.
        assert_eq!(pixel(s, 1, 390, 120), BLUE);
        assert_eq!(pixel(s, 1, 390, 360), GREEN);
        (status, [head(s, 0), head(s, 1)])
    });
    let still_open = move |s: &mut Session| {
        assert_eq!(s.workspace_status(1), Some(shown));
        assert_eq!([head(s, 0), head(s, 1)], heads);
        // The bottom of the first card is below the panel and cursor.
        assert_eq!(pixel(s, 1, 390, 192), BLUE);
        assert_eq!(pixel(s, 1, 390, 360), GREEN);
    };

    server.call(|s| s.set_touch_capability(true));
    menu.listen_touch();
    let touch = |phase| {
        server.call(move |s| {
            for report in [phase, Touch::Frame] {
                s.workspace_touch(7, Some("Yambaru-1"), report);
            }
        });
    };
    let press = |time| Touch::Down {
        slot: 0,
        position: (260. / 640., 80. / 480.),
        time,
    };
    touch(press(6));
    // Move the non-reserving action over the first card before lift.
    // Neither the held contact nor a fresh tap can select through it.
    menu.role.set_margin(0, 0, 0, 212);
    menu.show();
    server.call(|s| assert_eq!(pixel(s, 1, 390, 120), RED));
    touch(Touch::Up { slot: 0, time: 7 });
    touch(press(8));
    touch(Touch::Up { slot: 0, time: 9 });
    server.refresh(|s| s.input(Motion(900., 80., 6)));
    server.call(still_open);
    // Keep the first finger still while its panel moves on top of it.
    // Motion of the unobscured second finger alone would cross one step.
    menu.role.set_margin(0, 0, 0, 64);
    menu.show();
    touch(press(10));
    touch(Touch::Down {
        slot: 1,
        position: (360. / 640., 320. / 480.),
        time: 11,
    });
    menu.role.set_margin(0, 0, 0, 212);
    menu.show();
    touch(Touch::Motion {
        slot: 1,
        position: (360. / 640., 200. / 480.),
        time: 12,
    });
    touch(Touch::Up { slot: 1, time: 13 });
    touch(Touch::Up { slot: 0, time: 14 });
    server.refresh(|s| s.input(Motion(900., 80., 6)));
    server.call(still_open);
    assert!(menu.touches().is_empty());
    menu.sync();
    assert_eq!(menu.pointer(), Some((&menu.surface, 48., 80.)));
    // A button need not damage the scene. Reassert the same pointer
    // position to get a fresh presentation during each implicit grab.
    server.refresh(|s| {
        s.input(Button(BTN_LEFT, true, 7));
        s.input(Motion(900., 80., 7));
    });
    server.call(still_open);
    server.call(|s| assert_eq!(pixel(s, 1, 390, 60), RED));
    server.input(Button(BTN_LEFT, false, 8));
    menu.buttons(&pair(BTN_LEFT, 7));
    server.call(still_open);

    // The same implicit grab outlives its initiating button. Observe
    // a fresh frame after left is up but before right is released.
    server.input(Button(BTN_LEFT, true, 9));
    server.input(Button(BTN_RIGHT, true, 10));
    server.input(Button(BTN_LEFT, false, 11));
    menu.buttons(&[
        (BTN_LEFT, true, 9),
        (BTN_RIGHT, true, 10),
        (BTN_LEFT, false, 11),
    ]);
    server.refresh(|s| s.input(Motion(900., 80., 12)));
    menu.sync();
    assert_eq!(menu.pointer(), Some((&menu.surface, 48., 80.)));
    server.call(still_open);
    server.call(|s| assert_eq!(pixel(s, 1, 390, 60), RED));
    server.input(Button(BTN_RIGHT, false, 13));
    menu.buttons(&[(BTN_RIGHT, false, 13)]);
    server.call(still_open);

    // Navigation is active on the dock, not a global grab on the other
    // head's panel.
    server.call(|s| assert_eq!(pixel(s, 0, 112, 40), RED));
    server.input(Motion(112., 40., 14));
    panel.sync();
    assert_eq!(panel.pointer(), Some((&panel.surface, 48., 40.)));
    server.refresh(|s| {
        s.input(Button(BTN_LEFT, true, 15));
        s.input(Motion(112., 40., 15));
    });
    server.call(still_open);
    server.call(|s| assert_eq!(pixel(s, 0, 112, 16), RED));
    server.input(Button(BTN_LEFT, false, 16));
    panel.buttons(&pair(BTN_LEFT, 15));
    assert_eq!(panel.pointer(), Some((&panel.surface, 48., 40.)));
    server.call(still_open);

    // The very same click now targets a visible card. The lower band
    // must not keep intercepting the overview or its release.
    menu.role.set_layer(Layer::Bottom);
    menu.show();
    server.call(still_open);
    server.call(|s| assert_eq!(pixel(s, 1, 390, 120), BLUE));
    server.input(Motion(900., 80., 17));
    server.refresh(|s| s.input(Button(BTN_LEFT, true, 18)));
    server.input(Button(BTN_LEFT, false, 19));
    server.call(move |s| {
        let status = s.workspace_status(1).unwrap();
        assert_eq!(status.mode, WorkspaceMode::Idle);
        assert_eq!(head(s, 0), heads[0]);
        assert_eq!(head(s, 1), (heads[1].0, first));
        assert_eq!(status.switches, shown.switches + 1);
        assert_eq!(pixel(s, 1, 150, 300), BLUE);
    });
    menu.buttons(&[]);
    panel.buttons(&[]);
    for client in [&mut left, &mut blue, &mut green] {
        client.sync();
        assert!(
            !client
                .pending
                .iter()
                .any(|e| matches!(e, Event::Button { .. }))
        );
    }
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn covered_layer_grab_retires_the_queued_popup() {
    run(
        "covered_layer_grab_retires_the_queued_popup",
        |runtime, server| {
            let (mut app, output) = window(runtime, server, 1, BLUE);
            let mut menu = notice(server, output);
            click(server, 752., 40., 1);
            menu.buttons(&pair(BTN_LEFT, 2));
            menu.reset_activity();
            server.call(|s| assert!(s.request_lock()));
            let cover = Cover::confirmed(server);
            server.call(|s| covered(s));

            // Use the same real press and grab sequence as the successful case,
            // but create the popup only after all heads are confirmed covered.
            let popup = menu.denied_popup();
            menu.solid(160, 96, 0xff00ff00);
            menu.submit();
            menu.hidden();
            server.call(|s| covered(s));
            cover.unlock();
            menu.presented();
            server.call(|s| {
                assert!(!s.locked());
                assert_eq!(pixel(s, 1, 204, 60), GREEN);
                assert_eq!(pixel(s, 1, 192, 168), BLUE);
            });

            // Leave the dismissed objects alive. Nothing may intercept the
            // first click where the popup would have been, or disable the
            // parent.
            click(server, 768., 112., 4);
            app.left_button(true, 5);
            app.left_button(false, 6);
            menu.buttons(&[]);
            click(server, 752., 40., 7);
            menu.buttons(&pair(BTN_LEFT, 8));
            assert_eq!(menu.pointer(), Some((&menu.surface, 48., 40.)));
            tap(server, 10);
            menu.keys(&[]);
            app_input(&mut app, &pair(F1, 10));
            menu.dismiss(popup);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn exclusive_handoffs_never_transfer_held_keys() {
    run(
        "exclusive_handoffs_never_transfer_held_keys",
        |runtime, server| {
            let (mut app, output) = window(runtime, server, 0, BLUE);
            let mut menu = notice(server, output);
            server.input(Key(F1, true, 1));
            app_input(&mut app, &[(F1, true, 1)]);
            menu.role
                .set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
            menu.show();
            app.expect(Event::KeyboardFocus(false));
            server.input(Key(F1, false, 2));
            // A fresh press of the same physical key must still work. No key
            // from before the enter belongs in its pressed list or event
            // stream.
            server.input(Key(F1, true, 3));
            menu.keys(&[(F1, true, 3)]);
            app_input(&mut app, &[]);
            menu.role.destroy();
            menu.sync();
            app.expect(Event::KeyboardFocus(true));
            server.input(Key(F1, false, 4));
            tap(server, 5);
            app_input(&mut app, &pair(F1, 5));
            menu.keys(&[]);
        },
    );
}

fn covered(s: &Session) {
    assert!(s.locked());
    for (id, x, y) in [
        (0, 112, 40),
        (0, 136, 40),
        (0, 184, 40),
        (0, 112, 200),
        (1, 168, 60),
        (1, 276, 60),
        (1, 168, 300),
    ] {
        assert_eq!(
            pixel(s, id, x, y),
            [0; 3],
            "lock leak on head {id} at {x},{y}"
        );
    }
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn lock_suppresses_shell_until_fresh_presentation() {
    run("lock_suppresses_shell_until_fresh_presentation", recovery);
}

fn recovery(runtime: &Path, server: &Server) {
    let (mut right, dock) = window(runtime, server, 1, BLUE);
    let (mut app, primary) = window(runtime, server, 0, BLUE);
    let mut toast = notice(server, dock);
    let mut menu = notice(server, primary);
    menu.role
        .set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
    menu.show();
    server.call(|s| {
        assert_eq!(pixel(s, 0, 112, 40), RED);
        // Keep the optical witness in the opaque action but clear of
        // the named cursor restored over the original click at (112,40).
        assert_eq!(pixel(s, 0, 136, 40), RED);
        assert_eq!(pixel(s, 1, 168, 60), RED);
    });
    click(server, 112., 40., 1);
    menu.buttons(&pair(BTN_LEFT, 2));
    tap(server, 4);
    menu.keys(&pair(F1, 4));
    menu.reset_activity();
    toast.reset_activity();
    app_input(&mut app, &[]);
    let page = server.call(|s| head(s, 0).1);
    server.at_deadline(
        move |s| s.workspace_layout(page, Mode::Master).unwrap(),
        |s| assert!(s.request_lock()),
    );
    let cover = Cover::confirmed(server);
    server.call(|s| covered(s));
    app.configure(640, 480);
    assert!(app.client.ack_configure());
    let fresh = app.client.commit_acked(640, 480, GREEN).unwrap();
    menu.solid(160, 96, 0xffffff00);
    menu.submit();
    menu.sync();
    click(server, 120., 44., 6);
    click(server, 752., 40., 9);
    tap(server, 12);
    menu.hidden();
    toast.hidden();
    app_input(&mut app, &[]);
    app_input(&mut right, &[]);
    server.input(RemoveOutput(1));
    right.expect(Event::GlobalRemoved(dock));
    toast.closed();
    server.frames(
        |s| {
            s.workspace_replug(1).unwrap();
        },
        |s| {
            covered(s);
            true
        },
    );
    menu.hidden();
    toast.hidden();
    cover.unlock();
    app.expect(Event::Frame(fresh));
    menu.presented();
    server.call(|s| {
        assert!(!s.locked());
        assert_eq!(pixel(s, 0, 136, 40), YELLOW);
        assert_eq!(pixel(s, 0, 112, 200), GREEN);
        assert_eq!(pixel(s, 1, 168, 60), BLUE);
    });
    click(server, 112., 40., 14);
    menu.buttons(&pair(BTN_LEFT, 15));
    tap(server, 17);
    menu.keys(&pair(F1, 17));
    app_input(&mut app, &[]);
    let replacement = right.output();
    assert_ne!(replacement, dock);
    let mut new = notice(server, replacement);
    server.call(|s| assert_eq!(pixel(s, 1, 168, 60), RED));
    click(server, 752., 40., 19);
    new.buttons(&pair(BTN_LEFT, 20));
    toast.buttons(&[]);
}
