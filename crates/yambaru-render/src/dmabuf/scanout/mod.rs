#[cfg(test)]
mod tests;

use std::cell::Cell;
use std::fmt;
use std::os::fd::BorrowedFd;
use std::rc::Rc;

use ash::vk;

use super::{Allocation, Plane, Support, Usage};
use crate::device::{BYTES, Gpu};
use crate::image::{Image, color};
use crate::passes::{Audience, Scene};
use crate::scene::Destination;
use crate::{Error, Format, Layout, Renderer};

/// One compositor-owned linear display buffer. Clones identify the same
/// allocation; they do not reserve it for rendering or presentation.
#[derive(Clone)]
pub struct Scanout(Rc<Buffer>);

struct Buffer {
    image: Image,
    format: Format,
    copy: Option<vk::ImageView>,
    allocation: Allocation,
    pins: Cell<u8>,
}

impl fmt::Debug for Scanout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Scanout")
            .field("format", &self.0.format)
            .field("size", &self.0.image.size)
            .field("available", &self.available())
            .finish_non_exhaustive()
    }
}

impl Support {
    fn attachment(&self, layout: Layout, copy: bool) -> Result<(&Plane, Usage), Error> {
        let plane = match layout.format {
            Format::Xrgb8888 => {
                if copy && let Some(plane) = self.copy.as_ref().filter(|p| p.fits(layout.size)) {
                    return Ok((plane, Usage::DisplayAndCopy));
                }
                &self.display
            }
            Format::Xrgb2101010 => &self.hdr,
            _ => return Err(Error::UnsupportedFormat),
        };
        Ok((
            plane.as_ref().ok_or(Error::UnsupportedModifier)?,
            Usage::Display,
        ))
    }
}

impl Renderer {
    /// Import one explicit LINEAR XR24 or XR30 plane for display writes.
    /// Requires external color attachment and sync-file export support. The
    /// descriptor remains the caller's; the image owns a separate reference.
    /// A second import of a live allocation returns [`Error::Busy`].
    ///
    /// # Safety
    /// `fd` must be a trusted, exclusively owned, single-plane allocation from
    /// this GPU with exactly `layout`, not a layout asserted by a client. No
    /// external access may overlap rendering. Submit to KMS only after GPU
    /// completion or with this frame's producer sync_file as an acquire
    /// fence. Exclude queued and current buffers from reuse until KMS has
    /// released them. These rules cover all clones and outstanding GPU work,
    /// including work abandoned before [`Self::retire`].
    pub unsafe fn import_scanout(
        &self,
        layout: Layout,
        fd: BorrowedFd<'_>,
    ) -> Result<Scanout, Error> {
        self.gpu.alive()?;
        self.gpu.track(self.scanout_inner(layout, fd))
    }

    fn scanout_inner(&self, layout: Layout, fd: BorrowedFd<'_>) -> Result<Scanout, Error> {
        let gpu = &self.gpu;
        let imports = gpu
            .imports
            .as_ref()
            .filter(|_| gpu.export.is_some())
            .ok_or(Error::UnsupportedModifier)?;
        gpu.output.check(layout.format, layout.size)?;
        let (plane, usage) = imports
            .support
            .attachment(layout, self.supports_xrgb_copy(layout.size))?;
        let (image, allocation) = self.import_image(imports, plane, layout, fd, usage)?;
        let copy = if usage == Usage::DisplayAndCopy {
            let view = vk::ImageViewCreateInfo::default()
                .image(image.handle)
                .format(BYTES)
                .view_type(vk::ImageViewType::TYPE_2D)
                .subresource_range(color());
            // SAFETY: One mutable image, 32-bit compatible view formats and
            // identity mapping. Both views support linear color writes and
            // exactly one is selected for the duration of a submission.
            Some(unsafe { gpu.raw.create_image_view(&view, None)? })
        } else {
            None
        };
        imports.live.borrow_mut().insert(allocation);
        Ok(Scanout(Rc::new(Buffer {
            image,
            format: layout.format,
            copy,
            allocation,
            pins: Cell::new(0),
        })))
    }
}

impl Scanout {
    /// No outstanding GPU submission or returned frame owns these pixels.
    /// This does not establish that KMS has stopped scanning them out.
    pub fn available(&self) -> bool {
        self.0.pins.get() == 0
    }

    pub fn same(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    /// The byte-exact copy shader requires a separate unsigned attachment
    /// view. A resolve-only buffer still supports normal display rendering.
    pub fn supports_xrgb_copy(&self) -> bool {
        self.0.copy.is_some()
    }

    pub(crate) fn image(&self) -> &Image {
        &self.0.image
    }

    pub(crate) fn reserve(&self, gpu: &Rc<Gpu>, scene: &Scene<'_>) -> Result<Write, Error> {
        let buffer = &self.0;
        if !Rc::ptr_eq(&buffer.image.gpu, gpu) {
            return Err(Error::ForeignTexture);
        }
        if scene.audience != Audience::Display || scene.plan.size != buffer.image.size {
            return Err(Error::InvalidLayout);
        }
        if scene.dest.format() != Some(buffer.format) {
            return Err(Error::UnsupportedFormat);
        }
        let view = match scene.dest {
            Destination::CopyXrgb => buffer.copy.ok_or(Error::UnsupportedFormat)?,
            Destination::Resolve { .. } => buffer.image.view,
            Destination::Linear => return Err(Error::UnsupportedFormat),
        };
        if !self.available() {
            return Err(Error::Busy);
        }
        buffer.pins.set(1);
        Ok(Write {
            output: self.clone(),
            view,
        })
    }
}

// The flight and its returned frame share a reservation. Either can go away
// first. Neither pooled slots nor retained working history own a reservation.
pub(crate) struct Write {
    pub output: Scanout,
    pub view: vk::ImageView,
}

impl Clone for Write {
    fn clone(&self) -> Self {
        let pins = &self.output.0.pins;
        pins.set(pins.get() + 1);
        Self {
            output: self.output.clone(),
            view: self.view,
        }
    }
}

impl Drop for Write {
    fn drop(&mut self) {
        let pins = &self.output.0.pins;
        pins.set(pins.get() - 1);
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        let gpu = &self.image.gpu;
        if let Some(view) = self.copy {
            // SAFETY: No frame or pending flight remains. Destroy the second
            // view before the common image and its imported memory.
            unsafe { gpu.raw.destroy_image_view(view, None) };
        }
        gpu.imports
            .as_ref()
            .expect("imported image")
            .remove(self.allocation);
    }
}
