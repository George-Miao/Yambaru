use std::path::Path;
use std::process::Command;

use yambaru::TestInput::{Button, Key, Motion};
use yambaru_core::control::Grab;
use yambaru_harness::{ClientEvent as Event, Surface};

use super::common::{BTN_LEFT, Client, isolated};
use super::{BLUE, GREEN, RED, Server, attach, pixel, reset, server, window};

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn nested_modal_routing() {
    isolated(
        "modal::nested_modal_routing",
        |_, exe| Command::new(exe),
        |runtime| server::run(runtime, |server| routing(runtime, server)),
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn modal_parent_withdrawal() {
    isolated(
        "modal::modal_parent_withdrawal",
        |_, exe| Command::new(exe),
        |runtime| server::run(runtime, |server| withdrawal(runtime, server)),
    );
}

fn family(runtime: &Path, server: &Server) -> (Client, u64, u64) {
    let mut app = window(runtime, server, 0, "Parent", RED);
    app.expect(Event::KeyboardFocus(true));
    let parent = app
        .client
        .show_dialog(None, true, (200, 160), GREEN)
        .unwrap();
    app.expect(Event::Frame(parent));
    app.sync();
    assert_eq!(app.client.keyboard_focus(), Some(Surface::Dialog(parent)));
    let leaf = app
        .client
        .show_dialog(Some(parent), true, (80, 80), BLUE)
        .unwrap();
    app.expect(Event::Frame(leaf));
    reset(&mut app);
    assert_eq!(app.client.keyboard_focus(), Some(Surface::Dialog(leaf)));
    server.call(|s| {
        assert_eq!(pixel(s, 0, 30, 240), RED);
        assert_eq!(pixel(s, 0, 90, 240), GREEN);
        assert_eq!(pixel(s, 0, 160, 240), BLUE);
        assert_eq!(s.workspace_scene().unwrap().desktop().windows().count(), 1);
    });
    (app, parent, leaf)
}

fn keyboard(server: &Server, app: &mut Client, focus: Surface, start: u32) {
    for (down, stamp) in [(true, start), (false, start + 1)] {
        server.input(Key(30, down, stamp));
        let Event::Key {
            key, pressed, time, ..
        } = app.take("modal key", |event| matches!(event, Event::Key { .. }))
        else {
            unreachable!()
        };
        assert_eq!((key, pressed, time), (30, down, stamp));
        assert_eq!(app.client.keyboard_focus(), Some(focus));
    }
}

fn no_input(app: &mut Client) {
    app.sync();
    assert!(
        !app.pending.iter().any(|event| matches!(
            event,
            Event::Button { .. } | Event::Key { .. } | Event::KeyboardFocus(_)
        )),
        "extra input: {:?}",
        app.pending
    );
}

fn blocked(server: &Server, app: &mut Client, x: f64, leaf: u64, time: u32) {
    server.input(Motion(x, 240., time));
    server.input(Button(BTN_LEFT, true, time + 1));
    server.input(Button(BTN_LEFT, false, time + 2));
    keyboard(server, app, Surface::Dialog(leaf), time + 3);
    no_input(app);
}

fn click(server: &Server, app: &mut Client, x: f64, surface: Surface, stamp: u32) {
    // A redraw can already have retargeted the stationary pointer. Leave
    // this output first so the next motion must identify its recipient.
    server.input(Motion(800., 240., stamp));
    reset(app);
    let old_focus = app.client.keyboard_focus();
    server.input(Motion(x, 240., stamp));
    app.expect(Event::PointerFocus(Some(surface)));
    for (down, time) in [(true, stamp + 1), (false, stamp + 2)] {
        server.input(Button(BTN_LEFT, down, time));
        app.left_button(down, time);
    }
    if old_focus != Some(surface) {
        if old_focus.is_some() {
            app.expect(Event::KeyboardFocus(false));
        }
        app.expect(Event::KeyboardFocus(true));
    }
    keyboard(server, app, surface, stamp + 3);
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn foreign_modal_precedes_shell_drag() {
    isolated(
        "modal::foreign_modal_precedes_shell_drag",
        |_, exe| Command::new(exe),
        |runtime| server::run(runtime, |server| foreign_modal(runtime, server)),
    );
}

fn foreign_modal(runtime: &Path, server: &Server) {
    const SUPER: u32 = 125;
    let (mut app, _, leaf) = family(runtime, server);
    let mut other = window(runtime, server, 0, "Unrelated", GREEN);
    click(server, &mut other, 490., Surface::Toplevel, 1);
    reset(&mut app);
    server.input(Motion(160., 240., 6));
    app.expect(Event::PointerFocus(Some(Surface::Dialog(leaf))));
    app.expect(Event::PointerEnter { x: 40., y: 40. });
    assert_eq!(app.client.keyboard_focus(), None);
    other.sync();
    assert_eq!(other.client.keyboard_focus(), Some(Surface::Toplevel));

    let owners = || {
        server.call(|s| {
            let scene = s.workspace_scene().unwrap();
            let mut windows = scene.desktop().windows();
            [(); 2].map(|()| scene.control().owner(windows.next().unwrap()).unwrap())
        })
    };
    let before = owners();
    server.input(Key(SUPER, true, 7));
    server.input(Button(BTN_LEFT, true, 8));
    app.left_button(true, 8);
    app.expect(Event::KeyboardFocus(true));
    assert_eq!(app.client.keyboard_focus(), Some(Surface::Dialog(leaf)));
    other.expect(Event::KeyboardFocus(false));
    server.refresh(|s| s.input(Motion(610., 240., 9)));
    server.call(|s| {
        let grab = s.workspace_scene().unwrap().control().grab().unwrap();
        assert_eq!(grab.kind(), Grab::Pointer);
        assert_eq!(pixel(s, 0, 160, 240), BLUE);
    });
    server.input(Button(BTN_LEFT, false, 10));
    app.left_button(false, 10);
    server.input(Key(SUPER, false, 11));
    assert_eq!(owners(), before);
    server.call(|s| assert!(s.workspace_scene().unwrap().control().grab().is_none()));
    for client in [&mut app, &mut other] {
        client.sync();
        assert!(
            !client
                .pending
                .iter()
                .any(|event| matches!(event, Event::Button { .. }))
        );
    }
    click(server, &mut app, 160., Surface::Dialog(leaf), 12);
    no_input(&mut app);
    app.client.close().unwrap();
    other.client.close().unwrap();
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn focused_modal_disconnect() {
    isolated(
        "modal::focused_modal_disconnect",
        |_, exe| Command::new(exe),
        |runtime| server::run(runtime, |server| disconnect(runtime, server)),
    );
}

fn disconnect(runtime: &Path, server: &Server) {
    let (mut app, _, leaf) = family(runtime, server);
    let mut survivor = window(runtime, server, 0, "Survivor", GREEN);
    click(server, &mut survivor, 490., Surface::Toplevel, 1);
    click(server, &mut app, 160., Surface::Dialog(leaf), 6);
    survivor.expect(Event::KeyboardFocus(false));
    reset(&mut survivor);
    assert_eq!(survivor.client.keyboard_focus(), None);

    // No role destruction or final display sync: the seat must retire the
    // entire family without sending focus events to a dead connection.
    drop(app);
    survivor.expect(Event::KeyboardFocus(true));
    survivor.expect(Event::PointerFocus(Some(Surface::Toplevel)));
    keyboard(server, &mut survivor, Surface::Toplevel, 11);
    server.call(|s| {
        assert_eq!(s.workspace_scene().unwrap().desktop().windows().count(), 1);
        assert_eq!(pixel(s, 0, 140, 240), GREEN);
    });
    click(server, &mut survivor, 160., Surface::Toplevel, 13);
    no_input(&mut survivor);
    survivor.client.close().unwrap();
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn popup_keeps_grab_until_dismissed() {
    isolated(
        "modal::popup_keeps_grab_until_dismissed",
        |_, exe| Command::new(exe),
        |runtime| {
            server::run(runtime, |server| {
                popup(runtime, server, |app, _| {
                    app.client.dismiss_popup().unwrap();
                    attach(app, 320, RED);
                })
            })
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn outside_click_dismisses_popup_before_role_destruction() {
    isolated(
        "modal::outside_click_dismisses_popup_before_role_destruction",
        |_, exe| Command::new(exe),
        |runtime| {
            server::run(runtime, |server| {
                popup(runtime, server, |app, server| {
                    server.input(Motion(620., 420., 11));
                    app.expect(Event::PointerFocus(None));
                    assert_eq!(app.client.keyboard_focus(), Some(Surface::Popup));
                    // Dismiss by input alone. Keep the popup role until client
                    // teardown, even through the next click on the dialog.
                    server.refresh(|s| {
                        s.input(Button(BTN_LEFT, true, 12));
                        s.input(Button(BTN_LEFT, false, 13));
                    });
                })
            })
        },
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn outside_touch_never_restores_the_blocked_popup_parent() {
    use yambaru_wayland::native::Touch;

    super::run(
        "modal::outside_touch_never_restores_the_blocked_popup_parent",
        |runtime, server| {
            popup(runtime, server, |app, server| {
                server.call(|s| s.set_touch_capability(true));
                app.expect(Event::TouchCapability(true));
                app.sync();
                // The mouse is still over the popup. Only the physical touch
                // position decides dismissal. No transient key may leak to the
                // parent in this batch, before the modal's first receipt.
                server.refresh(|s| {
                    for phase in [
                        Touch::Down {
                            slot: 0,
                            position: (620. / 640., 420. / 480.),
                            time: 11,
                        },
                        Touch::Frame,
                        Touch::Up { slot: 0, time: 12 },
                        Touch::Frame,
                    ] {
                        s.workspace_touch(8, Some("Yambaru-0"), phase);
                    }
                    s.input(Key(30, true, 12));
                    s.input(Key(30, false, 13));
                });
                app.sync();
                assert!(!app.pending.iter().any(|ev| matches!(
                    ev,
                    Event::TouchDown { .. } | Event::TouchUp { .. } | Event::TouchFrame
                )));
            });
        },
    );
}

fn popup(runtime: &Path, server: &Server, dismiss: fn(&mut Client, &Server)) {
    let mut app = window(runtime, server, 0, "Popup family", RED);
    app.expect(Event::KeyboardFocus(true));
    let dialog = app.client.show_dialog(None, false, (80, 80), BLUE).unwrap();
    app.expect(Event::Frame(dialog));

    // Start outside the future popup. Its first enter must result from
    // motion after the initial button pair has already completed.
    server.input(Motion(110., 80., 1));
    app.expect(Event::PointerFocus(Some(Surface::Toplevel)));
    server.input(Button(BTN_LEFT, true, 2));
    let serial = app.left_button(true, 2);
    let (_, _, popup) = app.client.show_grabbed_children(serial).unwrap();
    app.expect(Event::Frame(popup));
    server.input(Button(BTN_LEFT, false, 3));
    app.left_button(false, 3);
    reset(&mut app);
    server.input(Motion(82., 80., 4));
    app.expect(Event::PointerFocus(Some(Surface::Popup)));
    keyboard(server, &mut app, Surface::Popup, 5);
    reset(&mut app);

    app.client.set_modal(dialog).unwrap();
    attach(&mut app, 320, RED);
    server.input(Key(30, true, 7));
    server.input(Key(30, false, 8));
    app.sync();
    assert_eq!(app.client.keyboard_focus(), Some(Surface::Popup));
    let keys = app.pending.iter().filter_map(|event| match *event {
        Event::Key {
            key, time, pressed, ..
        } => Some((key, time, pressed)),
        _ => None,
    });
    assert!(
        keys.eq([(30, 7, true), (30, 8, false)])
            && !app.pending.iter().any(|event| matches!(
                event,
                Event::PointerFocus(_) | Event::KeyboardFocus(_) | Event::Button { .. }
            )),
        "late modal interrupted the grabbed popup: {:?}",
        app.pending
    );
    app.pending.clear();
    for (down, time) in [(true, 9), (false, 10)] {
        server.input(Button(BTN_LEFT, down, time));
        app.left_button(down, time);
    }
    no_input(&mut app);
    assert!(
        !app.pending
            .iter()
            .any(|event| matches!(event, Event::PointerFocus(_))),
        "popup changed pointer recipient: {:?}",
        app.pending
    );

    // The popup must hand focus directly to the dialog. Looking only at
    // the final recipient would miss a transient enter on the blocked root.
    dismiss(&mut app, server);
    app.sync();
    let focus = app.pending.iter().filter_map(|event| match *event {
        Event::KeyboardFocus(entered) => Some(entered),
        _ => None,
    });
    assert!(
        focus.eq([false, true]),
        "indirect popup focus handoff: {:?}",
        app.pending
    );
    assert_eq!(app.client.keyboard_focus(), Some(Surface::Dialog(dialog)));
    app.pending
        .retain(|event| !matches!(event, Event::KeyboardFocus(_)));
    no_input(&mut app);
    keyboard(server, &mut app, Surface::Dialog(dialog), 14);
    blocked(server, &mut app, 70., dialog, 16);
    click(server, &mut app, 160., Surface::Dialog(dialog), 21);
    no_input(&mut app);
    app.client.close().unwrap();
}

fn routing(runtime: &Path, server: &Server) {
    let (mut app, parent, leaf) = family(runtime, server);
    blocked(server, &mut app, 30., leaf, 1);
    blocked(server, &mut app, 90., leaf, 6);
    click(server, &mut app, 160., Surface::Dialog(leaf), 11);
    app.expect(Event::PointerEnter { x: 40., y: 40. });
    no_input(&mut app);

    let missing = app
        .client
        .show_dialog(Some(u64::MAX), false, (240, 200), GREEN)
        .unwrap_err();
    assert_eq!(missing.to_string(), "unknown dialog");

    // A later nonmodal sibling is not part of the modal ancestry. Even
    // though it occupies the same center, it cannot take the leaf's seat.
    let sibling = app
        .client
        .show_dialog(None, false, (240, 200), [255, 255, 0])
        .unwrap();
    app.expect(Event::Frame(sibling));
    server.call(|s| {
        assert_eq!(pixel(s, 0, 48, 240), [255, 255, 0]);
        assert_eq!(pixel(s, 0, 140, 240), BLUE);
    });
    no_input(&mut app);
    blocked(server, &mut app, 48., leaf, 16);
    click(server, &mut app, 160., Surface::Dialog(leaf), 21);
    no_input(&mut app);
    app.client.unmap_dialog(sibling).unwrap();
    app.expect(Event::Released(sibling));
    app.client.unset_modal(leaf).unwrap();
    attach(&mut app, 320, RED);
    click(server, &mut app, 90., Surface::Dialog(parent), 26);
    blocked(server, &mut app, 30., parent, 31);
    app.client.unset_modal(parent).unwrap();
    attach(&mut app, 320, RED);
    // Both descendants are still mapped, but no longer block their root.
    click(server, &mut app, 30., Surface::Toplevel, 37);
    no_input(&mut app);
    app.client.close().unwrap();
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn modal_across_nonmodal_parent() {
    isolated(
        "modal::modal_across_nonmodal_parent",
        |_, exe| Command::new(exe),
        |runtime| server::run(runtime, |server| toggle(runtime, server)),
    );
}

fn toggle(runtime: &Path, server: &Server) {
    let mut app = window(runtime, server, 0, "Family", RED);
    app.expect(Event::KeyboardFocus(true));
    let outer = app
        .client
        .show_dialog(None, false, (240, 200), GREEN)
        .unwrap();
    app.expect(Event::Frame(outer));
    let middle = app
        .client
        .show_dialog(Some(outer), false, (144, 144), [255, 255, 0])
        .unwrap();
    app.expect(Event::Frame(middle));
    let inner = app
        .client
        .show_dialog(Some(middle), false, (80, 80), BLUE)
        .unwrap();
    app.expect(Event::Frame(inner));

    // Raise the ancestor first. Activation order and immediate-parent
    // checks must not outrank a modal descendant across a nonmodal link.
    click(server, &mut app, 70., Surface::Dialog(outer), 1);
    app.client.set_modal(outer).unwrap();
    attach(&mut app, 320, RED);
    keyboard(server, &mut app, Surface::Dialog(outer), 6);
    app.client.set_modal(inner).unwrap();
    attach(&mut app, 320, RED);
    keyboard(server, &mut app, Surface::Dialog(inner), 8);
    server.call(|s| assert_eq!(pixel(s, 0, 160, 240), BLUE));
    click(server, &mut app, 160., Surface::Dialog(inner), 10);
    app.client.unset_modal(inner).unwrap();
    attach(&mut app, 320, RED);
    keyboard(server, &mut app, Surface::Dialog(outer), 15);
    click(server, &mut app, 70., Surface::Dialog(outer), 17);
    no_input(&mut app);
    app.client.close().unwrap();
}

fn withdrawal(runtime: &Path, server: &Server) {
    let (mut app, parent, leaf) = family(runtime, server);
    // Unmapping the immediate parent promotes its modal child to the root.
    app.client.unmap_dialog(parent).unwrap();
    attach(&mut app, 320, RED);
    server.call(|s| {
        assert_eq!(pixel(s, 0, 90, 240), RED);
        assert_eq!(pixel(s, 0, 160, 240), BLUE);
        assert_eq!(s.workspace_scene().unwrap().desktop().windows().count(), 1);
    });
    blocked(server, &mut app, 30., leaf, 1);
    server.input(Motion(160., 240., 6));
    app.expect(Event::PointerFocus(Some(Surface::Dialog(leaf))));
    server.input(Button(BTN_LEFT, true, 7));
    app.left_button(true, 7);
    app.client.unmap_dialog(leaf).unwrap();
    attach(&mut app, 320, RED);
    server.call(|s| assert_eq!(pixel(s, 0, 140, 240), RED));
    server.input(Motion(30., 240., 8));
    server.input(Button(BTN_LEFT, false, 9));
    app.sync();
    assert!(
        !app.pending
            .iter()
            .any(|event| matches!(event, Event::Button { .. })),
        "orphaned release: {:?}",
        app.pending
    );
    // The loss must drain only the old pair, not the next independent one.
    server.input(Button(BTN_LEFT, true, 10));
    app.left_button(true, 10);
    server.input(Button(BTN_LEFT, false, 11));
    app.left_button(false, 11);
    keyboard(server, &mut app, Surface::Toplevel, 12);
    app.client.close().unwrap();
}
