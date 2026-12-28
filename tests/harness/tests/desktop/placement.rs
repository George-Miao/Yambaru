//! Exercise the desktop policy, not the lab's explicit workspace_open_on
//! override.

use std::path::Path;
use std::process::Command;

use yambaru::TestInput::{Button, Key, Motion, RemoveOutput};
use yambaru_core::WorkspaceId;
use yambaru_harness::Surface;
use yambaru_wayland::keyboard::Profile;
use yambaru_wayland::{
    GraphicsConfig, InitialPlacement, PlacementEffect, PlacementOutput, PlacementRules,
    PlacementWorkspace, Session,
};

use super::common::BTN_LEFT;
use super::{Client, Event, Server, attach, head, isolated, pixel, server};

const RED: [u8; 3] = [255, 0, 0];
const GREEN: [u8; 3] = [0, 255, 0];
const BLUE: [u8; 3] = [0, 0, 255];
const SUPER: u32 = 125;
const PAGE_UP: u32 = 104;
const PAGE_DOWN: u32 = 109;
const APP: &str = "org.example.Editor";
const DOCK: &str = "Yambaru-1";

fn run(name: &str, test: fn(&Path, &Server)) {
    isolated(
        name,
        |_, exe| Command::new(exe),
        |runtime| {
            server::run_with(runtime, Session::bind_desktop_headless, |server| {
                let keys = Profile::desktop().prepare().unwrap();
                server.call(move |s| s.install_keyboard(keys));
                test(runtime, server);
            });
        },
    );
}

fn rule(server: &Server, id: &str, output: Option<&str>, new_workspace: bool, floating: bool) {
    let mut rules = PlacementRules::default();
    rules
        .try_insert(
            id.into(),
            InitialPlacement {
                output: output.map(String::from),
                new_workspace,
                floating,
            },
        )
        .unwrap();
    server.call(move |s| s.install_placement_rules(rules));
}

fn pending(runtime: &Path, title: &'static str, id: &str) -> Client {
    let mut app = Client::configured(runtime, title, 320, 480);
    app.client.set_app_id(id);
    assert!(app.client.ack_configure());
    app
}

fn resident(runtime: &Path) -> Client {
    let mut app = pending(runtime, "Resident", "resident");
    attach(&mut app, 320, RED);
    app.expect(Event::KeyboardFocus(true));
    app
}

fn quiet(app: &mut Client) {
    app.sync();
    assert!(
        !app.pending.iter().any(|e| matches!(
            e,
            Event::KeyboardFocus(_) | Event::Button { .. } | Event::Key { .. }
        )),
        "{} unexpected seat events: {:?}",
        app.name,
        app.pending
    );
}

fn key(server: &Server, app: &mut Client, time: u32) {
    for (down, stamp) in [(true, time), (false, time + 1)] {
        server.input(Key(30, down, stamp));
        app.take("ordinary key", |e| matches!(e, Event::Key { key: 30, pressed, time, .. } if (*pressed, *time) == (down, stamp)));
    }
}

fn tail(s: &Session, index: usize, populated: &[WorkspaceId]) -> WorkspaceId {
    let (output, _) = head(s, index);
    let desktop = s.workspace_scene().unwrap().desktop();
    let (empty, pages) = desktop.list(output).unwrap().split_last().unwrap();
    assert_eq!(pages, populated);
    assert!(
        pages
            .iter()
            .all(|&page| desktop.members(page).next().is_some())
    );
    assert_eq!(desktop.members(*empty).next(), None);
    *empty
}

fn shown(s: &Session, index: usize, page: WorkspaceId) {
    let (output, active) = head(s, index);
    assert_eq!(active, page);
    assert_eq!(s.displayed_workspace(output).unwrap().0, page);
}

