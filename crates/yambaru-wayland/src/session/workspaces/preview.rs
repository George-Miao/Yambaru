//! Only accepted pixels supply overview targets. Passive layers grant no
//! client input, callbacks, output membership or control.

use std::cell::OnceCell;
use std::num::NonZeroI32;

use smithay::backend::renderer::Color32F;
use smithay::utils::{Logical, Point};
use yambaru_core::control::{Target, View};
use yambaru_core::geometry::{Point as Origin, Rect, Size};
use yambaru_core::layout::Mode;
use yambaru_core::navigation::{Labels, Preview, Thumbnail};
use yambaru_core::presented::{Fit, Translation};
use yambaru_core::{OutputId, WorkspaceId, drag, scene};

use super::super::State;
use super::super::projected::Projection;
use super::super::scene::{Layer, mapped_under};
use super::super::shell::top;
use super::Workspaces;
use super::motion::{Grid, Picture};

#[cfg(all(test, feature = "test-input"))]
mod tests;

// A seat has one swipe. A new pair, release, or any ordinary scene
// update drops both projections. Build only the pages actually sampled;
// even a cache hit walks the current surface trees for this frame.
#[derive(Default)]
pub(super) struct Swipe {
    pages: [OnceCell<Option<Vec<View>>>; 2],
    pan: OnceCell<Option<scene::Pan>>,
}

#[derive(Default)]
pub(super) struct Pass {
    pub(super) layers: Vec<Layer>,
    pub(super) fits: Vec<(WorkspaceId, Fit)>,
    pub(super) fills: Vec<(Rect, Color32F)>,
    pub(super) cards: [Option<Rect>; 3],
    pub(super) pan: Option<drag::Pan>,
    pub(super) views: Vec<View>,
}

impl Pass {
    pub(super) fn track(&self, picture: &mut Picture) {
        for view in &self.views {
            let mut slot = view.slot;
            if let Some((_, fit)) = self
                .fits
                .iter()
                .find(|(workspace, _)| *workspace == view.target.placement.workspace)
            {
                let (left, top) = fit.map(slot.origin.x.into(), slot.origin.y.into());
                let (right, bottom) = fit.map(slot.right() as f64, slot.bottom() as f64);
                let Some(size) =
                    Size::new((right - left).round() as u32, (bottom - top).round() as u32)
                else {
                    continue;
                };
                slot = Rect {
                    origin: Origin {
                        x: left.round() as i32,
                        y: top.round() as i32,
                    },
                    size,
                };
            }
            picture.track(view.target, slot);
        }
    }
}

// Only layers accepted by the renderer can supply a thumbnail hit. Keep
// them separate from both the canonical client seat and live drag targets.
pub(super) struct Overview {
    frames: [Option<Rect>; 3],
    fits: Vec<(WorkspaceId, Fit)>,
    tiles: Vec<(Target, Thumbnail)>,
    layers: Vec<Layer>,
}

impl Overview {
    pub(super) fn prepare(scene: &scene::Scene, pass: &Pass) -> Self {
        let tiles = pass
            .views
            .iter()
            .filter_map(|&view| Some((view.target, Thumbnail::new(scene, view)?)))
            .collect();
        Self {
            frames: pass.cards,
            fits: Vec::new(),
            layers: Vec::new(),
            tiles,
        }
    }

    pub(super) fn unchanged(&self, next: &Self, pass: &Pass, layers: &[Layer]) -> bool {
        self.frames == next.frames
            && self.tiles == next.tiles
            && self.fits == pass.fits
            && self
                .layers
                .iter()
                .map(Layer::hit_key)
                .eq(layers.iter().map(Layer::hit_key))
    }

    pub(super) fn present(&mut self, pass: &mut Pass, layers: &mut Vec<Layer>) {
        self.fits = std::mem::take(&mut pass.fits);
        self.layers = std::mem::take(layers);
    }

