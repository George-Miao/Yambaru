//! The software seat only advertises untagged 8-bit sRGB. All blend and
//! coverage operations are scalar weights in linear light. The same linear
//! primaries transform and diffuse white multiply every input and cancel at
//! the sRGB destination, so keep relative linear sRGB until the last store.

use std::io;
use std::sync::LazyLock;

use smithay::backend::renderer::Color32F;
use smithay::reexports::pixman::{Box32, FormatCode, Region32};
use yambaru_core::geometry::PixelRect;

use super::{Bitmap, Pixels};

pub(super) type Light = [f32; 4];

// Index by (alpha, encoded channel). Unpremultiply before transfer decoding,
// then premultiply in light. The zero-alpha row covers invalid hidden RGB too.
static DECODE: LazyLock<Vec<f32>> = LazyLock::new(|| {
    let mut table = vec![0.; 256 * 256];
    for (a, row) in table
        .as_chunks_mut::<256>()
        .0
        .iter_mut()
        .enumerate()
        .skip(1)
    {
        for (c, value) in row.iter_mut().enumerate() {
            let v = c.min(a) as f32 / a as f32;
            let light = if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            };
            *value = light * (a as f32 / 255.);
        }
    }
    table
});

// 16-bit indexing keeps the lookup error below 0.026 of an sRGB code in
// the steepest part of the curve. Every opaque byte round-trips exactly.
static ENCODE: LazyLock<Vec<u8>> = LazyLock::new(|| {
    (0..=65535)
        .map(|i| {
            let v = i as f32 / 65535.;
            let code = if v <= 0.0031308 {
                12.92 * v
            } else {
                1.055 * v.powf(1. / 2.4) - 0.055
            };
            (code * 255. + 0.5) as u8
        })
        .collect()
});

pub(super) fn decode(argb: u32) -> Light {
    let [a, r, g, b] = argb.to_be_bytes();
    let row = &DECODE[usize::from(a) * 256..];
    [
        row[r as usize],
        row[g as usize],
        row[b as usize],
        f32::from(a) / 255.,
    ]
}

pub(super) fn solid(color: Color32F) -> Light {
    let [r, g, b, a] = color.components().map(|v| (v * 255. + 0.5) as u8);
    decode(u32::from_be_bytes([a, r, g, b]))
}

fn encode([r, g, b, _]: Light) -> u32 {
    let lut = &*ENCODE;
    let channel = |v: f32| lut[(v * 65535. + 0.5) as u16 as usize];
    u32::from_be_bytes([255, channel(r), channel(g), channel(b)])
}

pub(super) fn over(dst: &mut Light, src: Light) {
    let through = 1. - src[3];
    for i in 0..4 {
        dst[i] = src[i] + dst[i] * through;
    }
}

// Only compositor-owned native 32-bit Pixman images reach this seam; Smithay
// guards access to the original SHM backing in Raster::paint.
fn row(image: &Bitmap, y: usize, width: usize) -> &[u32] {
    assert!(y < image.height() && width <= image.width());
    // SAFETY: The allocation has this many initialized pixels on row y.
    // No renderer is bound to this image while the row is borrowed.
    unsafe { std::slice::from_raw_parts(image.data().add(y * (image.stride() / 4)), width) }
}

fn row_mut(image: &mut Bitmap, y: usize) -> &mut [u32] {
    assert!(y < image.height());
    // SAFETY: The exclusive borrow covers this initialized, complete XRGB row.
    // The stride is in bytes and may exceed the visible width.
    unsafe {
        std::slice::from_raw_parts_mut(image.data().add(y * (image.stride() / 4)), image.width())
    }
}

