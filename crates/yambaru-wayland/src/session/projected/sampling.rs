//! Smithay Pixman expands its `src` to whole texels. Instead of re-rounding
//! the destination, use exactly representable scale steps and correct the
//! remaining whole-texel phase with disjoint, destination-local damage.

use std::ops::Range;

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::surface::{
    WaylandSurfaceRenderElement, WaylandSurfaceTexture,
};
use smithay::backend::renderer::element::{Element, RenderElement};
use smithay::backend::renderer::pixman::{PixmanError, PixmanFrame, PixmanRenderer, PixmanTexture};
use smithay::backend::renderer::{ExportMem, Frame, ImportMem, Texture};
use smithay::utils::{Buffer, Physical, Rectangle, Transform};

use super::{Pixels, Raster};

struct Phase {
    origin: i32,
    spans: Vec<Range<i32>>,
}

struct Axis {
    // Exact raw row/column indices, shared by the two rendering strategies.
    indices: Vec<usize>,
    grid: Option<Grid>,
}

struct Grid {
    src: i32,
    dst: i32,
    shift: i32,
    phases: Vec<Phase>,
}

impl Axis {
    fn new(
        source: Range<f64>,
        full: Range<f64>,
        visible: Range<i32>,
        reversed: bool,
        extent: i32,
    ) -> Self {
        let length = source.end - source.start;
        let width = full.end - full.start;
        let mut indices: Vec<usize> = visible
            .clone()
            .map(|i| {
                // Multiply before dividing to preserve exact texel boundary
                // ties.
                let center = source.start + (f64::from(i) + 0.5 - full.start) * length / width;
                if reversed {
                    center.ceil() as usize - 1
                } else {
                    center as usize
                }
            })
            .collect();
        let grid = Grid::fit(&indices, length / width, visible, reversed, extent);
        if reversed {
            for i in &mut indices {
                *i = extent as usize - 1 - *i;
            }
        }
        Self { indices, grid }
    }
}

impl Grid {
    fn spans(&self) -> usize {
        self.phases.iter().map(|p| p.spans.len()).sum()
    }

    fn fit(
        indices: &[usize],
        step: f64,
        visible: Range<i32>,
        reversed: bool,
        extent: i32,
    ) -> Option<Self> {
        let count = visible.end - visible.start;
        // A power-of-two denominator keeps the slope exact in 16.16. Bias
        // toward the selected side of an exact tie; avoid even integral slopes
        // because they put Pixman's centers directly on the texel boundary.
        let mut dst = 16384;
        while step * f64::from(dst) > 16384. && dst / 2 >= count {
            dst /= 2;
        }
        let span = step * f64::from(dst);
        if span > 32767. || count > dst {
            return None;
        }
        let mut src = if reversed { span.floor() } else { span.ceil() } as i32;
        if src % (2 * dst) == 0 {
            src += if reversed && src > 0 { -1 } else { 1 };
        }
        // A common translation t must give the requested index at every
        // center, i.e. index <= t + (i + 1/2) * slope < index + 1. Prefer any
        // exact phase to the nearest approximation, especially at ties.
        let slope = f64::from(src) / f64::from(dst);
        let mut lo = f64::NEG_INFINITY;
        let mut hi = f64::INFINITY;
        for (i, &index) in indices.iter().enumerate() {
            let lower = index as f64 - (i as f64 + 0.5) * slope;
            lo = lo.max(lower);
            hi = hi.min(lower + 1.);
        }
        let mut best = f64::INFINITY;
        let mut shift = 0;
        for d in 0..=(dst - count).min(256) {
            let phase = f64::from(d) * slope;
            if (lo - phase).ceil() + phase < hi {
                shift = d;
                break;
            }
            let mid = (lo + hi) * 0.5 - phase;
            let error = (mid - mid.round()).abs();
            if error < best {
                best = error;
                shift = d;
            }
        }
        // Over this interval |step - slope| <= 1 / dst, so the difference
        // between the integer texel indices takes at most three values.
        let mut phases: Vec<Phase> = Vec::new();
        for (i, &index) in indices.iter().enumerate() {
            let i = i as i32;
            let coarse = ((2 * (i + shift) + 1) * src) / (2 * dst);
            let origin = index as i32 - coarse;
            let phase = match phases.iter_mut().find(|p| p.origin == origin) {
                Some(phase) => phase,
                None => {
                    phases.push(Phase {
                        origin,
                        spans: Vec::new(),
                    });
                    phases.last_mut().unwrap()
                }
            };
            match phase.spans.last_mut() {
                Some(span) if span.end == i + shift => span.end += 1,
                _ => phase.spans.push(i + shift..i + shift + 1),
            }
        }
        // Preflight every phase before painting any of them. Smithay applies
        // destination translation, scale, reflection, then the source offset;
        // each intermediate translation must also fit signed 16.16.
        let translation = -f64::from(visible.start - shift) * slope;
        let reflected = if reversed {
            f64::from(src) - translation
        } else {
            translation
        };
        let fits = |v: f64| (-32768. ..32768.).contains(&v);
        if !fits(translation)
            || !fits(reflected)
            || phases.iter().any(|phase| {
                let origin = if reversed {
                    extent - phase.origin - src
                } else {
                    phase.origin
                };
                !fits(f64::from(origin)) || !fits(reflected + f64::from(origin))
            })
        {
            return None;
        }
        Some(Self {
            src,
            dst,
            shift,
            phases,
        })
    }
}

