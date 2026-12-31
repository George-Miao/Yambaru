use super::{Labels, Mode, Navigation, Session};
use crate::WindowId;
use crate::control::{Content, View};
use crate::geometry::Point;
use crate::layout::{self, Layer, Slot, Tab};
use crate::scene::{Client, Output, Scene};

/// One tile in a passive overview projection. Capture alongside the painted
/// view, not at touch time: even the same placement can leave and rejoin.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Thumbnail {
    view: View,
    joined: u64,
    last_join: u64,
    mode: layout::Mode,
    partition_revision: u64,
}

impl Thumbnail {
    pub fn new(scene: &Scene, view: View) -> Option<Self> {
        let desktop = scene.desktop();
        let placement = view.target.placement;
        let output = view.target.output;
        let layout = scene.layout(placement.workspace)?;
        if view.content != Content::Mapped
            || desktop.sleeping()
            || scene.control().grab().is_some()
            || desktop.output(placement.workspace) != Some(output)
            || !desktop.allows(placement)
            || desktop.is_scratchpad(placement.window)
            || layout.layer(placement.window) != Some(Layer::Tile)
            || scene.covered(placement)
        {
            return None;
        }
        view.slot.intersection(view.clip)?;
        // Inactive neighbors have no control view. The projection itself
        // supplies their mapped slot without granting any input authority.
        if desktop.active(output) == Some(placement.workspace)
            && scene.control().view(view.target) != Some(view)
        {
            return None;
        }
        Some(Self {
            view,
            joined: desktop.joined(placement)?,
            last_join: desktop.last_join(placement.workspace),
            mode: layout.mode(),
            partition_revision: layout.partition_revision(),
        })
    }

    fn current(self, scene: &Scene) -> bool {
        Self::new(scene, self.view) == Some(self)
    }

    fn slot(self) -> Slot {
        Slot {
            window: self.view.target.placement.window,
            layer: Layer::Tile,
            tab: self
                .view
                .tab
                .map(|(position, count)| Tab::Active { position, count }),
            rect: self.view.slot,
            clip: Some(self.view.clip),
        }
    }
}

impl Navigation {
    /// Drop on another presented tile of the same card. The caller checks
    /// the frontmost fitted layers and unprojects `at` to workspace space.
    pub fn reorder(
        &mut self,
        scene: &mut Scene,
        shown: Labels,
        from: Thumbnail,
        (to, at): (Thumbnail, Point),
        head: Output,
        client: impl FnMut(WindowId) -> Client,
    ) -> bool {
        self.reconcile(scene.desktop());
        if self.labels() != Some(shown) {
            return false;
        }
        let Some(Session {
            output,
            mode: Mode::Overview(overview),
            ..
        }) = &mut self.session
        else {
            return false;
        };
        let source = from.view.target.placement;
        let destination = to.view.target.placement;
        if source.workspace != destination.workspace
            || source.window == destination.window
            || from.view.target.output != *output
            || !overview.cards.contains(source.workspace)
            || !from.current(scene)
            || !to.current(scene)
        {
            return false;
        }
        // The active workspace has control views. Inactive cards have no
        // equivalent: losing a third tile can change both survivors' slots
        // without changing their join IDs, mode or partition revision.
        if scene.desktop().active(*output) != Some(source.workspace) {
            let Ok(Some(views)) = scene.preview(*output, source.workspace, head, None, client)
            else {
                return false;
            };
            if !views.contains(&from.view) || !views.contains(&to.view) {
                return false;
            }
        }
        let Some(target) = to.slot().target_at(to.mode, at) else {
            return false;
        };
        let Some(serial) = self.serial.checked_add(1) else {
            return false;
        };
        let layout = scene.layout_mut(source.workspace).expect("live card");
        if !layout.place(source.window, target) {
            return false;
        }
        // A queued flip may still describe the same three cards and ordinal
        // with their old contents. Only a post-edit frame can confirm again.
        self.serial = serial;
        overview.prefix = None;
        true
    }
}
