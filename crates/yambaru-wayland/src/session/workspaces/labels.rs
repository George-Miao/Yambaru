//! Workspace sessions read two physical glyph sheets once, before dispatch.
//! Both use the same sorted scalar index, so escaping and truncation agree.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::{env, slice};

use smithay::reexports::pixman::{Color, FormatCode, Image, Operation, Solid};
use smithay::utils::{Physical, Rectangle};

const COLUMNS: usize = 64;
const ELLIPSIS: char = '…';

type Sheet = Image<'static, 'static>;

pub(super) struct Labels {
    keys: Vec<char>,
    small: Sheet,
    large: Sheet,
    white: Solid<'static>,
}

#[derive(Clone, Copy)]
pub(super) struct Font<'a> {
    keys: &'a [char],
    sheet: &'a Sheet,
    white: &'a Solid<'static>,
    width: i32,
    height: i32,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid workspace label atlas")
}

fn sheet(input: &mut impl Read, count: usize, width: usize, height: usize) -> io::Result<Sheet> {
    let image = Image::new(
        FormatCode::A4,
        width * COLUMNS,
        height * count.div_ceil(COLUMNS),
        true,
    )
    .map_err(io::Error::other)?;
    let stride = image.stride();
    // SAFETY: This fresh, zeroed Pixman image exclusively owns stride * height
    // initialized bytes. No compositor operations occur while filling them.
    let pixels =
        unsafe { slice::from_raw_parts_mut(image.data().cast::<u8>(), stride * image.height()) };
    input.read_exact(pixels)?;
    // Every indexed scalar except the leading space must be drawable.
    for slot in 0..count {
        let start = slot / COLUMNS * height * stride + slot % COLUMNS * width / 2;
        let ink = (0..height).any(|y| {
            let offset = start + y * stride;
            pixels[offset..offset + width / 2].iter().any(|&b| b != 0)
        });
        if ink != (slot != 0) {
            return Err(invalid());
        }
    }
    Ok(image)
}

fn atlas() -> io::Result<PathBuf> {
    option_env!("YAMBARU_LABEL_ATLAS")
        .map(PathBuf::from)
        .or_else(|| env::var_os("YAMBARU_LABEL_ATLAS").map(PathBuf::from))
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "workspace labels require YAMBARU_LABEL_ATLAS",
            )
        })
}

impl Labels {
    pub(super) fn new() -> io::Result<Self> {
        let path = atlas()?;
        let load = || {
            let file = File::options()
                .read(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
                .open(&path)?;
            if !file.metadata()?.is_file() {
                return Err(invalid());
            }
            Self::read(BufReader::new(file))
        };
        load().map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("workspace labels {}: {e}", path.display()),
            )
        })
    }

    fn read(mut input: impl BufRead) -> io::Result<Self> {
        // The version fixes cell dimensions and Pixman A4 packing. A bounded
        // text header carries the scalar index and the original font notice.
        let mut header = Vec::new();
        input.by_ref().take(64 * 1024).read_until(0, &mut header)?;
        let (index, notice) = str::from_utf8(&header)
            .ok()
            .and_then(|s| s.strip_prefix("Yambaru Labels 1\n"))
            .and_then(|s| s.strip_suffix('\0'))
            .and_then(|s| s.split_once('\n'))
            .ok_or_else(invalid)?;
        if !notice.contains("Bitstream Vera Fonts Copyright")
            || !notice.contains("Permission is hereby granted")
        {
            return Err(invalid());
        }
        let mut keys = Vec::new();
        for key in index.split_ascii_whitespace() {
            let c = u32::from_str_radix(key, 16)
                .ok()
                .and_then(char::from_u32)
                .ok_or_else(invalid)?;
            if keys.len() >= 4096 || keys.last().is_some_and(|&last| last >= c) {
                return Err(invalid());
            }
            keys.push(c);
        }
        if !keys.iter().copied().take(95).eq(' '..='~') || keys.binary_search(&ELLIPSIS).is_err() {
            return Err(invalid());
        }
        let small = sheet(&mut input, keys.len(), 8, 18)?;
        let large = sheet(&mut input, keys.len(), 12, 27)?;
        if !input.fill_buf()?.is_empty() {
            return Err(invalid());
        }
        let white = Solid::new(Color::from_u32(u32::MAX)).map_err(io::Error::other)?;
        Ok(Self {
            keys,
            small,
            large,
            white,
        })
    }

    pub(super) fn font(&self, scale: f64) -> Font<'_> {
        let (sheet, width, height) = if scale < 1.25 {
            (&self.small, 8, 18)
        } else {
            (&self.large, 12, 27)
        };
        Font {
            keys: &self.keys,
            sheet,
            white: &self.white,
            width,
            height,
        }
    }
}

fn ascii(c: char) -> i32 {
    c as i32 - ' ' as i32
}

pub(super) struct Glyph {
    mask: (i32, i32),
    location: (i32, i32),
    height: i32,
}

