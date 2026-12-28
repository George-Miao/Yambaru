use std::array::from_fn;
use std::f32::consts::FRAC_PI_2;

use yambaru_render::effects::Panel;

use super::*;

const SIZE: [u32; 2] = [17, 9];
const CAPTURE: Destination = Destination::Capture;

// The left four columns are the editor. Two non-overlapping private
// placements cross the panel edge, so both raw and blurred samples matter.
fn placement(x: u32, y: u32) -> Option<usize> {
    match (x, y) {
        (5..=7, 0..=6) => Some(0),
        (12..=14, 0..=6) => Some(1),
        _ => None,
    }
}

fn highlight(x: u32, y: u32, changed: bool) -> u32 {
    if changed && placement(x, y).is_some() {
        520
    } else if x < 10 {
        668
    } else {
        769
    }
}

struct Scene {
    video: Texture,
    private: Texture,
    transient: Texture,
}

impl Scene {
    fn new(gpu: &Renderer, changed: bool) -> Self {
        // Every protected pixel changes, including the backing HDR pixels
        // visible through both surfaces on a display but never in a capture.
        let pixels: [_; 13 * 9] = from_fn(|i| {
            let code = highlight(i as u32 % 13 + 4, i as u32 / 13, changed);
            ar30([code; 3], 3)
        });
        let solid = |pixel| upload(gpu, Format::Argb8888, [3, 7], &[pixel; 21]);
        let (private, transient) = if changed {
            (solid([0, 255, 0, 255]), solid([255, 0, 255, 255]))
        } else {
            (solid([0, 0, 255, 255]), solid([255, 0, 0, 255]))
        };
        Self {
            video: upload(gpu, Format::Xrgb2101010, [13, 9], &pixels),
            private,
            transient,
        }
    }

    fn draws<'a>(&'a self, editor: &'a Texture) -> [Draw<'a>; 4] {
        let mut video = Draw::new(&self.video, [4, 0]);
        video.color = Color::PQ;
        let mut parent = Draw::new(&self.private, [5, 0]);
        parent.privacy.private = true;
        parent.opacity = 0.5;
        let mut child = Draw::new(&self.transient, [12, 0]);
        child.privacy.parent = Some(2);
        child.opacity = 0.25;
        [Draw::new(editor, [0, 0]), video, parent, child]
    }
}

fn backdrop(hidden: bool, changed: bool) -> impl Fn(u32, u32) -> Light {
    let neutral = |y| Light {
        nits: [y; 3],
        transmittance: 0.0,
    };
    let colors = if changed {
        [[0.0, 1.0, 0.0], [1.0, 0.0, 1.0]]
    } else {
        [[1.0, 0.0, 0.0], [0.0, 0.0, 1.0]]
    };
    let private: [Light; 2] =
        from_fn(|i| Light::decode(Source::Untagged, Alpha::Straight, colors[i], [0.5, 0.25][i]));
    move |x, y| {
        if x < 4 {
            return neutral(WHITE);
        }
        let signal = f64::from(highlight(x, y, changed)) / 1023.0;
        let video = neutral(crate::oracle::pq_nits(signal));
        match placement(x, y) {
            None => video,
            Some(_) if hidden => neutral(0.0),
            Some(i) => private[i].over(video),
        }
    }
}

// Integrate the footprint directly at scene resolution. A half-resolution
// box followed by a tent spans six samples per axis. Clamp blocks first,
// then replicate the last pixel of an odd row or column.
fn glass(scene: impl Fn(u32, u32) -> Light, opacity: f64) -> impl Fn(u32, u32) -> Light {
    let taps = |p: u32, size: u32| {
        [1.0, 1.0, 2.0, 2.0, 1.0, 1.0]
            .into_iter()
            .enumerate()
            .map(move |(i, weight)| {
                let block = (p / 2 + i as u32 / 2).saturating_sub(1).min((size - 1) / 2);
                ((2 * block + i as u32 % 2).min(size - 1), weight / 8.0)
            })
    };
    move |x, y| {
        if x < 4 || y == 0 {
            return scene(x, y);
        }
        let mut sum = [0.0; 3];
        for (j, wy) in taps(y, SIZE[1]) {
            for (i, wx) in taps(x, SIZE[0]) {
                for (v, channel) in sum.iter_mut().zip(scene(i, j).nits) {
                    *v += channel * wx * wy;
                }
            }
        }
        let tint = [0.16, 0.24, 0.40];
        Light {
            nits: from_fn(|i| sum[i] * (1.0 - opacity) + WHITE * tint[i] * opacity),
            transmittance: 0.0,
        }
    }
}

