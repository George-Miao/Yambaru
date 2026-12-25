use std::io;

use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::output::Output;
use smithay::reexports::pixman::{FormatCode, Image};

use super::{HEAD, State};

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
        self.refresh();
        self.stage(self.space.output_geometry(output).expect("mapped scanout"));
        self.draw_layers(renderer, output, &mut image, &self.queued.layers)
    }

    pub(super) fn submitted(
        &mut self,
        generation: u64,
        frame: u64,
        result: io::Result<bool>,
    ) -> io::Result<bool> {
        if matches!(result, Ok(true)) {
            self.queued.key = Some((generation, frame));
            self.dirty = false;
        } else {
            // The display may decline even after drawing into the back buffer.
            // Keep the last presented geometry and all outstanding callbacks.
            self.queued.discard();
        }
        result
    }

    pub(super) fn enter_scanout(&mut self) {
        self.pointer_inside = true;
        self.keyboard_active = true;
        let window = self.space.elements().next_back().cloned();
        self.focus(window.as_ref());
        self.refocus();
    }

    pub(super) fn retire_scanout(&mut self) {
        self.cancel_input();
        self.keyboard_active = false;
        self.queued.discard();
        self.layers.clear();
        self.remove_output(HEAD);
    }
}