impl Raster {
    pub(in crate::session) fn paint(
        &self,
        element: &WaylandSurfaceRenderElement<PixmanRenderer>,
        frame: &mut PixmanFrame<'_, '_>,
        transform: Transform,
        src: Rectangle<f64, Physical>,
    ) -> Result<(), PixmanError> {
        let area = self.visible;
        let WaylandSurfaceTexture::Texture(texture) = element.texture() else {
            return element.draw(
                frame,
                element.src(),
                area,
                &[Rectangle::from_size(area.size)],
                &[],
            );
        };
        // Pixman silently skips composites of images reaching INT16_MAX
        // on either axis, even if the damage only samples the first texel.
        let size = texture.size();
        if size.w >= i32::from(i16::MAX) || size.h >= i32::from(i16::MAX) {
            return Err(PixmanError::Unsupported);
        }
        let step = src.size / self.full.size;
        let offset = area.loc.to_f64() - self.full.loc;
        let start = src.loc + offset.upscale(step);
        if transform == Transform::Normal && step.x == 1. && step.y == 1. {
            let source = Rectangle::new(
                ((start.x + 0.5).floor(), (start.y + 0.5).floor()).into(),
                (f64::from(area.size.w), f64::from(area.size.h)).into(),
            );
            return frame.render_texture_from_to(
                texture,
                source,
                area,
                &[Rectangle::from_size(area.size)],
                &[],
                transform,
                element.alpha(),
            );
        }
        let reversed_x = matches!(
            transform,
            Transform::_180 | Transform::_270 | Transform::Flipped | Transform::Flipped90
        );
        let reversed_y = matches!(
            transform,
            Transform::_90 | Transform::_180 | Transform::Flipped90 | Transform::Flipped180
        );
        let buffer = transform.transform_size(size);
        let x = Axis::new(
            src.loc.x..src.loc.x + src.size.w,
            self.full.loc.x..self.full.loc.x + self.full.size.w,
            area.loc.x..area.loc.x + area.size.w,
            reversed_x,
            buffer.w,
        );
        let y = Axis::new(
            src.loc.y..src.loc.y + src.size.h,
            self.full.loc.y..self.full.loc.y + self.full.size.h,
            area.loc.y..area.loc.y + area.size.h,
            reversed_y,
            buffer.h,
        );
        // Disjoint clipping is cheap only while the joint damage list fits
        // the visible axes. Never materialize a checkerboard of tiny boxes.
        let grids = x
            .grid
            .as_ref()
            .zip(y.grid.as_ref())
            .filter(|(gx, gy)| gx.spans() * gy.spans() <= x.indices.len() + y.indices.len());
        let Some((x, y)) = grids else {
            let transpose = matches!(
                transform,
                Transform::_90 | Transform::_270 | Transform::Flipped90 | Transform::Flipped270
            );
            return self.paint_bands(
                frame,
                texture,
                element.alpha(),
                x.indices,
                &y.indices,
                transpose,
            );
        };
        let dst = Rectangle::new(
            (area.loc.x - x.shift, area.loc.y - y.shift).into(),
            (x.dst, y.dst).into(),
        );
        let mut damage: Vec<Pixels> = Vec::new();
        for row in &y.phases {
            for col in &x.phases {
                let rect = Rectangle::<i32, Buffer>::new(
                    (col.origin, row.origin).into(),
                    (x.src, y.src).into(),
                );
                let rect = transform.transform_rect_in(rect, &buffer).to_f64();
                let mut flush = |damage: &mut Vec<Pixels>| {
                    frame.render_texture_from_to(
                        texture,
                        rect,
                        dst,
                        damage,
                        &[],
                        transform.invert(),
                        element.alpha(),
                    )?;
                    damage.clear();
                    Ok::<_, PixmanError>(())
                };
                for h in &row.spans {
                    for w in &col.spans {
                        damage.push(Rectangle::new(
                            (w.start, h.start).into(),
                            (w.end - w.start, h.end - h.start).into(),
                        ));
                        if damage.len() == 256 {
                            flush(&mut damage)?;
                        }
                    }
                }
                if !damage.is_empty() {
                    flush(&mut damage)?;
                }
            }
        }
        Ok(())
    }