fn render(gpu: &mut Renderer, draws: &[Draw<'_>], dest: Destination, animated: bool) -> Frame {
    let panel = Panel {
        origin: [4, 1],
        size: [13, 8],
        seconds: if animated { FRAC_PI_2 } else { 0.0 },
        progress: if animated { 1.0 } else { 0.0 },
    };
    ready(
        gpu.panel(plan(SIZE, draws), target(dest), SEED, panel)
            .unwrap(),
    )
}

fn identical(a: &Frame, b: &Frame, dest: Destination) {
    let [first, second] = [a, b].map(|f| (bytes(f, dest), f.pixels().unwrap().unwrap()));
    let len = (SIZE[0] * SIZE[1]) as usize;
    for (packed, linear) in [first, second] {
        assert_eq!(packed.len(), len);
        assert_eq!(linear.len(), len);
    }
    for i in 0..len {
        let (x, y) = (i % SIZE[0] as usize, i / SIZE[0] as usize);
        assert_eq!(first.0[i], second.0[i], "{dest:?} ({x},{y}) packed");
        assert_eq!(first.1[i], second.1[i], "{dest:?} ({x},{y}) linear");
    }
}

#[test]
#[ignore = "requires isolated validated Lavapipe"]
fn redact_before_blur_and_keep_display_passes_independent() {
    let mut gpu = renderer();
    let editor = upload(&gpu, Format::Xrgb8888, SIZE, &[[255; 4]; 17 * 9]);
    let original = Scene::new(&gpu, false);
    let changed = Scene::new(&gpu, true);
    let a = original.draws(&editor);
    let b = changed.draws(&editor);
    let mut permitted = a;
    permitted[2].privacy.private = false;

    // Start unrestricted to catch accidental reuse of a prior blur after
    // privacy changes. The child is protected only by its parent link.
    let open = render(&mut gpu, &permitted, CAPTURE, false);
    check(&open, CAPTURE, SIZE, 4, glass(backdrop(false, false), 0.2));
    let mut previous = None;
    for (animated, opacity) in [(false, 0.2), (true, 0.35)] {
        let hdr = render(&mut gpu, &a, Destination::Hdr, animated);
        let sdr = render(&mut gpu, &a, Destination::Display, animated);
        let capture = render(&mut gpu, &a, CAPTURE, animated);
        check(
            &capture,
            CAPTURE,
            SIZE,
            4,
            glass(backdrop(true, false), opacity),
        );
        assert_ne!(bytes(&capture, CAPTURE), bytes(&open, CAPTURE));
        if let Some(old) = previous {
            assert_ne!(bytes(&capture, CAPTURE), bytes(&old, CAPTURE));
        }
        for (dest, before) in [(Destination::Hdr, hdr), (Destination::Display, sdr)] {
            check(
                &before,
                dest,
                SIZE,
                4,
                glass(backdrop(false, false), opacity),
            );
            let after = render(&mut gpu, &a, dest, animated);
            identical(&before, &after, dest);
            let visible = render(&mut gpu, &b, dest, animated);
            check(
                &visible,
                dest,
                SIZE,
                4,
                glass(backdrop(false, true), opacity),
            );
            assert_ne!(bytes(&before, dest), bytes(&visible, dest));
        }
        let redacted = render(&mut gpu, &b, CAPTURE, animated);
        identical(&capture, &redacted, CAPTURE);
        previous = Some(capture);
    }
    identical(
        &open,
        &render(&mut gpu, &permitted, CAPTURE, false),
        CAPTURE,
    );
}

#[test]
#[ignore = "requires isolated validated Lavapipe"]
fn opening_hdr_keeps_the_untagged_editor_stable() {
    let mut gpu = renderer();
    let editor = upload(&gpu, Format::Xrgb8888, SIZE, &[[255; 4]; 17 * 9]);
    let mixed = Scene::new(&gpu, false);
    let draws = mixed.draws(&editor);
    for dest in TARGETS {
        let before = render(&mut gpu, &draws[..1], dest, true);
        let after = render(&mut gpu, &draws[..2], dest, true);
        let old = bytes(&before, dest);
        let new = bytes(&after, dest);
        for row in 0..9 {
            for x in 0..4 {
                let i = row * 17 + x;
                for (a, b) in unpack(&old[i], dest).into_iter().zip(unpack(&new[i], dest)) {
                    assert!(a.abs_diff(b) <= 1, "{dest:?} editor ({x},{row}) {a} -> {b}");
                }
            }
        }
        assert_ne!(&old[4..17], &new[4..17]);
        if dest == Destination::Hdr {
            let mid = unpack(&new[4], dest);
            let high = unpack(&new[16], dest);
            assert!(mid.into_iter().all(|v| v.abs_diff(668) <= 1));
            assert!(high.into_iter().all(|v| v.abs_diff(769) <= 1));
        }
    }
}
