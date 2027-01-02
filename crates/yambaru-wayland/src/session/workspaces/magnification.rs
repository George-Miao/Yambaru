//! The mouse and cursor live in source coordinates. Anchoring the display
//! transform there keeps a click on the same texel as the drawn cursor.
//! Absolute devices instead invert the last presented transform.

use smithay::reexports::pixman::Image;
use yambaru_core::OutputId;
use yambaru_core::geometry::{Magnification, Zoom};

use super::State;
use crate::session::render::upright_mode;

impl State {
    pub(in crate::session) fn magnifying(&self) -> bool {
        self.workspaces
            .as_ref()
            .is_some_and(|lab| lab.zoom != Zoom::default())
    }

    // A seat has a logical pointer even on a keyboard-only machine. Native
    // activation also marks that synthetic position as inside the desktop.
    pub(in crate::session) fn pointer_device(&mut self, present: bool) {
        if let Some(lab) = &mut self.workspaces
            && lab.pointer_device != present
        {
            lab.pointer_device = present;
            self.dirty |= lab.zoom != Zoom::default();
        }
    }

    pub(in crate::session) fn adjust_zoom(&mut self, change: fn(Zoom) -> Zoom) {
        if let Some(lab) = &mut self.workspaces {
            let next = change(lab.zoom);
            if next != lab.zoom {
                lab.zoom = next;
                self.dirty = true;
            }
        }
    }

    // A touch outside an on-demand panel can return the keyboard to an
    // idle display without changing either display's surface tree.
    pub(in crate::session) fn zoom_focus_changed(&mut self) {
        if let Some(lab) = &self.workspaces
            && lab.zoom != Zoom::default()
            && (!lab.pointer_device || self.pointed_head().is_none())
        {
            self.dirty = true;
        }
    }

    // An on-demand panel borrows the keyboard while the workspace keeps
    // its previous owner for restoration after the panel closes.
    fn keyboard_panel_output(&self) -> Option<OutputId> {
        if !self.layer_focused() {
            return None;
        }
        let panel = self.displayed_layer(&self.keyboard.current_focus()?)?;
        let head = self.heads.iter().find(|head| {
            head.shell
                .iter()
                .any(|item| std::rc::Rc::ptr_eq(item, panel))
        })?;
        Some(self.workspaces.as_ref()?.heads.get(&head.id)?.0)
    }

    pub(super) fn frame_magnification(&self, id: usize, output: OutputId) -> Magnification {
        let lab = self.workspaces.as_ref().unwrap();
        let zoom = lab.zoom;
        // Never crop the lock, sharing indicator or source-selection prompt.
        if zoom == Zoom::default()
            || self.locked()
            || self.picking()
            || self.cast_frame(id).is_some()
        {
            return Magnification::default();
        }
        let pointer = if lab.pointer_device {
            self.pointed_head()
        } else {
            None
        };
        let active = pointer
            .map(|(output, _)| output)
            .or_else(|| self.keyboard_panel_output())
            .or_else(|| self.shortcut_output());
        // Heads flip independently. The old view, including a queued zoom
        // that may still reach scanout, owns the camera until retirement.
        if active != Some(output)
            || lab
                .displayed
                .iter()
                .any(|(&other, shown)| other != output && shown.magnification.shift() != 0)
            || self.heads.iter().any(|head| {
                head.id != id
                    && head
                        .queued
                        .workspace
                        .as_ref()
                        .is_some_and(|frame| frame.magnification.shift() != 0)
            })
        {
            return Magnification::default();
        }
        let head = &self.heads.iter().find(|head| head.id == id).unwrap().output;
        let size = upright_mode(head).expect("mapped output").size;
        let anchor = if pointer.is_some() {
            let local = self.pointer.current_location() - head.current_location().to_f64();
            let point = local.to_physical(head.current_scale().fractional_scale());
            [point.x, point.y]
        } else {
            [f64::from(size.w) / 2., f64::from(size.h) / 2.]
        };
        zoom.view([size.w as u32, size.h as u32], anchor)
            .unwrap_or_default()
    }

    pub(in crate::session) fn presented_magnification(&self, id: usize) -> Option<Magnification> {
        let Some(lab) = &self.workspaces else {
            return Some(Magnification::default());
        };
        let output = lab.heads.get(&id)?.0;
        Some(lab.displayed.get(&output)?.magnification)
    }
}

pub(super) fn apply(image: &mut Image<'_, '_>, view: Magnification) {
    if view.shift() == 0 {
        return;
    }
    let (w, h, stride) = (image.width(), image.height(), image.stride() / 4);
    // SAFETY: The virtual XR24 canvas is tightly packed. A native slot
    // instead lends exclusive, initialized and aligned storage including
    // its row padding. All Pixman frames have finished before this call.
    let pixels = unsafe { std::slice::from_raw_parts_mut(image.data(), (h - 1) * stride + w) };
    expand(pixels, w, h, stride, view);
}

// A destination before the anchor samples itself or a pixel to its right;
// after the anchor it samples itself or a pixel to its left. Work from the
// edges inward so the middle samples survive until their last use. Expand
// only the source rows, then duplicate whole rows without copying padding.
fn expand(pixels: &mut [u32], w: usize, h: usize, stride: usize, view: Magnification) {
    let shift = view.shift();
    let [left, top] = view.pan().map(|n| n as usize);
    let order = |extent, pan| {
        let anchor = pan / ((1_usize << shift) - 1);
        (0..anchor).chain((anchor..extent).rev())
    };
    for y in (top >> shift)..=((top + h - 1) >> shift) {
        let row = &mut pixels[y * stride..][..w];
        for x in order(w, left) {
            row[x] = row[(x + left) >> shift];
        }
    }
    for y in order(h, top) {
        let source = (y + top) >> shift;
        if y != source {
            let start = source * stride;
            pixels.copy_within(start..start + w, y * stride);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Zoom, expand};

    #[test]
    fn odd_viewports_sample_original_texels_and_leave_slot_padding_alone() {
        for [w, h] in [[1_usize, 1], [3, 2], [8, 5], [9, 7]] {
            let stride = w + 3;
            let original: Vec<_> = (0..(stride * h) as u32).collect();
            let mut output = original.clone();
            let mut zoom = Zoom::default();
            for travel in [1, 3, 7] {
                zoom = zoom.increased();
                for left in 0..=w * travel {
                    for top in 0..=h * travel {
                        let anchor = [left, top].map(|n| n as f64 / travel as f64);
                        let view = zoom.view([w as u32, h as u32], anchor).unwrap();
                        output.copy_from_slice(&original);
                        expand(&mut output, w, h, stride, view);
                        for (i, &pixel) in output.iter().enumerate() {
                            let x = i % stride;
                            let expected = if x < w {
                                let [u, v] = view.source([x as u32, (i / stride) as u32]);
                                original[v as usize * stride + u as usize]
                            } else {
                                original[i]
                            };
                            assert_eq!(pixel, expected, "{view:?} at {i} in {w}x{h}");
                        }
                    }
                }
            }
        }
    }
}