pub(in crate::session) fn overlay(
    image: &mut Bitmap,
    hud: &Bitmap,
    at: (i32, i32),
) -> io::Result<()> {
    if !matches!(hud.format(), FormatCode::A8R8G8B8)
        || !matches!(image.format(), FormatCode::X8R8G8B8)
    {
        return Err(io::Error::other("expected ARGB foreground over XRGB head"));
    }
    let area = Pixels::new(at.into(), (hud.width() as i32, hud.height() as i32).into());
    let Some(visible) = screen(image).intersection(area) else {
        return Ok(());
    };
    let start = visible.loc - area.loc;
    for y in 0..visible.size.h {
        let src = &row(hud, (start.y + y) as usize, hud.width())[start.x as usize..];
        let dst = &mut row_mut(image, (visible.loc.y + y) as usize)[visible.loc.x as usize..];
        for (out, &pixel) in dst.iter_mut().zip(src) {
            match pixel >> 24 {
                0 => continue,
                255 => *out = pixel,
                _ => {
                    let mut bg = decode(*out | 0xff000000);
                    over(&mut bg, decode(pixel));
                    *out = encode(bg);
                }
            }
        }
    }
    Ok(())
}

pub(super) fn screen(image: &Bitmap) -> Pixels {
    Pixels::from_size((image.width() as i32, image.height() as i32).into())
}

// Pixman normalizes all clips in one batch. Pack disjoint rectangles into a
// single allocation, not an allocation per box or their bounding rectangle.
pub(super) struct Repaint {
    region: Region32,
    pixels: Vec<Light>,
}

impl Repaint {
    pub fn damaged(
        damage: &[PixelRect],
        full: Pixels,
        extra: &[Pixels],
        fill: Light,
    ) -> io::Result<Self> {
        let ordinary = damage.iter().filter_map(|&r| super::cropped(r, full));
        Self::regions(ordinary.chain(extra.iter().copied()), fill)
    }

    pub fn regions(areas: impl Iterator<Item = Pixels>, fill: Light) -> io::Result<Self> {
        let boxes: Vec<_> = areas
            .map(|r| Box32 {
                x1: r.loc.x,
                y1: r.loc.y,
                x2: r.loc.x + r.size.w,
                y2: r.loc.y + r.size.h,
            })
            .collect();
        let region = Region32::init_rects(&boxes);
        if !boxes.is_empty() && !region.is_non_empty() {
            return Err(io::Error::other("could not normalize scene damage"));
        }
        let len = region.rectangles().iter().map(count).sum();
        Ok(Self {
            region,
            pixels: filled(len, fill)?,
        })
    }

    pub fn single(Plane { area, pixels }: Plane) -> Self {
        let region = Region32::init_rect(
            area.loc.x,
            area.loc.y,
            area.size.w as u32,
            area.size.h as u32,
        );
        Self { region, pixels }
    }

    pub fn planes(&mut self) -> impl Iterator<Item = Plane<&mut [Light]>> {
        let mut rest = self.pixels.as_mut_slice();
        self.region.rectangles().iter().map(move |r| Plane {
            area: Pixels::from_extremities((r.x1, r.y1), (r.x2, r.y2)),
            pixels: rest.split_off_mut(..count(r)).expect("packed damage"),
        })
    }

    pub fn store(&mut self, image: &mut Bitmap) {
        for plane in self.planes() {
            plane.store(image);
        }
    }
}

fn count(r: &Box32) -> usize {
    (r.x2 - r.x1) as usize * (r.y2 - r.y1) as usize
}

fn filled(len: usize, fill: Light) -> io::Result<Vec<Light>> {
    let mut pixels = Vec::new();
    pixels.try_reserve_exact(len).map_err(io::Error::other)?;
    pixels.resize(len, fill);
    Ok(pixels)
}

pub(super) struct Plane<T = Vec<Light>> {
    pub area: Pixels,
    pub pixels: T,
}

impl Plane {
    pub fn new(area: Pixels, fill: Light) -> io::Result<Self> {
        let len = area.size.w as usize * area.size.h as usize;
        Ok(Self {
            area,
            pixels: filled(len, fill)?,
        })
    }
}

