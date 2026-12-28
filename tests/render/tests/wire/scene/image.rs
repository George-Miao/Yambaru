use yambaru_color::Kind;
use yambaru_render::Target;

use super::Host;

// A malformed phase tuple cannot accidentally return a passing marker. The
// hook only changes RGB. The compositor supplies both fades and the mask.
pub(super) const HOOK: &str = r#"
fn window(pixel: vec4f, uv: vec2f, event: u32, progress: f32, seconds: f32,
          extent: vec2f, scale: f32, white: f32) -> vec3f {
    let mid = abs(progress - 0.5) < 0.001;
    let open = select(0.0, 0.125, all(vec3<bool>(event == 1u, mid, abs(seconds - 0.08) < 0.001)));
    let resize = select(0.0, 0.25, all(vec3<bool>(event == 2u, mid, abs(seconds - 0.1) < 0.001)));
    let close = select(0.0, 0.75, all(vec3<bool>(event == 3u, mid, abs(seconds - 0.07) < 0.001)));
    let stable = select(0.0, 0.75, all(vec3<bool>(event == 0u, progress == 1.0, seconds == 0.0)));
    return pixel.rgb * (open + resize + close + stable);
}
"#;

// Linear fractions of 203 nit white: open/close have half opacity.
// Each row is sRGB(f), ST 2084(203*f nits), sRGB(f/1.1). The last
// column accounts for the capture target's 10% highlight headroom.
pub(super) const BLACK: [u32; 3] = [0, 0, 0];
pub(super) const OPEN: [u32; 3] = [71, 326, 67]; // 1/16
pub(super) const RESIZE: [u32; 3] = [137, 452, 131]; // 1/4
pub(super) const CLOSE: [u32; 3] = [165, 492, 158]; // 3/8
pub(super) const STABLE: [u32; 3] = [225, 564, 215]; // 3/4

pub(super) struct Image {
    pub target: Target,
    head: usize,
    width: usize,
    pixels: Vec<u8>,
}

impl Image {
    pub fn read(host: &Host, head: usize) -> Self {
        let kind = [Kind::Sdr, Kind::Hdr10][head];
        let (target, pixels) = host.resolve(head, kind);
        let (width, height) = [(640, 480), (960, 720)][head];
        assert_eq!(pixels.len(), width * height * 4);
        Self {
            target,
            head,
            width,
            pixels,
        }
    }

    #[track_caller]
    pub fn check(&self, x: usize, y: usize, codes: [u32; 3]) {
        let column = x * self.width / 640;
        let row = y * self.width / 640;
        let i = 4 * (row * self.width + column);
        let bytes = self.pixels[i..i + 4].try_into().unwrap();
        let channels = if self.head == 1 {
            let packed = u32::from_le_bytes(bytes);
            assert_eq!(packed >> 30, 3);
            [0, 10, 20].map(|shift| (packed >> shift) & 1023u32)
        } else {
            [0, 1, 2].map(|i| u32::from(bytes[i]))
        };
        let code = codes[self.head];
        assert!(
            channels.iter().all(|v| v.abs_diff(code) <= 1),
            "{:?} at ({column},{row}): {channels:?}, expected {code}",
            self.target
        );
    }

    pub fn compare(&self, other: &Self) {
        assert_eq!(self.head, other.head);
        if let Some(i) = self
            .pixels
            .iter()
            .zip(&other.pixels)
            .position(|(a, b)| a != b)
        {
            let offset = i / 4 * 4;
            panic!(
                "partial {:?} differs from full {:?} at ({},{}), output {}",
                &other.pixels[offset..offset + 4],
                &self.pixels[offset..offset + 4],
                i / 4 % self.width,
                i / 4 / self.width,
                self.head
            );
        }
    }

    pub fn check_damage(&self, [left, top, right, bottom]: [i32; 4]) {
        // Include the old footprint and the shadow that reaches beyond it;
        // the right half of this head has never held window content.
        let width = self.width as i32;
        let scale = |v| v * width / 640;
        assert!(
            left < scale(80) && top < scale(60),
            "old shadow not repainted"
        );
        assert!(
            right > scale(320) && bottom > scale(420),
            "new shadow clipped"
        );
        assert!(right < width, "full repaint instead of partial damage");
    }

    pub fn check_full(&self, damage: [i32; 4]) {
        let width = self.width as i32;
        assert_eq!(damage, [0, 0, width, width * 3 / 4]);
    }
}

#[track_caller]
pub(super) fn capture(host: &Host, [_, _, expected]: [u32; 3]) {
    let pixels = host.capture();
    let i = 4 * (240 * 640 + 240);
    let rgb = &pixels[i..i + 3];
    assert!(
        rgb.iter().all(|&v| u32::from(v).abs_diff(expected) <= 1),
        "capture at (240,240): {rgb:?}, expected {expected}"
    );
}
