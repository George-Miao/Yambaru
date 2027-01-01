//! A source can submit its next frame in the same turn that confirms the
//! previous one. Keep that confirmed copy readable until the next flip, not
//! the next draw. Only the bitmap allocation can return to the painter.

use smithay::reexports::pixman::Region32;

use super::{Audience, Bitmap, Draft, Layer, State, allowed};
use crate::session::mirror::Proof;

pub(in crate::session::cast) struct Mirrors {
    source: usize,
    epoch: u64,
    sinks: Vec<Sink>,
}

struct Sink {
    id: usize,
    pending: Option<Draft>,
    shown: Option<Draft>,
    spare: Option<Bitmap>,
}

impl Mirrors {
    pub(super) fn drafts(&mut self) -> impl Iterator<Item = &mut Draft> {
        self.sinks
            .iter_mut()
            .filter_map(|sink| sink.pending.as_mut())
    }

    fn current(&self, state: &State) -> bool {
        !state.locked()
            && state
                .workspaces
                .as_ref()
                .is_some_and(|lab| lab.capture_page(self.source).is_some())
    }
}

impl State {
    pub(in crate::session) fn clear_mirror_paint(&mut self, source: Option<usize>) {
        if let Some(source) = source {
            drop(self.take_mirrors(source));
        } else {
            self.cast.mirrors.clear();
        }
    }

    pub(in crate::session) fn remove_mirror_paint(&mut self, source: usize, sink: usize) {
        self.cast.mirrors.retain_mut(|group| {
            if group.source == source {
                group.sinks.retain(|s| s.id != sink);
            }
            !group.sinks.is_empty()
        });
    }

    pub(super) fn reject_mirrors(&mut self, source: usize) {
        if let Some(group) = self
            .cast
            .mirrors
            .iter_mut()
            .find(|group| group.source == source)
        {
            for sink in &mut group.sinks {
                if let Some(draft) = sink.pending.take() {
                    sink.spare = Some(draft.image);
                }
            }
        }
    }

    fn take_mirrors(&mut self, source: usize) -> Option<Mirrors> {
        let groups = &mut self.cast.mirrors;
        let index = groups.iter().position(|group| group.source == source)?;
        Some(groups.swap_remove(index))
    }

    pub(super) fn begin_mirrors(
        &mut self,
        source: usize,
        image: &Bitmap,
        layers: &[Layer],
    ) -> Option<Mirrors> {
        let epoch = self.mirror_epoch(source);
        if epoch == 0 || self.locked() {
            return None;
        }
        // Bindings are fixed for this interval. Move their storage through
        // the synchronous draw without borrowing State across composition.
        let mut group = self.take_mirrors(source).unwrap_or_else(|| Mirrors {
            source,
            epoch: 0,
            sinks: Vec::new(),
        });
        if group.epoch != epoch {
            // A sibling can be one flip behind. Preserve its front image
            // until the replacement actually confirms, not just until draw.
            group.sinks.retain(|sink| {
                self.mirrors.source(sink.id) == Some(source)
                    && self.mirrors.permission(sink.id) <= group.epoch
            });
            for id in self.mirror_sinks(source) {
                if !group.sinks.iter().any(|sink| sink.id == id) {
                    group.sinks.push(Sink {
                        id,
                        pending: None,
                        shown: None,
                        spare: None,
                    });
                }
            }
            group.epoch = epoch;
        }
        let size = [image.width() as u32, image.height() as u32];
        for sink in &mut group.sinks {
            sink.pending = Draft::new(
                size,
                Region32::default(),
                Audience::Mirror(sink.id),
                sink.spare.take(),
            )
            .ok();
        }
        for layer in layers {
            let Some(lifetime) = allowed(self, layer).filter(|&id| self.mirror_owner(id)) else {
                continue;
            };
            for sink in &mut group.sinks {
                if let Some(draft) = &mut sink.pending
                    && !self.mirror_hidden(sink.id, &layer.window)
                {
                    draft.allowed.insert(lifetime.target(), lifetime);
                }
            }
        }
        Some(group)
    }

    pub(super) fn confirm_mirrors(&mut self, source: usize) {
        let Some(mut group) = self.take_mirrors(source) else {
            return;
        };
        if !group.current(self) {
            return;
        }
        for sink in &mut group.sinks {
            // A passive workspace, failed draw or pruned contributor must
            // replace the previous receipt with absence, never a fallback.
            sink.spare = sink.shown.take().map(|draft| draft.image);
            if let Some(mut draft) = sink.pending.take()
                && !draft.failed
                && draft.current(self, source)
            {
                draft.make_opaque();
                sink.shown = Some(draft);
            }
        }
        self.cast.mirrors.push(group);
    }

    // Protocol dispatch, including a lock or permission change, can still
    // intervene after the source flip and before the sink is scheduled.
    pub(in crate::session) fn software_mirror(
        &self,
        sink: usize,
        proof: &mut Proof,
    ) -> Option<([u32; 2], &[u8])> {
        let source = self.mirrors.source(sink)?;
        let group = self
            .cast
            .mirrors
            .iter()
            .find(|group| group.source == source)?;
        let target = group.sinks.iter().find(|target| target.id == sink)?;
        let draft = target.shown.as_ref()?;
        if self.mirrors.permission(sink) > group.epoch
            || !group.current(self)
            || !draft.current(self, source)
        {
            return None;
        }
        for sample in &draft.sources {
            proof.record(sample.surface.clone(), sample.lifetime, sample.key);
        }
        let size = [draft.image.width() as u32, draft.image.height() as u32];
        Some((size, draft.bytes()))
    }
}