    /// Sample difficult phases in strips. Smithay Pixman renderers share a
    /// texture context; use its guarded export, never client memory. At most
    /// one read per distinct source line and one composite per 16 output rows.
    fn paint_bands(
        &self,
        frame: &mut PixmanFrame<'_, '_>,
        texture: &PixmanTexture,
        alpha: f32,
        mut columns: Vec<usize>,
        rows: &[usize],
        transpose: bool,
    ) -> Result<(), PixmanError> {
        const HEIGHT: usize = 16;
        let mut sampler = PixmanRenderer::new()?;
        let first = columns[0];
        let last = columns[columns.len() - 1];
        let start = first.min(last);
        let length = (first.abs_diff(last) + 1) as i32;
        for col in &mut columns {
            *col -= start;
        }
        let width = columns.len();
        let mut pixels = vec![[0_u8; 4]; width * HEIGHT.min(rows.len())];
        let mut previous = None;
        for (band, lines) in rows.chunks(HEIGHT).enumerate() {
            for (i, &line) in lines.iter().enumerate() {
                let offset = i * width;
                if previous == Some(line) {
                    let from = if i == 0 { pixels.len() } else { offset };
                    pixels.copy_within(from - width..from, offset);
                    continue;
                }
                let region = if transpose {
                    Rectangle::new((line as i32, start as i32).into(), (1, length).into())
                } else {
                    Rectangle::new((start as i32, line as i32).into(), (length, 1).into())
                };
                let source = sampler.copy_texture(texture, region, Fourcc::Argb8888)?;
                let (texels, _) = sampler.map_texture(&source)?.as_chunks::<4>();
                for (out, &col) in pixels[offset..offset + width].iter_mut().zip(&columns) {
                    *out = texels[col];
                }
                previous = Some(line);
            }
            let strip = sampler.import_memory(
                pixels[..width * lines.len()].as_flattened(),
                Fourcc::Argb8888,
                (width as i32, lines.len() as i32).into(),
                false,
            )?;
            let mut dst = self.visible;
            dst.loc.y += (band * HEIGHT) as i32;
            dst.size.h = lines.len() as i32;
            frame.render_texture_from_to(
                &strip,
                Rectangle::from_size(strip.size().to_f64()),
                dst,
                &[Rectangle::from_size(dst.size)],
                &[],
                Transform::Normal,
                alpha,
            )?;
        }
        Ok(())
    }
}
