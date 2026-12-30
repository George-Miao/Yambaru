//! A software request joins one normal display submission. Its independent
//! target is never a scanout, cached desktop, or client mapping. Only a flip
//! of that submission can promote it for delivery at the end of dispatch.

use std::collections::BTreeMap;
use std::time::Duration;
use std::{io, mem, slice};

use rustix::time::{ClockId, clock_gettime};
use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::input::pointer::CursorImageStatus;
use smithay::reexports::pixman::{Box32, FormatCode, Image, Operation, Region32};
use smithay::utils::{Physical, Point, Rectangle};
use smithay::wayland::compositor::TraversalAction;
use wayland_server::Resource;
use wayland_server::protocol::wl_surface::WlSurface;
use yambaru_core::control::{Lifetime, Target};

use super::super::projected::{self, Projection, union_rect};
use super::super::render::{DrawnOverlays, crosshair};
use super::super::scene::{Layer, mapped_under};
use super::super::{buffer, shell};
use super::{State, Ticket};

const RED: u32 = 0xff001f;
const WHITE: u32 = 0xffffff;
pub(in crate::session) const BACKGROUND: u32 = 0xff0d1217;

// Both renderers use physical boxes. The solid SHARE stencil also works on
// the GPU without sampling a client texture or creating a label atlas.
pub(in crate::session) fn indicator([w, h]: [u32; 2], mut rect: impl FnMut([u32; 4], u32)) {
    let unit = (w.min(h) / 360).clamp(2, 5);
    let border = unit * 2;
    if w.min(h) <= 2 * border + 2 {
        rect([0, 0, w, h], RED);
        return;
    }
    for (inset, width, color) in [(0, border, RED), (border, 1, WHITE)] {
        let right = w - inset - width;
        let bottom = h - inset - width;
        rect([inset, inset, w - 2 * inset, width], color);
        rect([inset, bottom, w - 2 * inset, width], color);
        rect([inset, inset + width, width, bottom - inset - width], color);
        rect([right, inset + width, width, bottom - inset - width], color);
    }
    if w < 40 * unit || h < 18 * unit {
        return;
    }
    let x = (w - 33 * unit) / 2;
    rect([x, border, 33 * unit, 10 * unit], RED);
    let letters = [
        [0x1f, 0x10, 0x10, 0x1f, 0x01, 0x01, 0x1f],
        [0x11, 0x11, 0x11, 0x1f, 0x11, 0x11, 0x11],
        [0x0e, 0x11, 0x11, 0x1f, 0x11, 0x11, 0x11],
        [0x1e, 0x11, 0x11, 0x1e, 0x14, 0x12, 0x11],
        [0x1f, 0x10, 0x10, 0x1e, 0x10, 0x10, 0x1f],
    ];
    for (i, letter) in letters.into_iter().enumerate() {
        for (y, row) in letter.into_iter().enumerate() {
            let mut column = 0;
            while column < 5 {
                if row & (16 >> column) == 0 {
                    column += 1;
                    continue;
                }
                let start = column;
                while column < 5 && row & (16 >> column) != 0 {
                    column += 1;
                }
                rect(
                    [
                        x + (2 + i as u32 * 6 + start) * unit,
                        border + (1 + y as u32) * unit,
                        (column - start) * unit,
                        unit,
                    ],
                    WHITE,
                );
            }
        }
    }
}

type Bitmap = Image<'static, 'static>;

pub(in crate::session) fn mark(image: &mut Bitmap) -> io::Result<()> {
    image.set_clip_region32(None).map_err(io::Error::other)?;
    let mut result = Ok(());
    indicator(
        [image.width() as u32, image.height() as u32],
        |[x, y, w, h], rgb| {
            if result.is_ok() {
                let area = Box32 {
                    x1: x as i32,
                    y1: y as i32,
                    x2: (x + w) as i32,
                    y2: (y + h) as i32,
                };
                result = image
                    .fill_boxes(Operation::Src, 0xff00_0000 | rgb, &[area])
                    .map_err(io::Error::other);
            }
        },
    );
    result
}

pub(super) struct Job {
    ticket: Ticket,
    phase: Phase,
}

enum Phase {
    Waiting,
    Painted(Draft, Option<Duration>),
    Failed,
}

pub(in crate::session) struct Draft {
    pub(in crate::session) image: Bitmap,
    pub(in crate::session) allowed: BTreeMap<Target, Lifetime>,
    covered: Region32,
    pub(in crate::session) failed: bool,
    sources: Vec<Sample>,
    cursor: Option<Cursor>,
}

struct Sample {
    surface: WlSurface,
    lifetime: Lifetime,
    key: u64,
}

struct Cursor {
    root: WlSurface,
    nodes: Vec<WlSurface>,
}