    fn card(&self, global: Point<f64, Logical>) -> Option<(WorkspaceId, Fit)> {
        let point = Origin {
            x: global.x.floor() as i32,
            y: global.y.floor() as i32,
        };
        self.frames
            .iter()
            .flatten()
            .zip(&self.fits)
            .find(|(rect, _)| rect.contains(point))
            .map(|(_, &fit)| fit)
    }
}

struct Card {
    workspace: WorkspaceId,
    frame: Rect,
    content: Rect,
}

// Keep the selected workspace centered even at either end of the list. Each
// card occupies 90% of its row, reserving a gutter around the highlight.
fn cards(
    area: Rect,
    previous: Option<WorkspaceId>,
    selected: WorkspaceId,
    next: Option<WorkspaceId>,
) -> Option<impl Iterator<Item = Card>> {
    let width = area.size.width();
    let height = area.size.height();
    i32::try_from(area.right() - 1).ok()?;
    i32::try_from(area.bottom() - 1).ok()?;
    let subtotal = |v: u32| (u64::from(v) * 3 / 10) as u32;
    let size = Size::new(subtotal(width), subtotal(height))?;
    let border = (height / 120).clamp(1, 4);
    let outer = Size::new(size.width() + 2 * border, size.height() + 2 * border)?;
    if outer.width() > width || outer.height() > height / 3 {
        return None;
    }
    Some(
        [previous, Some(selected), next]
            .into_iter()
            .enumerate()
            .filter_map(move |(row, id)| {
                let workspace = id?;
                let center = (2 * row as i64 + 1) * i64::from(height) / 6;
                let x = area.origin.x + ((width - size.width()) / 2) as i32;
                let y = area.origin.y + (center - i64::from(size.height() / 2)) as i32;
                let origin = Origin {
                    x: x - border as i32,
                    y: y - border as i32,
                };
                Some(Card {
                    workspace,
                    frame: Rect {
                        origin,
                        size: outer,
                    },
                    content: Rect {
                        origin: Origin { x, y },
                        size,
                    },
                })
            }),
    )
}

impl Pass {
    // A double-headed arrow in the gutter marks the pan axis. It belongs
    // to the passive card, not to the client's pixels or its hit region.
    fn pan_arrow(&mut self, vertical: bool, center: Origin, color: Color32F) {
        let mut stroke = |x: i32, y: i32, width, height| {
            let (x, y, width, height) = if vertical {
                (y, x, height, width)
            } else {
                (x, y, width, height)
            };
            self.fills.push((
                Rect {
                    origin: Origin {
                        x: center.x + x,
                        y: center.y + y,
                    },
                    size: Size::new(width, height).unwrap(),
                },
                color,
            ));
        };
        stroke(-10, -1, 20, 2);
        for step in 0..4 {
            let half = 1 + step;
            for x in [-12 + 2 * step, 10 - 2 * step] {
                stroke(x, -half, 2, 2 * half as u32);
            }
        }
    }

    fn card(&mut self, card: Card, selected: bool, empty: bool, arrow: Option<(Mode, Origin)>) {
        let border = if selected {
            Color32F::new(0.22, 0.90, 0.76, 1.)
        } else {
            Color32F::new(0.28, 0.35, 0.43, 1.)
        };
        if let Some((mode, center)) = arrow {
            self.pan_arrow(mode == Mode::Vertical, center, border);
        }
        self.fills.push((card.frame, border));
        let area = card.content;
        self.fills.push((area, Color32F::new(0.10, 0.14, 0.19, 1.)));
        if empty {
            let extent = area.size.width().min(area.size.height());
            let arm = (extent / 5).max(1);
            let stroke = (arm / 6).max(1);
            for (w, h) in [(arm, stroke), (stroke, arm)] {
                let origin = Origin {
                    x: area.origin.x + ((area.size.width() - w) / 2) as i32,
                    y: area.origin.y + ((area.size.height() - h) / 2) as i32,
                };
                let size = Size::new(w, h).unwrap();
                self.fills
                    .push((Rect { origin, size }, Color32F::new(0.67, 0.77, 0.85, 1.)));
            }
        }
    }
}

pub(super) struct ShownCards {
    pub output: OutputId,
    pub labels: Labels,
    pub numbered: bool,
}

