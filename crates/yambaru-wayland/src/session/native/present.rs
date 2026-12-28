use std::io;

use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::output::Output;
use smithay::reexports::pixman::{FormatCode, Image};

use super::State;

impl State {
    pub(super) fn draw_scanout(
        &mut self,
        renderer: &mut PixmanRenderer,
        output: &Output,
        bytes: &mut [u8],
        width: i32,
        height: i32,
        stride: usize,
    ) -> io::Result<()> {
        let bits = bytes.as_mut_ptr().cast::<u32>();
        if width <= 0
            || height <= 0
            || !bits.is_aligned()
            || !stride.is_multiple_of(4)
            || stride > i32::MAX as usize
            || stride / 4 < width as usize
            || bytes.len() / stride < height as usize
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid XRGB8888 scanout layout",
            ));
        }
        // SAFETY: KMS lends the complete writable slot exclusively through
        // this call. The checked layout fits Pixman's signed dimensions and
        // byte stride. Smithay requires a static image, but the synchronous
        // Pixman target and image both drop before KMS can submit the slot.
        let mut image = unsafe {
            Image::from_raw_mut(
                FormatCode::X8R8G8B8,
                width as usize,
                height as usize,
                bits,
                stride,
                false,
            )
        }
        .map_err(io::Error::other)?;
        let id = self
            .heads
            .iter()
            .find(|head| head.output == *output)
            .expect("mapped scanout")
            .id;
        self.draw_head(id, renderer, output, &mut image)
    }

    pub(super) fn submitted(
        &mut self,
        id: usize,
        generation: u64,
        frame: u64,
        result: io::Result<bool>,
    ) -> io::Result<bool> {
        if matches!(result, Ok(true)) {
            if self.head(id).queued.workspace.is_some() {
                self.submit_workspace(id);
            }
            self.head(id).queued.key = Some((generation, frame));
        } else {
            // The display may decline even after drawing into the back buffer.
            // Keep the last presented geometry and all outstanding callbacks.
            // The retained linear backing, unlike the receipt, was overwritten.
            self.reject_cast(id);
            if let Some(lab) = &mut self.workspaces {
                lab.discard_canvas(id);
            }
            self.head(id).queued.discard();
        }
        result
    }

    pub(super) fn discard_scanout(&mut self, generation: u64, frame: u64) -> bool {
        let Some(head) = self
            .heads
            .iter()
            .find(|head| head.queued.key == Some((generation, frame)))
        else {
            return false;
        };
        self.discard_scene(head.id);
        true
    }

    pub(in super::super) fn rehome_scanouts(&mut self) {
        let Some(bounds) = self
            .space
            .outputs()
            .next()
            .and_then(|head| self.space.output_geometry(head))
        else {
            return;
        };
        // map_element raises a window. Replay the affected suffix in stacking
        // order, but leave every reachable window at its user-chosen position.
        let mut restack = Vec::new();
        for window in self.space.elements() {
            let geometry = self.window_bounds(window).expect("mapped window");
            let mut location = geometry.loc;
            if !self
                .space
                .outputs()
                .filter_map(|head| self.space.output_geometry(head))
                .any(|rect| geometry.overlaps(rect))
            {
                let end = bounds.loc + bounds.size.to_point();
                location.x = location
                    .x
                    .clamp(bounds.loc.x, (end.x - geometry.size.w).max(bounds.loc.x));
                location.y = location
                    .y
                    .clamp(bounds.loc.y, (end.y - geometry.size.h).max(bounds.loc.y));
                self.clear_resize(window);
                let (_, origin) = self
                    .windows
                    .iter_mut()
                    .find(|(w, _)| w == window)
                    .expect("managed window");
                *origin += location - geometry.loc;
            }
            if !restack.is_empty() || location != geometry.loc {
                restack.push((window.clone(), location));
            }
        }
        for (window, location) in restack {
            self.space.map_element(window, location, false);
        }
    }

    pub(super) fn enter_scanout(&mut self) {
        self.keyboard_active = true;
        if self.locked() {
            return;
        }
        self.pointer_inside = true;
        if self.workspaces.is_some() {
            self.focus_workspace();
        } else {
            let window = self.layers.first().map(|layer| layer.window.clone());
            self.focus(window.as_ref());
        }
        self.refocus();
    }

    pub(super) fn retire_scanout(&mut self, id: usize) {
        self.cancel_input();
        self.keyboard_active = false;
        if self.workspaces.is_none() {
            self.layers.clear();
        }
        self.remove_output(id);
    }
}