impl Cursor {
    fn new(root: &WlSurface, overlays: &DrawnOverlays) -> Self {
        let mut nodes = Vec::new();
        buffer::with_tree(
            root,
            (),
            |_, _, _| TraversalAction::DoChildren(()),
            |surface, _, _| {
                if overlays.contains(surface) {
                    nodes.push(surface.clone());
                }
            },
            |_, _, _| true,
        );
        Self {
            root: root.clone(),
            nodes,
        }
    }

    fn current(&self, state: &State) -> bool {
        matches!(state.visible_cursor(), CursorImageStatus::Surface(root) if root == &self.root)
            && self.root.is_alive()
            && !state.private_overlay(&self.root)
            && self
                .nodes
                .iter()
                .all(|surface| mapped_under(surface, &self.root))
    }
}

pub(super) fn allowed(state: &State, layer: &Layer) -> Option<Lifetime> {
    let p = layer.projection?;
    if p.popup
        || !layer.surface.is_alive()
        || state.private_window(&layer.window)
        || state.transient_window(&layer.window)
    {
        return None;
    }
    // New layers acquire their presentation lifetime only after a successful
    // paint. Resolve it from the same control state used to stage the draw.
    state.control()?.lifetime(p.target)
}

impl Draft {
    fn new(ticket: &Ticket) -> io::Result<Self> {
        let [w, h] = ticket.size().map(|n| n as usize);
        let mut image = Image::new(FormatCode::X8R8G8B8, w, h, true).map_err(io::Error::other)?;
        image
            .fill_boxes(
                Operation::Src,
                BACKGROUND,
                &[Box32 {
                    x1: 0,
                    y1: 0,
                    x2: w as i32,
                    y2: h as i32,
                }],
            )
            .map_err(io::Error::other)?;
        Ok(Self {
            image,
            allowed: BTreeMap::new(),
            covered: ticket.covered(),
            sources: Vec::new(),
            cursor: None,
            failed: false,
        })
    }

    // The renderer supplies guaranteed opacity in draw order. Walk public
    // samples front-to-back, applying each block only at its actual depth.
    pub(in crate::session) fn record(
        &mut self,
        layers: &[Layer],
        samples: &[Option<projected::Sample>],
        mut blocks: Vec<(usize, Rectangle<i32, Physical>)>,
        visible: impl Fn(Projection, Rectangle<i32, Physical>, &Region32) -> bool,
    ) {
        for (index, (layer, sample)) in layers.iter().zip(samples).enumerate() {
            let Some((_, raster, ..)) = sample else {
                continue;
            };
            let Some(p) = layer.projection.filter(|p| !p.popup) else {
                continue;
            };
            let Some(&lifetime) = self.allowed.get(&p.target) else {
                continue;
            };
            while blocks.last().is_some_and(|(at, _)| *at <= index) {
                self.covered = union_rect(&self.covered, blocks.pop().unwrap().1);
            }
            if visible(p, raster.visible, &self.covered) {
                self.sources.push(Sample {
                    surface: layer.surface.clone(),
                    lifetime,
                    key: shell::key(&layer.window),
                });
            }
        }
    }

    fn current(&self, state: &State, head: usize) -> bool {
        // Presentation preserves front-to-back order, but can prune a layer.
        // Do not let a recreated placement redeem a retired lifetime.
        let mut shown = state
            .layers
            .iter()
            .filter(|layer| layer.output == Some(head));
        self.sources.iter().all(
            |Sample {
                 surface,
                 lifetime,
                 key,
             }| {
                shown
                    .find(|layer| layer.surface == *surface && layer.lifetime == Some(*lifetime))
                    .is_some_and(|layer| {
                        layer.current(state)
                            && shell::key(&layer.window) == *key
                            && allowed(state, layer) == Some(*lifetime)
                            && mapped_under(surface, layer.window.toplevel().unwrap().wl_surface())
                    })
            },
        ) && self
            .cursor
            .as_ref()
            .is_none_or(|cursor| cursor.current(state))
    }

    fn bytes(&mut self) -> &[u8] {
        let image = &mut self.image;
        assert_eq!(image.stride(), image.width() * 4);
        // SAFETY: This is the fresh, initialized XRGB image allocated here,
        // not a front buffer. All synchronous Pixman frames have finished;
        // its exclusive borrow excludes any further rendering or release.
        let pixels =
            unsafe { slice::from_raw_parts_mut(image.data(), image.width() * image.height()) };
        // The unused X channel can contain arbitrary client padding.
        for pixel in &mut *pixels {
            *pixel |= 0xff00_0000;
        }
        // SAFETY: All four bytes of every packed native word are initialized.
        unsafe { slice::from_raw_parts(pixels.as_ptr().cast(), mem::size_of_val(pixels)) }
    }
}

