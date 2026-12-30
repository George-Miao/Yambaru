use std::path::Path;

use wayland_protocols::xdg::shell::client::xdg_surface;
use yambaru::TestInput::{Button, Key, Motion, Pad, RemoveOutput, Resize};
use yambaru_harness::{ClientEvent as Event, Clock, Surface, XdgClient};

use super::support::{BTN_LEFT, Client};
use super::{DISPLAY, Input, ipc};

pub(super) fn run(runtime: &Path, input: &Input, subscription: &ipc::Subscription) {
    let mut a = Client::new(runtime, "A");
    let first = a.present(640, 480);
    let left = a.output();
    a.expect(Event::OutputScale(left, 1));
    a.expect(Event::PreferredScale(120));
    a.expect(Event::KeyboardFocus(true));

    // B's initial configure remains unacknowledged. A popup can draw, but a
    // synchronized child of A cannot latch until the next commit of A itself.
    let mut b = Client::new(runtime, "B");
    input.send(Motion(81., 81., 1));
    a.client.lock_pointer().unwrap();
    a.expect(Event::Locked(true));
    input.send(Button(BTN_LEFT, true, 2));
    a.left_button(true, 2);
    a.sync();
    a.pending
        .retain(|event| !matches!(event, Event::Motion { .. } | Event::PointerFocus(_)));
    let (sibling_a, sibling_b, popup) = a.client.show_children().unwrap();
    a.expect(Event::PopupConfigured {
        x: 65,
        y: 69,
        width: 32,
        height: 24,
    });
    a.expect(Event::Frame(popup));
    a.sync();
    // A plain seat uses Smithay's click grab, not a projected workspace
    // grab. The one-shot remains active until a real change of recipient.
    assert!(!a.pending.iter().any(|e| matches!(
        e,
        Event::Motion { .. } | Event::PointerFocus(_) | Event::Locked(false)
    )));
    input.send(Button(BTN_LEFT, false, 3));
    a.left_button(false, 3);
    a.expect(Event::Locked(false));
    a.expect(Event::PointerFocus(Some(Surface::Popup)));
    a.client.dismiss_popup().unwrap();
    a.expect(Event::PointerFocus(Some(Surface::Toplevel)));
    a.expect(Event::Released(popup));
    for id in [sibling_a, sibling_b] {
        assert!(!a.pending.contains(&Event::Frame(id)));
    }
    let next = a.present(640, 480);
    a.expect(Event::Frame(sibling_a));
    a.expect(Event::Frame(sibling_b));
    a.expect(Event::Released(first));
    input.send(Motion(5.0, 5.0, 5));
    a.expect(Event::PointerFocus(Some(Surface::ChildA)));
    for target in [Surface::ChildB, Surface::ChildA] {
        a.client.raise_child(target).unwrap();
        a.expect(Event::PointerFocus(Some(target)));
    }

    let initial = b.present(640, 480);
    let right = b.output();
    assert_ne!(left, right);
    b.expect(Event::OutputScale(right, 2));
    b.expect(Event::PreferredScale(180));
    b.expect(Event::KeyboardFocus(true));
    a.expect(Event::KeyboardFocus(false));
    input.send(Motion(740.0, 150.0, 9));
    b.expect(Event::PointerFocus(Some(Surface::Toplevel)));
    b.expect(Event::PointerEnter { x: 100.0, y: 150.0 });
    input.send(Motion(760.0, 160.0, 10));
    b.expect(Event::Motion { x: 120.0, y: 160.0 });

    // Delay B's resize ACK across a keyboard focus transfer and redraw of A.
    input.send(Resize(360, 280));
    b.configure(360, 280);
    // The future right edge still belongs to B until the resized buffer
    // commits.
    const EDGE: f64 = 640.0 + 360.0;
    input.send(Motion(EDGE, 140.0, 11));
    b.expect(Event::Motion { x: 360.0, y: 140.0 });
    input.send(Motion(160.0, 140.0, 12));
    b.expect(Event::PointerFocus(None));
    input.send(Button(BTN_LEFT, true, 13));
    input.send(Button(BTN_LEFT, false, 14));
    a.expect(Event::KeyboardFocus(true));
    b.expect(Event::KeyboardFocus(false));
    a.left_button(true, 13);
    a.left_button(false, 14);
    input.send(Resize(400, 320));
    a.configure(400, 320);
    a.present(400, 320);
    a.expect(Event::Released(next));
    let resized = b.present(360, 280);
    b.expect(Event::Released(initial));

    // The resized hit box must end at logical x = 640 + 360, even at 150%.
    input.send(Motion(EDGE - 1.0, 140.0, 15));
    b.expect(Event::PointerFocus(Some(Surface::Toplevel)));
    input.send(Motion(EDGE, 140.0, 16));
    b.expect(Event::PointerFocus(None));
    input.send(Motion(160.0, 140.0, 17));
    a.sync();
    let (x, y) = (180.0, 160.0);
    input.send(Motion(x, y, 18));
    a.expect(Event::Motion { x, y });
    ipc::under_load(runtime, subscription, || {
        pad_motion(&mut a, input, (x, y));
        // Request another frame immediately after the first callback, forcing
        // the paced deadline to fire even if no more input arrives.
        let paced = a.present(400, 320);
        a.present(400, 320);
        a.expect(Event::Released(paced));
    });
    b.sync();
    assert!(
        !b.pending
            .iter()
            .any(|e| matches!(e, Event::Relative { .. } | Event::Button { .. }))
    );

    // Destruction of the locked window must restore focus to the survivor.
    a.close(input);
    b.expect(Event::KeyboardFocus(true));
    b.sync();
    input.send(RemoveOutput(1));
    b.expect(Event::LeftOutput(right));
    b.expect(Event::GlobalRemoved(right));
    b.expect(Event::EnteredOutput(left));
    b.expect(Event::PreferredScale(120));
    b.present(360, 280);
    b.expect(Event::Released(resized));
    input.send(Motion(100.0, 100.0, 30));
    input.send(Motion(105.0, 110.0, 31));
    b.expect(Event::Motion { x: 105.0, y: 110.0 });
    const KEY_A: u32 = 30;
    for (down, stamp) in [(true, 32), (false, 33)] {
        input.send(Key(KEY_A, down, stamp));
        let event = b.take("key A", |event| matches!(event, Event::Key { .. }));
        assert!(
            matches!(event, Event::Key { key: KEY_A, pressed, time, .. } if (pressed, time) == (down, stamp)),
            "{event:?}"
        );
    }
    b.close(input);

    // Match the protocol error, not merely an EOF or a dead compositor.
    let error = XdgClient::initial_buffer_error(&runtime.join(DISPLAY)).unwrap();
    assert_eq!(error.0, "xdg_surface");
    assert_eq!(error.1, xdg_surface::Error::UnconfiguredBuffer as u32);
}