impl Workspaces {
    /// A selection needs the displayed cards. Only a numeric jump also
    /// needs rendered badges. Neither can reuse an older overview's flip.
    pub(super) fn shown_cards(&self) -> Option<ShownCards> {
        let intent = self.navigation.preview()?;
        let Preview::Overview { output, .. } = intent else {
            return None;
        };
        let shown = self.displayed.get(&output)?;
        let labels = self.navigation.labels()?;
        if shown.preview != Some(intent) || shown.targets.labels != Some(labels) {
            return None;
        }
        Some(ShownCards {
            output,
            labels,
            numbered: shown.targets.numbered,
        })
    }

    pub(super) fn preview_pass(
        &self,
        head: usize,
        preview: Preview,
        grid: Option<Grid>,
        picture: &mut Picture,
    ) -> Option<Pass> {
        let &(output, spec) = self.heads.get(&head)?;
        let area = spec.area;
        let mut pass = Pass::default();
        match preview {
            Preview::Pan {
                output: id,
                workspace,
                delta,
            } if id == output => {
                if let Some(delta) = NonZeroI32::new(delta)
                    && let Some(pan) = self
                        .swipe
                        .pan
                        .get_or_init(|| self.scene.preview_pan(output, spec, delta))
                {
                    pass.views.extend(pan.views(delta));
                    self.collect_views(&mut pass.layers, &pass.views, None)?;
                } else {
                    self.collect_preview(&mut pass, output, spec, workspace, Some(delta))?;
                }
            }
            Preview::Switch {
                output: id,
                origin,
                destination,
                axis,
                ..
            } if id == output => {
                let grid = grid?;
                let extent = grid.extent(axis);
                let delta = grid.swipe(axis, self.navigation.switch_offset()?);
                let adjacent = delta - delta.signum() * extent;
                for (page, (workspace, offset)) in self
                    .swipe
                    .pages
                    .iter()
                    .zip([(origin, delta), (destination, adjacent)])
                {
                    if offset.abs() == extent || delta == 0 && workspace == destination {
                        continue;
                    }
                    let by = grid.translation(axis, offset);
                    let views = page
                        .get_or_init(|| self.preview_views(output, spec, workspace, None))
                        .as_ref()?;
                    self.collect_views(&mut pass.layers, views, Some(by))?;
                }
                picture.swipe_origin = Some((grid, delta));
            }
            Preview::Overview {
                output: id,
                previous,
                selected,
                next,
                ..
            } if id == output => {
                for (index, card) in cards(area, previous, selected, next)?.enumerate() {
                    pass.cards[index] = Some(card.frame);
                    let workspace = card.workspace;
                    let fit = Fit::new(area, card.content, card.content)?;
                    pass.fits.push((workspace, fit));
                    let start = pass.layers.len();
                    self.collect_preview(&mut pass, output, spec, workspace, None)?;
                    let arrow = self
                        .scene
                        .layout(workspace)
                        .map(|layout| layout.mode())
                        .filter(|mode| {
                            mode.is_strip()
                                && card.content.size.height() >= 24
                                && card.frame.origin.x.abs_diff(area.origin.x) >= 32
                        })
                        .map(|mode| {
                            (
                                mode,
                                Origin {
                                    x: card.frame.origin.x - 20,
                                    y: card.content.origin.y
                                        + (card.content.size.height() / 2) as i32,
                                },
                            )
                        });
                    pass.card(
                        card,
                        workspace == selected,
                        pass.layers.len() == start,
                        arrow,
                    );
                }
            }
            _ => return None,
        }
        Some(pass)
    }

    fn preview_views(
        &self,
        output: OutputId,
        spec: scene::Output,
        workspace: WorkspaceId,
        pan: Option<i32>,
    ) -> Option<Vec<View>> {
        self.scene
            .preview(output, workspace, spec, pan, |id| {
                self.clients[&self.members[&id]].state()
            })
            .ok()?
    }