impl State {
    pub(in crate::session) fn begin_cast(
        &mut self,
        head: usize,
        layers: &[Layer],
        passive: bool,
        marker: Option<Point<i32, Physical>>,
    ) -> Option<Draft> {
        let job = self.cast.paint.as_ref()?;
        if job.ticket.head() != head
            || !matches!(job.phase, Phase::Waiting)
            || !self.cast_current(&job.ticket)
        {
            return None;
        }
        let Ok(mut draft) = Draft::new(&job.ticket) else {
            self.cast.paint.as_mut().unwrap().phase = Phase::Failed;
            return None;
        };
        if job.ticket.cursor()
            && let Some(hot) = marker
        {
            for rect in crosshair(hot) {
                draft.covered = union_rect(&draft.covered, rect);
            }
        }
        // A workspace preview or displaced drag strip is an entirely passive
        // scene. Never substitute layers from the previous canonical frame.
        if !passive {
            draft.allowed.extend(
                layers
                    .iter()
                    .filter_map(|layer| allowed(self, layer))
                    .filter(|&id| job.ticket.includes(id))
                    .map(|id| (id.target(), id)),
            );
        }
        Some(draft)
    }

    pub(in crate::session) fn stage_cast(
        &mut self,
        mut draft: Draft,
        overlays: &DrawnOverlays,
        renderer: &mut PixmanRenderer,
    ) {
        let Some(job) = self.cast.paint.as_ref() else {
            return;
        };
        if job.ticket.cursor() {
            let permitted = match self.visible_cursor() {
                CursorImageStatus::Named(_) => true,
                CursorImageStatus::Surface(surface) if !self.private_overlay(surface) => {
                    let cursor = Cursor::new(surface, overlays);
                    if cursor.nodes.is_empty() {
                        false
                    } else {
                        draft.cursor = Some(cursor);
                        true
                    }
                }
                _ => false,
            };
            if permitted && overlays.paint_cursor(renderer, &mut draft.image).is_err() {
                draft.failed = true;
            }
        }
        let phase = if draft.failed {
            Phase::Failed
        } else {
            self.record_cast(
                draft.sources.iter().map(|source| source.key),
                draft.cursor.is_some(),
            );
            Phase::Painted(draft, None)
        };
        self.cast.paint.as_mut().unwrap().phase = phase;
    }

    pub(in crate::session) fn reject_cast(&mut self, id: usize) {
        if let Some(job) = &mut self.cast.paint
            && job.ticket.head() == id
            && matches!(job.phase, Phase::Painted(_, None))
        {
            job.phase = Phase::Waiting;
            self.cast.sampled.clear();
            self.dirty = true;
        }
    }

    pub(in crate::session) fn confirm_cast(&mut self, id: usize, time: Option<Duration>) {
        let Some(job) = &mut self.cast.paint else {
            return;
        };
        if job.ticket.head() != id {
            return;
        }
        if matches!(job.phase, Phase::Waiting) {
            // A busy head could have consumed the request's dirty flag
            // before its preceding submission retired.
            self.dirty = true;
        } else if let Phase::Painted(_, stamp @ None) = &mut job.phase {
            // Virtual outputs are presented synchronously; their animation
            // and callback clocks may be manual, unlike presentation_time.
            *stamp =
                Some(time.unwrap_or_else(|| {
                    Duration::try_from(clock_gettime(ClockId::Monotonic)).unwrap()
                }));
        }
    }

    // Called after protocol, lock, topology and idle arbitration. No client
    // SHM source is consulted here: a newer commit might now be pending.
    pub(in crate::session) fn paint_cast(&mut self) {
        if let Some(mut job) = self.cast.paint.take()
            && self.cast_current(&job.ticket)
        {
            match &mut job.phase {
                Phase::Failed => self.fail_cast(job.ticket),
                Phase::Painted(draft, Some(stamp)) if draft.current(self, job.ticket.head()) => {
                    self.publish_cast(job.ticket, draft.bytes(), *stamp);
                }
                Phase::Painted(_, Some(_)) => {
                    // A surface left or became protected between composition
                    // and flip. Rebuild without it; never publish stale bytes.
                    job.phase = Phase::Waiting;
                    self.cast.sampled.clear();
                    self.cast.paint = Some(job);
                    self.dirty = true;
                }
                Phase::Waiting | Phase::Painted(_, None) => self.cast.paint = Some(job),
            }
            return;
        }
        if let Some(ticket) = self.next_cast() {
            self.cast.paint = Some(Job {
                ticket,
                phase: Phase::Waiting,
            });
            self.dirty = true;
        }
    }
}
