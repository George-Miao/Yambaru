//! Stationary, output-local geometry. Panels are not window projections and
//! never participate in a workspace fit, ghost, snapshot or exported image.

use std::rc::Rc;
use std::{io, mem};

use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::output::Output;
use smithay::reexports::pixman::Image;
use smithay::utils::{Physical, Rectangle};

use super::super::projected::{self, Raster, Sample};
use super::super::scene::Queued;
use super::super::{Head, State};
use super::{Band, Surface};

impl State {
    pub(in crate::session) fn visible_layers(
        &self,
        band: Band,
    ) -> impl Iterator<Item = &Rc<Surface>> {
        self.heads
            .iter()
            .flat_map(|head| &head.shell)
            .filter(move |item| item.band() == band && item.current(self))
    }

    // Leave the original queued identities intact until the backend retires
    // them. Even a remap of the same wl_surface cannot redeem the old ticket.
    pub(in crate::session) fn prune_layers(&mut self) {
        for index in 0..self.heads.len() {
            let mut shown = mem::take(&mut self.heads[index].shell);
            shown.retain(|item| {
                if item.current(self) {
                    return true;
                }
                self.heads[index].output.leave(&item.surface);
                false
            });
            self.heads[index].shell = shown;
            if !self.heads[index].queued.shell_current(self) {
                self.heads[index].queued.withdrawn = true;
            }
        }
    }

    // Import front to back, matching the GPU receipt order. The split keeps
    // the desktop between the bands without ever creating a fake Window.
    pub(in crate::session) fn sample_panels(
        &self,
        id: usize,
        output: &Output,
        renderer: &mut PixmanRenderer,
        image: &Image<'static, 'static>,
        queued: &mut Queued,
    ) -> io::Result<(Vec<Option<Sample>>, usize)> {
        let mut samples = Vec::new();
        if self.locked() || self.layer.roles.is_empty() {
            return Ok((samples, 0));
        }
        let screen = Rectangle::<f64, Physical>::from_size(
            (image.width() as f64, image.height() as f64).into(),
        );
        let scale = output.current_scale().fractional_scale();
        let origin = output.current_location().to_f64();
        let mut split = 0;
        for band in [Band::Above, Band::Below] {
            for item in self.layer_surfaces(id, band) {
                let start = item.bounds.loc.to_f64();
                let end = start + item.bounds.size.to_f64().to_point();
                let full = Rectangle::from_extremities(
                    projected::pixel(start, origin, scale),
                    projected::pixel(end, origin, scale),
                );
                let Some(visible) = screen.intersection(full).filter(|area| !area.is_empty())
                else {
                    continue;
                };
                let raster = Raster {
                    full,
                    visible: visible.to_i32_round(),
                };
                if let Some(sample) = projected::sample(renderer, &item.surface, raster)? {
                    queued.shell.push(Rc::clone(item));
                    samples.push(Some(sample));
                }
            }
            if band == Band::Above {
                split = samples.len();
            }
        }
        Ok((samples, split))
    }
}

impl Queued {
    pub(in crate::session) fn shell_current(&self, state: &State) -> bool {
        self.shell.iter().all(|item| item.current(state))
    }

    // Called only after both the lock generation and each mapping lifetime
    // have survived presentation. Do not emit a leave/enter pair on damage.
    pub(in crate::session) fn present_shell(&mut self, head: &mut Head) -> bool {
        if self.shell.len() == head.shell.len()
            && self
                .shell
                .iter()
                .zip(&head.shell)
                .all(|(a, b)| Rc::ptr_eq(a, b))
        {
            self.shell.clear();
            return false;
        }
        for old in &head.shell {
            if !self.shell.iter().any(|new| new.surface == old.surface) {
                head.output.leave(&old.surface);
            }
        }
        for new in &self.shell {
            if !head.shell.iter().any(|old| old.surface == new.surface) {
                head.output.enter(&new.surface);
            }
        }
        mem::swap(&mut head.shell, &mut self.shell);
        self.shell.clear();
        true
    }
}
