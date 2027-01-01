use std::time::Duration;

use yambaru_core::Placement;
use yambaru_core::geometry::{Point, Rect, Size};
use yambaru_wayland::{SceneProfile, Session};

use super::{Client, Event, Server, head};

mod appearance;
mod input;
mod motion;
mod transitions;

fn scene(server: &Server, profile: SceneProfile) {
    server.call(move |s| {
        s.workspace_time(Duration::ZERO).unwrap();
        s.set_workspace_scene(profile).unwrap();
    });
}

// Absolute time since the initial bind. A clock update alone is not evidence
// of a presentation; require a confirmed headless frame before sampling it.
fn advance(server: &Server, ms: u64) {
    server.refresh(move |s| s.workspace_time(Duration::from_millis(ms)).unwrap());
}

fn owner(s: &Session, output: usize) -> Placement {
    let (_, workspace) = head(s, output);
    let mut members = s.workspace_scene().unwrap().desktop().members(workspace);
    let window = members.next().unwrap();
    assert_eq!(members.next(), None);
    Placement { window, workspace }
}

fn rect(x: i32, y: i32, width: u32, height: u32) -> Rect {
    Rect {
        origin: Point { x, y },
        size: Size::new(width, height).unwrap(),
    }
}

// These samples use saturated SHM primaries over an observed opaque desktop.
// Compare in linear light, not halfway between the two display byte values.
fn half(actual: [u8; 3], foreground: [u8; 3], backdrop: [u8; 3]) {
    let linear = |v: u8| {
        let channel = f64::from(v) / 255.;
        if channel <= 0.04045 {
            channel / 12.92
        } else {
            ((channel + 0.055) / 1.055).powf(2.4)
        }
    };
    for i in 0..3 {
        let expected = (linear(foreground[i]) + linear(backdrop[i])) / 2.;
        assert!(
            (linear(actual[i]) - expected).abs() < 0.007,
            "{actual:?} is not half of {foreground:?} over {backdrop:?}"
        );
    }
}

fn accept(app: &mut Client, w: i32, h: i32, color: [u8; 3]) -> u64 {
    app.configure(w, h);
    assert!(app.client.ack_configure());
    let id = app.client.commit_acked(w, h, color).unwrap();
    app.expect(Event::Frame(id));
    id
}