fn pad_motion(client: &mut Client, input: &Input, origin: (f64, f64)) {
    let mut clock = Clock::default();
    let start = (1 << 32) + 123;
    client
        .pending
        .retain(|event| !matches!(event, Event::Motion { .. }));
    // Independent golden displacements at 40 counts/mm. Wayland fixed
    // arguments are signed 24.8, so compare within one representable unit.
    for (time, expected) in [
        (start, (3.433616812, -4.578155749)),
        (start + 10_000, (10.168223718, -13.557631624)),
    ] {
        if time != start {
            client.client.lock_pointer().unwrap();
            client.expect(Event::Locked(true));
            client
                .pending
                .retain(|event| !matches!(event, Event::Motion { .. }));
        }
        clock.advance_to(time).unwrap();
        input.send(Pad {
            time_us: clock.now_us(),
            dx: 30.48,
            dy: -40.64,
        });
        let Event::Relative {
            time_us,
            delta,
            unaccelerated,
        } = client.take("relative motion", |event| {
            matches!(event, Event::Relative { .. })
        })
        else {
            unreachable!()
        };
        assert_eq!(time_us, time);
        for (got, want) in [(unaccelerated, (30.48, -40.64)), (delta, expected)] {
            assert!((got.0 - want.0).abs() <= 1.0 / 256.0, "{got:?} vs {want:?}");
            assert!((got.1 - want.1).abs() <= 1.0 / 256.0, "{got:?} vs {want:?}");
        }
        client.sync();
        let mut motions = client.pending.iter().filter_map(|event| match event {
            Event::Motion { x, y } => Some((*x, *y)),
            _ => None,
        });
        if time == start {
            let (x, y) = motions.next().expect("missing unlocked motion");
            assert!((x - origin.0 - expected.0).abs() <= 1.0 / 256.0, "x = {x}");
            assert!((y - origin.1 - expected.1).abs() <= 1.0 / 256.0, "y = {y}");
        }
        assert_eq!(motions.next(), None, "unexpected absolute motion");
        assert!(!client.pending.contains(&Event::Locked(false)));
    }
}