impl<T: AsMut<[Light]> + AsRef<[Light]>> Plane<T> {
    pub fn row(&mut self, x: i32, y: i32, width: i32) -> &mut [Light] {
        let offset = (y - self.area.loc.y) as usize * self.area.size.w as usize
            + (x - self.area.loc.x) as usize;
        &mut self.pixels.as_mut()[offset..offset + width as usize]
    }

    pub fn sample(&self, x: i32, y: i32) -> Light {
        if !self.area.contains((x, y)) {
            return [0.; 4];
        }
        let offset = (y - self.area.loc.y) as usize * self.area.size.w as usize
            + (x - self.area.loc.x) as usize;
        self.pixels.as_ref()[offset]
    }

    pub fn blend(&mut self, scratch: &Bitmap, area: Pixels) {
        for y in 0..area.size.h {
            let src = row(scratch, y as usize, area.size.w as usize);
            let dst = self.row(area.loc.x, area.loc.y + y, area.size.w);
            for (out, &argb) in dst.iter_mut().zip(src) {
                if argb >= 0xff000000 {
                    *out = decode(argb);
                } else if argb >= 0x01000000 {
                    over(out, decode(argb));
                }
            }
        }
    }

    pub fn load(&mut self, image: &Bitmap) {
        let x = self.area.loc.x as usize;
        let width = self.area.size.w as usize;
        for (y, dst) in self.pixels.as_mut().chunks_exact_mut(width).enumerate() {
            let src = &row(image, self.area.loc.y as usize + y, x + width)[x..];
            for (out, &pixel) in dst.iter_mut().zip(src) {
                *out = decode(pixel | 0xff000000);
            }
        }
    }

    pub fn store(&self, image: &mut Bitmap) {
        let x = self.area.loc.x as usize;
        let width = self.area.size.w as usize;
        for (y, src) in self.pixels.as_ref().chunks_exact(width).enumerate() {
            let dst = &mut row_mut(image, self.area.loc.y as usize + y)[x..x + width];
            for (out, &v) in dst.iter_mut().zip(src) {
                *out = encode(v);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{decode, encode, over};

    #[test]
    fn sparse_translucent_damage_skips_the_gap_and_blends_overlap_once() {
        use super::{Bitmap, FormatCode, PixelRect, Repaint, row, screen};

        let mut target = Bitmap::new(FormatCode::X8R8G8B8, 240, 180, true).unwrap();
        let corners = [
            PixelRect {
                left: 228,
                top: 168,
                right: 242,
                bottom: 180,
            },
            PixelRect {
                left: -3,
                top: -2,
                right: 8,
                bottom: 12,
            },
            PixelRect {
                left: 4,
                top: 0,
                right: 12,
                bottom: 12,
            },
        ];
        let mut damage =
            Repaint::damaged(&corners, screen(&target), &[], decode(0xff000000)).unwrap();
        let mut resolved = 0;
        for plane in damage.planes() {
            resolved += plane.pixels.len();
            for dst in plane.pixels {
                over(dst, decode(0x80808080));
            }
        }
        assert_eq!(resolved, 288);
        damage.store(&mut target);
        for (x, y) in [(0, 0), (5, 1), (11, 11), (239, 179)] {
            assert_eq!(row(&target, y, 240)[x], 0xffbcbcbc);
        }
        assert_eq!(row(&target, 90, 240)[120], 0);
    }

    #[test]
    fn preserves_opaque_codes_and_ignores_transparent_rgb() {
        for v in 0..=255 {
            let pixel = u32::from_be_bytes([255, v, 255 - v, v ^ 127]);
            let mut light = decode(pixel);
            over(&mut light, decode(0x00ffffff));
            assert_eq!(encode(light), pixel);
        }
    }

    #[test]
    fn blends_half_white_over_black_before_output_encoding() {
        let mut black = decode(0xff000000);
        over(&mut black, decode(0x80808080));
        assert_eq!(encode(black), 0xffbcbcbc);
        let mut extended = [4., -0.5, 2., 1.];
        over(&mut extended, [0., 0., 0., 0.5]);
        assert_eq!(extended, [2., -0.25, 1., 1.]);
    }
}