fn receipt(s: &Session, output: PlacementOutput, workspace: PlacementWorkspace, floating: bool) {
    assert_eq!(
        s.focused_initial_placement(),
        Some(PlacementEffect {
            output,
            workspace,
            floating
        })
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn first_buffer_uses_current_rule_then_respects_manual_move() {
    run(
        "placement::first_buffer_uses_current_rule_then_respects_manual_move",
        |runtime, server| {
            let mut old = resident(runtime);
            let (first, next, dock) = server.call(|s| {
                let (_, first) = head(s, 0);
                (first, tail(s, 0, &[first]), tail(s, 1, &[]))
            });
            rule(server, APP, Some(DOCK), true, false);
            let mut editor = pending(runtime, "Untitled", APP);
            editor.client.surface().commit();
            quiet(&mut editor);
            quiet(&mut old);
            server.call(move |s| {
                shown(s, 0, first);
                assert_eq!(tail(s, 0, &[first]), next);
                assert_eq!(tail(s, 1, &[]), dock);
                assert_eq!(pixel(s, 0, 100, 220), RED);
            });

            rule(server, APP, None, true, false);
            attach(&mut editor, 320, GREEN);
            old.expect(Event::KeyboardFocus(false));
            editor.expect(Event::KeyboardFocus(true));
            let left = editor.output();
            editor.expect(Event::OutputScale(left, 1));
            editor.expect(Event::PreferredScale(120));
            server.call(move |s| {
                shown(s, 0, next);
                tail(s, 0, &[first, next]);
                assert_eq!(pixel(s, 0, 100, 220), GREEN);
                receipt(s, PlacementOutput::Default, PlacementWorkspace::New, false);
            });

            // Drag to the only shelf chip on the second head. This must remain
            // the user's home even if a subsequent rule wants another new page.
            server.refresh(|s| {
                s.input(Motion(160., 240., 1));
                s.input(Key(SUPER, true, 2));
                s.input(Button(BTN_LEFT, true, 3));
            });
            server.input(Key(SUPER, false, 4));
            server.refresh(|s| s.input(Motion(696., 18., 5)));
            server.refresh(|s| s.input(Button(BTN_LEFT, false, 6)));
            let right = editor.output();
            editor.expect(Event::OutputScale(right, 2));
            editor.expect(Event::PreferredScale(180));
            editor.expect(Event::LeftOutput(left));
            rule(server, "renamed", None, true, false);
            editor.client.set_app_id("renamed");
            editor.client.shell().1.set_title("Saved".into());
            attach(&mut editor, 320, BLUE);
            key(server, &mut editor, 7);
            server.call(move |s| {
                shown(s, 1, dock);
                tail(s, 1, &[dock]);
                tail(s, 0, &[first]);
                assert_eq!(pixel(s, 1, 210, 350), BLUE);
                receipt(s, PlacementOutput::Default, PlacementWorkspace::New, false);
            });
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn title_and_case_miss_stays_a_miss_even_after_remap() {
    run(
        "placement::title_and_case_miss_stays_a_miss_even_after_remap",
        |runtime, server| {
            let _old = resident(runtime);
            rule(server, APP, None, true, false);
            let first = server.call(|s| head(s, 0).1);
            let mut app = pending(runtime, APP, "org.example.editor");
            attach(&mut app, 320, GREEN);
            app.expect(Event::KeyboardFocus(true));
            app.client.set_app_id(APP);
            attach(&mut app, 320, BLUE);
            server.call(move |s| {
                shown(s, 0, first);
                tail(s, 0, &[first]);
                assert_eq!(pixel(s, 0, 450, 220), BLUE);
                assert_eq!(s.focused_initial_placement(), None);
            });
            let root = app.client.surface();
            root.attach(None, 0, 0);
            root.commit();
            app.expect(Event::KeyboardFocus(false));
            app.sync();
            app.pending.clear();
            app.client.set_app_id(APP);
            app.client.surface().commit();
            app.configure(320, 480);
            assert!(app.client.ack_configure());
            attach(&mut app, 320, GREEN);
            app.expect(Event::KeyboardFocus(true));
            server.call(move |s| {
                shown(s, 0, first);
                tail(s, 0, &[first]);
                assert_eq!(pixel(s, 0, 450, 220), GREEN);
                assert_eq!(s.focused_initial_placement(), None);
            });
        },
    );
}

fn reveal(
    server: &Server,
    waiting: &mut Client,
    owner: &mut Client,
    head: usize,
    page: WorkspaceId,
    output: PlacementOutput,
) {
    quiet(waiting);
    key(server, owner, 10);
    server.input(Key(SUPER, true, 12));
    server.refresh(|s| s.input(Key(PAGE_DOWN, true, 13)));
    server.input(Key(PAGE_DOWN, false, 14));
    server.input(Key(SUPER, false, 15));
    owner.expect(Event::KeyboardFocus(false));
    waiting.expect(Event::KeyboardFocus(true));
    waiting.output();
    key(server, waiting, 16);
    server.call(move |s| {
        shown(s, head, page);
        assert_eq!(pixel(s, head, 120, 220), GREEN);
        receipt(s, output, PlacementWorkspace::New, false);
    });
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn pruned_return_to_empty_tail_allows_next_map() {
    run(
        "placement::pruned_return_to_empty_tail_allows_next_map",
        |runtime, server| {
            pruned_return(runtime, server, DOCK);
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn pruned_return_to_resident_keeps_focus_until_next_map() {
    run(
        "placement::pruned_return_to_resident_keeps_focus_until_next_map",
        |runtime, server| {
            pruned_return(runtime, server, "Yambaru-0");
        },
    );
}

fn pruned_return(runtime: &Path, server: &Server, output: &str) {
    fn page(s: &mut Session, code: u32, time: u32) {
        s.input(Key(SUPER, true, time));
        s.input(Key(code, true, time + 1));
        s.input(Key(code, false, time + 2));
        s.input(Key(SUPER, false, time + 3));
    }

    // Keep both tiled clients visible even when all three land on one page.
    rule(server, "resident", None, false, true);
    let mut old = resident(runtime);
    let (first, vacant, dock) = server.call(|s| {
        let first = head(s, 0).1;
        (first, tail(s, 0, &[first]), tail(s, 1, &[]))
    });
    server.refresh(|s| page(s, PAGE_DOWN, 1));
    old.expect(Event::KeyboardFocus(false));
    server.call(move |s| shown(s, 0, vacant));

    rule(server, APP, Some(output), false, false);
    let mut waiting = pending(runtime, "Late", APP);
    quiet(&mut waiting);
    let (provisional, replacement) = server.call(move |s| {
        let mut members = s.workspace_scene().unwrap().desktop().members(vacant);
        let only = members.next().unwrap();
        assert_eq!(members.next(), None);
        (only, tail(s, 0, &[first, vacant]))
    });
    server.refresh(|s| page(s, PAGE_UP, 5));
    old.expect(Event::KeyboardFocus(true));

    // One display-thread turn: flush the client's first buffer after the
    // shortcut but before dispatch can paint its destination. Dispatch
    // processes the queued wl_surface.commit before presenting either head.
    let (mut waiting, frame) = server.call(move |s| {
        shown(s, 0, first);
        let before = s.workspace_frame();
        page(s, PAGE_DOWN, 9);
        let (head, active) = head(s, 0);
        assert_eq!(active, vacant);
        assert_eq!(s.displayed_workspace(head).unwrap().0, first);
        let frame = waiting.client.commit_acked(320, 480, GREEN).unwrap();
        assert_eq!(s.workspace_frame(), before);
        (waiting, frame)
    });
    waiting.expect(Event::Frame(frame));
    let foreign = output == DOCK;
    let active = if foreign { replacement } else { first };
    server.call(move |s| {
        let desktop = s.workspace_scene().unwrap().desktop();
        assert_eq!(desktop.output(vacant), None);
        assert_eq!(tail(s, 0, &[first]), replacement);
        shown(s, 0, active);
        if foreign {
            assert_eq!(desktop.home(provisional), Some(dock));
            shown(s, 1, dock);
            assert_eq!(pixel(s, 1, 220, 350), GREEN);
        } else {
            assert_eq!(desktop.home(provisional), Some(first));
            assert_eq!(pixel(s, 0, 80, 220), GREEN);
            assert_eq!(pixel(s, 0, 260, 220), RED);
        }
    });
    quiet(&mut waiting);
    old.sync();
    let retained = old.client.keyboard_focus();

    // No intervening input: a reservation against the retired page would
    // block this ordinary map even though the new client is on screen.
    let mut fresh = pending(runtime, "Next", "next");
    attach(&mut fresh, 320, BLUE);
    server.call(move |s| {
        shown(s, 0, active);
        if foreign {
            assert_eq!(pixel(s, 0, 100, 220), BLUE);
        } else {
            // The float covers the middle of both tiles. Check the exposed
            // columns without prescribing which side the layout inserted on.
            let columns = [pixel(s, 0, 80, 220), pixel(s, 0, 530, 220)];
            assert!(
                matches!(columns, [BLUE, GREEN] | [GREEN, BLUE]),
                "{columns:?}"
            );
            assert_eq!(pixel(s, 0, 260, 220), RED);
        }
    });
    fresh.sync();
    assert_eq!(fresh.client.keyboard_focus(), Some(Surface::Toplevel));
    fresh.expect(Event::KeyboardFocus(true));
    key(server, &mut fresh, 13);
    quiet(&mut waiting);
    assert_eq!(retained, (!foreign).then_some(Surface::Toplevel));
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn delayed_launch_cannot_displace_a_new_focus_owner() {
    run(
        "placement::delayed_launch_cannot_displace_a_new_focus_owner",
        |runtime, server| {
            let _old = resident(runtime);
            rule(server, APP, None, true, false);
            let mut waiting = pending(runtime, "Delayed", APP);
            let mut owner = pending(runtime, "New owner", "other");
            attach(&mut owner, 320, BLUE);
            owner.expect(Event::KeyboardFocus(true));
            let (first, next) = server.call(|s| {
                let first = head(s, 0).1;
                (first, tail(s, 0, &[first]))
            });
            // Hidden surfaces need not get a frame callback. Wait for the
            // visible client to redraw instead, then inspect the real
            // presentation.
            waiting.client.commit_acked(320, 480, GREEN).unwrap();
            waiting.sync();
            attach(&mut owner, 320, BLUE);
            quiet(&mut owner);
            server.call(move |s| {
                shown(s, 0, first);
                tail(s, 0, &[first, next]);
                assert_eq!(pixel(s, 0, 450, 220), BLUE);
            });
            server.input(Motion(450., 220., 1));
            server.input(Button(BTN_LEFT, true, 2));
            server.input(Button(BTN_LEFT, false, 3));
            owner.left_button(true, 2);
            owner.left_button(false, 3);
            reveal(
                server,
                &mut waiting,
                &mut owner,
                0,
                next,
                PlacementOutput::Default,
            );
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn button_grab_keeps_both_edges_and_blocks_follow() {
    run(
        "placement::button_grab_keeps_both_edges_and_blocks_follow",
        |runtime, server| {
            let mut owner = resident(runtime);
            rule(server, APP, None, true, false);
            let (first, next) = server.call(|s| {
                let first = head(s, 0).1;
                (first, tail(s, 0, &[first]))
            });
            server.input(Motion(150., 220., 1));
            server.input(Button(BTN_LEFT, true, 2));
            owner.left_button(true, 2);
            let mut waiting = pending(runtime, "During click", APP);
            waiting.client.commit_acked(320, 480, GREEN).unwrap();
            waiting.sync();
            attach(&mut owner, 320, RED);
            server.call(move |s| {
                shown(s, 0, first);
                tail(s, 0, &[first, next]);
                assert_eq!(pixel(s, 0, 100, 220), RED);
            });
            server.input(Button(BTN_LEFT, false, 3));
            owner.left_button(false, 3);
            quiet(&mut owner);
            reveal(
                server,
                &mut waiting,
                &mut owner,
                0,
                next,
                PlacementOutput::Default,
            );
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn foreign_output_does_not_take_focus_or_reclaim_a_fallback() {
    run(
        "placement::foreign_output_does_not_take_focus_or_reclaim_a_fallback",
        |runtime, server| {
            let mut owner = resident(runtime);
            rule(server, APP, Some(DOCK), false, false);
            let mut fallback = pending(runtime, "Delayed dock", APP);
            let (old, _) = server.call(|s| head(s, 1));
            let withdrawn = fallback
                .client
                .outputs()
                .iter()
                .find_map(|(&global, info)| (info.scale == Some(2)).then_some(global))
                .unwrap();
            server.input(RemoveOutput(1));
            fallback.expect(Event::GlobalRemoved(withdrawn));
            attach(&mut fallback, 320, GREEN);
            fallback.expect(Event::KeyboardFocus(true));
            owner.expect(Event::KeyboardFocus(false));
            let left = fallback.output();
            fallback.expect(Event::OutputScale(left, 1));
            server.refresh(move |s| assert_ne!(s.workspace_replug(1).unwrap(), old));
            attach(&mut fallback, 320, GREEN);
            let mut dock = pending(runtime, "New dock", APP);
            attach(&mut dock, 320, BLUE);
            let right = dock.output();
            dock.expect(Event::OutputScale(right, 2));
            dock.expect(Event::PreferredScale(180));
            quiet(&mut dock);
            quiet(&mut fallback);
            assert!(!fallback.pending.contains(&Event::LeftOutput(left)));
            key(server, &mut fallback, 1);
            server.call(|s| {
                assert_eq!(pixel(s, 0, 450, 220), GREEN);
                assert_eq!(pixel(s, 1, 220, 350), BLUE);
                receipt(
                    s,
                    PlacementOutput::Unavailable,
                    PlacementWorkspace::Current,
                    false,
                );
            });
            // A fresh-page request for the other head must not silently change
            // its displayed workspace, even if the keyboard stays on this one.
            let (current, next) = server.call(|s| {
                let current = head(s, 1).1;
                (current, tail(s, 1, &[current]))
            });
            rule(server, APP, Some(DOCK), true, false);
            let mut waiting = pending(runtime, "Other page", APP);
            waiting.client.commit_acked(320, 480, GREEN).unwrap();
            waiting.sync();
            attach(&mut dock, 320, BLUE);
            quiet(&mut dock);
            quiet(&mut fallback);
            server.call(move |s| {
                shown(s, 1, current);
                tail(s, 1, &[current, next]);
                assert_eq!(pixel(s, 1, 220, 350), BLUE);
            });
            server.input(Motion(800., 220., 3));
            server.input(Button(BTN_LEFT, true, 4));
            server.input(Button(BTN_LEFT, false, 5));
            dock.left_button(true, 4);
            dock.left_button(false, 5);
            dock.expect(Event::KeyboardFocus(true));
            fallback.expect(Event::KeyboardFocus(false));
            server.call(|s| {
                receipt(
                    s,
                    PlacementOutput::Matched,
                    PlacementWorkspace::Current,
                    false,
                )
            });
            reveal(
                server,
                &mut waiting,
                &mut dock,
                1,
                next,
                PlacementOutput::Matched,
            );
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn reuse_empty_and_keep_matching_dialog_with_floating_parent() {
    run(
        "placement::reuse_empty_and_keep_matching_dialog_with_floating_parent",
        |runtime, server| {
            let page = server.call(|s| tail(s, 0, &[]));
            rule(server, APP, None, true, true);
            let mut app = pending(runtime, "Floating", APP);
            let frame = app.client.commit_acked(144, 108, GREEN).unwrap();
            app.expect(Event::Frame(frame));
            app.expect(Event::KeyboardFocus(true));
            server.call(move |s| {
                shown(s, 0, page);
                tail(s, 0, &[page]);
                receipt(
                    s,
                    PlacementOutput::Default,
                    PlacementWorkspace::ReusedEmpty,
                    true,
                );
                // Floating content is centered at its committed logical size,
                // not scaled up into the provisional 320x480 column.
                assert_ne!(pixel(s, 0, 247, 240), GREEN);
                assert_eq!(pixel(s, 0, 248, 240), GREEN);
                assert_eq!(pixel(s, 0, 391, 240), GREEN);
                assert_ne!(pixel(s, 0, 392, 240), GREEN);
                assert_eq!(pixel(s, 0, 300, 186), GREEN);
                assert_ne!(pixel(s, 0, 300, 294), GREEN);
            });
            server.input(Motion(100., 220., 1));
            server.input(Motion(264., 210., 2));
            app.expect(Event::PointerEnter { x: 16., y: 24. });
            rule(server, APP, Some(DOCK), true, false);
            let dialog = app.client.show_dialog(None, true, (80, 60), BLUE).unwrap();
            app.client
                .dialog_toplevel(dialog)
                .unwrap()
                .set_app_id(APP.into());
            app.expect(Event::Frame(dialog));
            app.sync();
            assert_eq!(app.client.keyboard_focus(), Some(Surface::Dialog(dialog)));
            key(server, &mut app, 3);
            server.call(move |s| {
                assert_eq!(pixel(s, 0, 320, 240), BLUE);
                assert_eq!(pixel(s, 0, 380, 240), GREEN);
                assert_eq!(s.workspace_scene().unwrap().desktop().windows().count(), 1);
                tail(s, 1, &[]);
                assert_eq!(s.focused_initial_placement(), None);
            });
            app.client.unset_modal(dialog).unwrap();
            app.client.dialog_toplevel(dialog).unwrap().set_parent(None);
            let frame = app.client.commit_acked(144, 108, GREEN).unwrap();
            app.expect(Event::Frame(frame));
            server.call(move |s| {
                assert_eq!(
                    s.workspace_scene().unwrap().desktop().members(page).count(),
                    2
                );
                tail(s, 1, &[]);
            });
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless desktop session"]
fn private_map_never_becomes_a_public_receipt() {
    run(
        "placement::private_map_never_becomes_a_public_receipt",
        |runtime, server| {
            let _old = resident(runtime);
            server.call(|s| {
                s.configure_graphics(GraphicsConfig {
                    private_apps: vec![APP.into()],
                    ..GraphicsConfig::default()
                })
                .unwrap()
            });
            rule(server, APP, None, true, false);
            let mut private = pending(runtime, "Private", APP);
            let next = server.call(|s| tail(s, 0, &[head(s, 0).1]));
            attach(&mut private, 320, GREEN);
            private.expect(Event::KeyboardFocus(true));
            server.call(move |s| {
                shown(s, 0, next);
                assert_eq!(pixel(s, 0, 100, 220), GREEN);
                assert_eq!(s.focused_initial_placement(), None);
                assert_eq!(s.initial_placement_owner(), None);
            });
            private.client.set_app_id("ordinary");
            attach(&mut private, 320, GREEN);
            key(server, &mut private, 1);
            server.call(|s| {
                assert_eq!(s.focused_initial_placement(), None);
                assert_eq!(s.initial_placement_owner(), None);
            });

            rule(server, "ordinary", None, true, false);
            let mut public = pending(runtime, "Public", "ordinary");
            attach(&mut public, 320, BLUE);
            public.expect(Event::KeyboardFocus(true));

            // Equal public receipts must not keep a queued sample eligible
            // across a change of owner, even when focus later returns.
            let owner = |s: &mut Session| {
                receipt(s, PlacementOutput::Default, PlacementWorkspace::New, false);
                s.initial_placement_owner().unwrap()
            };
            let (first, revision) = server.call(owner);
            let mut other = pending(runtime, "Public", "ordinary");
            attach(&mut other, 320, RED);
            public.expect(Event::KeyboardFocus(false));
            other.expect(Event::KeyboardFocus(true));
            assert_ne!(server.call(owner).0, first);
            server.input(Key(SUPER, true, 3));
            server.refresh(|s| s.input(Key(PAGE_UP, true, 4)));
            server.input(Key(PAGE_UP, false, 5));
            server.input(Key(SUPER, false, 6));
            other.expect(Event::KeyboardFocus(false));
            public.expect(Event::KeyboardFocus(true));
            let (returned, current) = server.call(owner);
            assert_eq!(returned, first);
            assert_ne!(current, revision);

            public.client.set_app_id(APP);
            attach(&mut public, 320, BLUE);
            key(server, &mut public, 7);
            server.call(|s| {
                assert_eq!(s.focused_initial_placement(), None);
                assert_eq!(s.initial_placement_owner(), None);
            });
        },
    );
}