impl Font<'_> {
    pub(super) fn height(self) -> i32 {
        self.height
    }

    fn slot(self, c: char) -> Option<i32> {
        if (' '..='~').contains(&c) {
            return Some(ascii(c));
        }
        self.keys.binary_search(&c).ok().map(|i| i as i32)
    }

    pub(super) fn width(self, text: &str) -> i32 {
        text.chars().fold(0i32, |total, c| {
            let cells = self
                .slot(c)
                .map_or_else(|| c.escape_unicode().len() as i32, |_| 1);
            total.saturating_add(cells * self.width)
        })
    }

    pub(super) fn paint(
        self,
        image: &mut Image<'_, '_>,
        bounds: Rectangle<i32, Physical>,
        text: &str,
    ) {
        self.layout(bounds, text, |glyph| self.draw(image, glyph, [0, 0]));
    }

    pub(super) fn draw(self, image: &mut Image<'_, '_>, glyph: Glyph, [x, y]: [i32; 2]) {
        image.composite32(
            Operation::Over,
            self.white,
            Some(self.sheet),
            (0, 0),
            glyph.mask,
            (glyph.location.0 - x, glyph.location.1 - y),
            (self.width, glyph.height),
        );
    }

    pub(super) fn layout(
        self,
        bounds: Rectangle<i32, Physical>,
        text: &str,
        mut emit: impl FnMut(Glyph),
    ) {
        let mut left = bounds.size.w / self.width;
        let h = self.height.min(bounds.size.h);
        if left <= 0 || h <= 0 {
            return;
        }
        let mut x = bounds.loc.x;
        let y = bounds.loc.y.saturating_add((bounds.size.h - h) / 2);
        let mut draw = |slot: i32| {
            let sx = slot % COLUMNS as i32 * self.width;
            let sy = slot / COLUMNS as i32 * self.height + (self.height - h) / 2;
            emit(Glyph {
                mask: (sx, sy),
                location: (x, y),
                height: h,
            });
            x = x.saturating_add(self.width);
        };
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            let slot = self.slot(c);
            left -= slot.map_or_else(|| c.escape_unicode().len() as i32, |_| 1);
            // An escape is one indivisible display unit, even when truncated.
            if left < 0 || (left == 0 && chars.peek().is_some()) {
                draw(self.slot(ELLIPSIS).expect("validated ellipsis"));
                break;
            }
            if let Some(slot) = slot {
                draw(slot);
            } else {
                for digit in c.escape_unicode() {
                    draw(ascii(digit));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: usize = 160;
    const H: usize = 48;

    fn paint(font: Font<'_>, text: &str, x: i32, y: i32, width: i32, height: i32) -> Vec<u32> {
        let mut pixels = vec![0xff102030; W * H];
        let mut image =
            Image::from_slice_mut(FormatCode::X8R8G8B8, W, H, &mut pixels, W * 4, false).unwrap();
        font.paint(
            &mut image,
            Rectangle::new((x, y).into(), (width, height).into()),
            text,
        );
        drop(image);
        pixels
    }

    #[test]
    fn escape_and_ellipsis_keep_whole_scalars() {
        let labels = Labels::new().unwrap();
        for (scale, cell, height) in [(1., 8, 18), (1.5, 12, 27)] {
            let font = labels.font(scale);
            assert_eq!(font.height(), height);
            let draw = |s, w| paint(font, s, 0, 0, w, height);
            assert_eq!(font.width("α日"), 9 * cell);
            assert_eq!(draw("α日", 9 * cell), draw("α\\u{65e5}", 9 * cell));
            assert_ne!(draw("α日", 9 * cell), draw("α月", 9 * cell));
            assert_eq!(draw("α日", 8 * cell), draw("α…", 8 * cell));
            assert_eq!(draw("αβγ", 2 * cell), draw("α…", 2 * cell));
            assert_ne!(draw("αβ", 2 * cell), draw("α…", 2 * cell));
            assert_ne!(draw("A", cell), draw("a", cell));
            assert_eq!(draw("A", cell - 1), draw("", cell));
        }
    }

    #[test]
    fn clipping_preserves_ink_coordinates_and_badge_padding() {
        let labels = Labels::new().unwrap();
        for scale in [1., 1.5] {
            let font = labels.font(scale);
            let (w, h) = (font.width("AB"), font.height());
            let full = paint(font, "AB", 0, 0, w, h);
            let inset = paint(font, "AB", 9, 7, w, h + 8);
            let clipped = paint(font, "AB", -3, -2, w, h - 4);
            assert!(full.iter().any(|&p| p & 0xffffff != 0x102030));
            for y in 0..H {
                for x in 0..W {
                    let reference = |x: usize, y: usize| {
                        if x < w as usize && y < h as usize {
                            full[y * W + x]
                        } else {
                            0xff102030
                        }
                    };
                    assert_eq!(
                        inset[y * W + x],
                        reference(x.wrapping_sub(9), y.wrapping_sub(11))
                    );
                    let pixel = if y + 6 < h as usize {
                        reference(x + 3, y + 4)
                    } else {
                        0xff102030
                    };
                    assert_eq!(clipped[y * W + x], pixel);
                }
            }
        }
    }

    #[test]
    fn rejects_incomplete_or_inconsistent_assets_at_bind() {
        let mut bytes = std::fs::read(atlas().unwrap()).unwrap();
        assert!(Labels::read(&bytes[..bytes.len() - 1]).is_err());
        let index = bytes.iter().position(|&c| c == b'\n').unwrap() + 1;
        bytes[index + 1] = b'1';
        assert!(Labels::read(bytes.as_slice()).is_err());
        assert!(Labels::read(&[b' '; 65536][..]).is_err());
    }
}