    fn collect_preview(
        &self,
        pass: &mut Pass,
        output: OutputId,
        spec: scene::Output,
        workspace: WorkspaceId,
        pan: Option<i32>,
    ) -> Option<()> {
        let views = self.preview_views(output, spec, workspace, pan)?;
        self.collect_views(&mut pass.layers, &views, None)?;
        pass.views.extend(views);
        Some(())
    }

    fn collect_views(
        &self,
        layers: &mut Vec<Layer>,
        views: &[View],
        by: Option<Translation>,
    ) -> Option<()> {
        for view in views.iter().rev() {
            self.project_passive(layers, view.target, view.slot, view.clip, by)?;
        }
        Some(())
    }

    pub(super) fn collect_passive(
        &self,
        layers: &mut Vec<Layer>,
        target: Target,
        slot: Rect,
        clip: Rect,
    ) -> Option<()> {
        self.project_passive(layers, target, slot, clip, None)
    }

    fn project_passive(
        &self,
        layers: &mut Vec<Layer>,
        target: Target,
        slot: Rect,
        clip: Rect,
        by: Option<Translation>,
    ) -> Option<()> {
        let client = self
            .clients
            .get(self.members.get(&target.placement.window)?)?;
        let geometry = client.surface()?.committed()?.geometry;
        let style = client.style.or(self.profile.map(|p| p.style));
        let fit = Fit::rounded(geometry, slot, clip, style.map_or(0, |s| s.radius.into()))?;
        let fit = by.map_or(fit, |by| fit.translated(by));
        State::collect_window(
            layers,
            &client.window,
            (geometry.origin.x, geometry.origin.y).into(),
            Some(Projection {
                target,
                fit,
                page: None,
                style,
                popup: false,
            }),
            false,
        );
        Some(())
    }
}

impl State {
    pub(super) fn drag_pass(&self, id: usize) -> Option<Pass> {
        let lab = self.workspaces.as_ref()?;
        let (head, spec) = lab.heads[&id];
        let pan = self.drag_preview()?.pan.filter(|p| p.output() == head)?;
        let mut pass = Pass {
            pan: Some(pan),
            ..Pass::default()
        };
        lab.collect_preview(&mut pass, head, spec, pan.workspace(), Some(pan.delta()))?;
        Some(pass)
    }

    fn overview_cards(&self) -> Option<&Overview> {
        let lab = self.workspaces.as_ref()?;
        let cards = lab.shown_cards()?;
        lab.displayed
            .get(&cards.output)?
            .targets
            .overview
            .as_deref()
    }

    pub(in crate::session) fn card_at(&self, global: Point<f64, Logical>) -> Option<WorkspaceId> {
        self.overview_cards()?.card(global).map(|(id, _)| id)
    }

    pub(super) fn thumbnail_at(&self, global: Point<f64, Logical>) -> Option<(Thumbnail, Origin)> {
        let cards = self.overview_cards()?;
        let (workspace, fit) = cards.card(global)?;
        if !fit.contains(global.x, global.y) {
            return None;
        }
        let point = Point::from(fit.unmap(global.x, global.y));
        let layer = cards.layers.iter().find(|layer| {
            layer
                .projection
                .is_some_and(|p| p.target.placement.workspace == workspace)
                && layer.body(point).is_some()
        })?;
        let projection = layer.projection?;
        if projection.popup
            || self.modal_for(&layer.window).is_some()
            || !mapped_under(&layer.surface, top(&layer.window).wl_surface())
        {
            return None;
        }
        let (_, tile) = cards
            .tiles
            .iter()
            .find(|(target, _)| *target == projection.target)?;
        let p = point.to_i32_floor();
        Some((*tile, Origin { x: p.x, y: p.y }))
    }
}

