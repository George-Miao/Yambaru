use std::num::NonZeroI32;
use std::ops::RangeInclusive;

use super::{Output, Scene};
use crate::control::{Content, Target, View};
use crate::geometry::Rect;
use crate::layout::{Layer, Mapping, Mode, Tab};
use crate::presented::Fit;
use crate::{OutputId, Placement};

/// Passive geometry for one solved strip. Discard on a scene or output change.
/// It carries no surface images and confers no control or presentation rights.
#[derive(Debug)]
pub struct Pan {
    vertical: bool,
    base: i64,
    travel: RangeInclusive<i64>,
    cells: Vec<Cell>,
}

#[derive(Debug)]
struct Cell {
    view: View,
    geometry: Rect,
    moving: bool,
}

impl Scene {
    /// Prepare the active strip after `solve`, using its exact client snapshot.
    /// A zero gesture displacement restores the canonical scene, which may have
    /// automatic centering rather than the manual pan's edge clamps.
    pub fn preview_pan(&self, output: OutputId, head: Output, delta: NonZeroI32) -> Option<Pan> {
        let workspace = self.desktop.active(output)?;
        self.strips
            .iter()
            .find(|strip| strip.workspace == workspace)?;
        let layout = self.layout(workspace)?;
        let projection = layout
            .project(
                head.area,
                Some(delta.get()),
                |_, p| p.visible.then_some(p.limits),
                |id| layout.mapping(id),
            )
            .ok()?;
        let viewport = projection.strip()?.0;
        let travel = projection.travel?;
        let mut cells = Vec::with_capacity(projection.plan.slots.len());
        for slot in projection.plan.slots {
            let Mapping::Surface(Some(geometry)) = layout.mapping(slot.window) else {
                continue;
            };
            if slot.tab == Some(Tab::Hidden) {
                continue;
            }
            // Retain even completely offscreen tiles. A constrained row's
            // crop, unlike its current intersection, spans the full pan axis.
            let moving = slot.layer == Layer::Tile;
            let clip = if moving {
                projection
                    .row_clips
                    .get(&slot.window)
                    .copied()
                    .unwrap_or(Some(viewport))
            } else {
                slot.clip
            };
            let Some(clip) = clip else { continue };
            cells.push(Cell {
                view: View {
                    target: Target {
                        output,
                        placement: Placement {
                            window: slot.window,
                            workspace,
                        },
                    },
                    slot: slot.rect,
                    tab: slot.tab_position(),
                    clip,
                    scale: head.scale,
                    color: head.color,
                    content: Content::Mapped,
                },
                geometry,
                moving,
            });
        }
        Some(Pan {
            vertical: layout.mode() == Mode::Vertical,
            base: travel.base,
            travel: travel.start..=travel.end,
            cells,
        })
    }
}

impl Pan {
    /// Sample a cumulative displacement from the original anchor in paint
    /// order.
    pub fn views(&self, delta: NonZeroI32) -> impl DoubleEndedIterator<Item = View> + '_ {
        let offset =
            (self.base + i64::from(delta.get())).clamp(*self.travel.start(), *self.travel.end());
        self.cells.iter().filter_map(move |cell| {
            let mut view = cell.view;
            if cell.moving {
                let axis = if self.vertical {
                    &mut view.slot.origin.y
                } else {
                    &mut view.slot.origin.x
                };
                // The solver bounds both outermost origins before publishing
                // travel.
                *axis = (i64::from(*axis) - offset)
                    .try_into()
                    .expect("bounded strip origin");
                view.clip = view.slot.intersection(view.clip)?;
            }
            Fit::new(cell.geometry, view.slot, view.clip)?;
            Some(view)
        })
    }
}

#[cfg(test)]
#[test]
fn pan_matches_fresh_projection_through_clamps_reversals_and_cropped_rows() {
    use crate::SavedOutput;
    use crate::control::ColorKey;
    use crate::geometry::{Point, Scale, Size};
    use crate::layout::{ColumnEdit, Limits};
    use crate::scene::Client;

    let mut scene = Scene::new(1);
    let output = scene
        .desktop_mut()
        .connect(SavedOutput::new("panel", None))
        .unwrap();
    let workspace = scene.desktop().active(output).unwrap();
    let [a, b, _, d, _, float] =
        std::array::from_fn(|_| scene.desktop_mut().open(workspace).unwrap());
    let head = Output {
        area: Rect {
            origin: Point { x: -530, y: 29 },
            size: Size::new(500, 300).unwrap(),
        },
        scale: Scale::new(180).unwrap(),
        color: ColorKey(1),
    };
    let client = |window| Client {
        geometry: Some(Rect {
            origin: Point::default(),
            size: Size::new(150, 420).unwrap(),
        }),
        limits: if window == a || window == b {
            Limits::new(Size::new(350, 270).unwrap(), Size::new(600, 600).unwrap()).unwrap()
        } else {
            Limits::default()
        },
    };
    for mode in [Mode::Scroll, Mode::Vertical] {
        let layout = scene.layout_mut(workspace).unwrap();
        layout.set_mode(mode);
        layout.set_float_bounds(float, client(float).geometry);
        assert!(layout.edit_column(b, ColumnEdit::StackLeft, |_| true));
        assert!(layout.edit_column(d, ColumnEdit::StackLeft, |_| true));
        assert!(layout.edit_column(d, ColumnEdit::ToggleTabs, |_| true));
        scene.solve(|_| head, client).unwrap();
        let pan = scene
            .preview_pan(output, head, NonZeroI32::new(-49).unwrap())
            .unwrap();
        for distance in [-49, i32::MAX, 22, i32::MIN, -320, 1] {
            let expected = scene
                .preview(output, workspace, head, Some(distance), client)
                .unwrap()
                .unwrap();
            assert!(
                pan.views(NonZeroI32::new(distance).unwrap()).eq(expected),
                "{mode:?} {distance}"
            );
        }
    }
}
