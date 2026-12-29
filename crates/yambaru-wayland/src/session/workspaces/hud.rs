//! Display-only workspace decorations. Record atlas coordinates, never client
//! buffers or borrowed labels. The final crop stays out of the input receipt.

use std::rc::Rc;
use std::{io, slice};

use smithay::reexports::pixman::{Box32, Color, FormatCode, Image, Operation};
use smithay::utils::{Physical, Rectangle};

use super::super::projected;
use super::labels::{Font, Glyph};

type Sheet = Image<'static, 'static>;

/// Output-local physical pixels, premultiplied encoded ARGB8888. The upload
/// borrows the allocation directly; the image is immutable once exported.
#[derive(Clone)]
pub(in crate::session) struct Hud {
    pub origin: [i32; 2],
    pub size: [u32; 2],
    pub stride: u32,
    image: Rc<Sheet>,
}

impl Hud {
    pub fn pixels(&self) -> &[u8] {
        let len = self.image.stride() * self.image.height();
        // SAFETY: `finish` allocates a zeroed, owned A8R8G8B8 image. All
        // drawing is complete and the returned slice borrows that image.
        unsafe { slice::from_raw_parts(self.image.data().cast(), len) }
    }

    pub(super) fn blend(&self, image: &mut Sheet) -> io::Result<()> {
        projected::overlay(image, &self.image, self.origin.into())
    }
}

impl PartialEq for Hud {
    fn eq(&self, other: &Self) -> bool {
        self.origin == other.origin
            && self.size == other.size
            && (Rc::ptr_eq(&self.image, &other.image) || self.pixels() == other.pixels())
    }
}

impl Eq for Hud {}

enum Draw {
    Fill(Operation, Color, Box32),
    Glyph(Glyph),
}

/// Existing unstyled Pixman targets can draw directly. Both styled targets
/// use the same crop, translated only after snapping and output clipping.
pub(super) struct Canvas<'a> {
    direct: Option<&'a mut Sheet>,
    width: i32,
    height: i32,
    bounds: Option<Box32>,
    draws: Vec<Draw>,
}

impl<'a> Canvas<'a> {
    pub fn direct(image: &'a mut Sheet) -> Self {
        let mut canvas = Self::record(image.width() as i32, image.height() as i32);
        canvas.direct = Some(image);
        canvas
    }

    pub fn record(width: i32, height: i32) -> Self {
        Self {
            direct: None,
            width,
            height,
            bounds: None,
            draws: Vec::new(),
        }
    }

    pub fn fill<const N: usize>(
        &mut self,
        op: Operation,
        color: Color,
        mut boxes: [Box32; N],
    ) -> io::Result<()> {
        // The Pixman solid fill fast path requires pre-clipped boxes.
        let mut visible = 0;
        for mut b in boxes {
            b.x1 = b.x1.max(0);
            b.y1 = b.y1.max(0);
            b.x2 = b.x2.min(self.width);
            b.y2 = b.y2.min(self.height);
            if b.x1 >= b.x2 || b.y1 >= b.y2 {
                continue;
            }
            if self.direct.is_some() {
                boxes[visible] = b;
                visible += 1;
            } else {
                let bounds = self.bounds.get_or_insert(b);
                bounds.x1 = bounds.x1.min(b.x1);
                bounds.y1 = bounds.y1.min(b.y1);
                bounds.x2 = bounds.x2.max(b.x2);
                bounds.y2 = bounds.y2.max(b.y2);
                self.draws.push(Draw::Fill(op, color, b));
            }
        }
        if visible > 0
            && let Some(image) = &mut self.direct
        {
            image
                .fill_boxes(op, color, &boxes[..visible])
                .map_err(io::Error::other)?;
        }
        Ok(())
    }

    pub fn text(&mut self, font: Font<'_>, line: Rectangle<i32, Physical>, text: &str) {
        // All glyphs are inset in a filled chip, so none extend the crop.
        if let Some(image) = &mut self.direct {
            font.paint(image, line, text);
        } else {
            font.layout(line, text, |glyph| self.draws.push(Draw::Glyph(glyph)));
        }
    }

    pub fn finish(self, font: Font<'_>) -> io::Result<Option<Hud>> {
        let Some(bounds) = self.bounds else {
            return Ok(None);
        };
        let origin = [bounds.x1, bounds.y1];
        let width = (bounds.x2 - bounds.x1) as usize;
        let height = (bounds.y2 - bounds.y1) as usize;
        let mut image =
            Image::new(FormatCode::A8R8G8B8, width, height, true).map_err(io::Error::other)?;
        for draw in self.draws {
            match draw {
                Draw::Fill(op, color, mut b) => {
                    b.x1 -= bounds.x1;
                    b.x2 -= bounds.x1;
                    b.y1 -= bounds.y1;
                    b.y2 -= bounds.y1;
                    image
                        .fill_boxes(op, color, &[b])
                        .map_err(io::Error::other)?;
                }
                Draw::Glyph(glyph) => font.draw(&mut image, glyph, origin),
            }
        }
        Ok(Some(Hud {
            origin,
            size: [width as u32, height as u32],
            stride: image.stride() as u32,
            image: Rc::new(image),
        }))
    }
}