#[cfg(all(test, feature = "test-input"))]
#[test]
fn cropped_commit_survives_passive_switch_and_overview_without_output_bleed() {
    use std::io::Write;
    use std::time::Instant;

    use wayland_client::protocol::wl_output::Transform;
    use wayland_server::ListeningSocket;
    use yambaru_core::navigation::{Axis, Kind};

    use crate::session::projected::tests::bind_viewporter;
    use crate::session::tests::attach;
    use crate::session::{Session, Target};

    for (head, scale) in [(0, 1.), (1, 1.5)] {
        let dir = tempfile::tempdir().unwrap();
        let listener = ListeningSocket::bind_absolute(dir.path().join("display")).unwrap();
        let mut session = Session::new(listener, Target::Headless, || {}).unwrap();
        session.state.enable_workspaces().unwrap();
        for output in &session.outputs {
            session
                .state
                .connect_workspace(output.id, &output.head, &output.head.name())
                .unwrap();
        }
        session.workspace_open_on(head).unwrap();
        let output = session.workspace_output(head).unwrap();
        let current = session
            .workspace_scene()
            .unwrap()
            .desktop()
            .active(output)
            .unwrap();
        session.workspace_layout(current, Mode::Master).unwrap();

        let mut file = tempfile::tempfile().unwrap();
        let pixels: [_; 64 * 64] = std::array::from_fn(|i| {
            (0x6f_0000 | (((i / 64) as u32) << 8) | (i % 64) as u32).to_ne_bytes()
        });
        file.write_all(pixels.as_flattened()).unwrap();
        let (conn, _queue, _client, surface) = attach(&mut session, &file);
        let (viewport, ..) = bind_viewporter(&mut session, &conn, &surface);
        surface.set_buffer_transform(Transform::_90);
        viewport.set_source(8.25, 12.25, 32., 32.);
        viewport.set_destination(64, 64);
        surface.commit();
        conn.flush().unwrap();
        session.next_frame = Instant::now();
        session.dispatch().unwrap();
        let lab = session.state.workspaces.as_mut().unwrap();
        let tail = lab.scene.desktop().list(output).unwrap()[1];
        let owner = lab.scene.views(output).next().unwrap().target;
        let pixel = |session: &Session, x: f64, y: f64| {
            session
                .workspace_pixel(head, (x * scale) as usize, (y * scale) as usize)
                .unwrap()
        };
        let next = (640. * head as f64 + 320., 400.).into();
        let other = session.workspace_pixel(1 - head, 320, 240).unwrap();
        let lab = session.state.workspaces.as_mut().unwrap();
        assert!(lab.navigation.overview(lab.scene.desktop(), output, true));
        assert_eq!(session.state.card_at(next), None);
        session.present_workspaces().unwrap();
        assert_eq!(session.state.card_at(next), Some(tail));
        // 480x480 aspect fit becomes 144x144 without re-solving the layout.
        assert_eq!(pixel(&session, 320., 222.), [0x6f, 39, 24]);
        let empty = pixel(&session, 320., 400.);
        assert_ne!(empty, pixel(&session, 270., 400.));
        assert_ne!(pixel(&session, 222., 240.), pixel(&session, 222., 400.));
        let lab = session.state.workspaces.as_mut().unwrap();
        lab.navigation.browse(lab.scene.desktop(), 48.);
        assert_eq!(session.state.card_at(next), None);
        session.present_workspaces().unwrap();
        assert_eq!(pixel(&session, 320., 62.), [0x6f, 39, 24]);
        assert_eq!(pixel(&session, 320., 240.), empty);
        assert_eq!(session.state.card_at(next), None);

        let lab = session.state.workspaces.as_mut().unwrap();
        lab.navigation.cancel();
        let sequence = lab
            .navigation
            .begin(
                lab.scene.desktop(),
                output,
                1,
                Kind::Swipe,
                Axis::Horizontal,
                true,
            )
            .unwrap();
        lab.navigation
            .swipe(lab.scene.desktop(), sequence, 0., -240.);
        session.present_workspaces().unwrap();
        assert_eq!(pixel(&session, 320., 120.), [0x6f, 39, 36]);
        assert_eq!(pixel(&session, 320., 360.), other);
        assert_eq!(session.workspace_pixel(1 - head, 320, 240), Some(other));
        let scene = session.workspace_scene().unwrap();
        assert_eq!(scene.desktop().active(output), Some(current));
        assert_eq!(scene.control().owner(owner.placement.window), Some(owner));
    }
}
