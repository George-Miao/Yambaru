//! A cover is an independent physical output image, never an overlay on a
//! workspace. Only the assigned lock tree contributes pixels or frame grants.

use std::io;

use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement;
use smithay::backend::renderer::pixman::{PixmanError, PixmanRenderer};
use smithay::backend::renderer::{Bind, Frame, Renderer, TextureFilter};
use smithay::reexports::pixman::{Box32, Image, Operation};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Physical, Point, Rectangle, Scale, Size, Transform};
use smithay::wayland::compositor::{
    SurfaceAttributes, SurfaceData, TraversalAction, with_states, with_surface_tree_upward,
};

use crate::session::projected::Raster;
use crate::session::scene::Queued;
use crate::session::{State, buffer, subsurface};

impl State {
    pub(in crate::session) fn draw_lock(
        &self,
        id: usize,
        renderer: &mut PixmanRenderer,
        image: &mut Image<'static, 'static>,
        queued: &mut Queued,
    ) -> io::Result<()> {
        queued.discard();
        blank(image)?;
        let Some(root) = self.lock_surface(id) else {
            return Ok(());
        };
        renderer
            .upscale_filter(TextureFilter::Nearest)
            .map_err(io::Error::other)?;
        let result = tree(renderer, image, root, queued);
        renderer
            .upscale_filter(TextureFilter::Linear)
            .map_err(io::Error::other)?;
        match result {
            Ok(true) => queued.drawn = Some(root.clone()),
            // A missing root or failed SHM read can occur after earlier
            // sampling bands or children below the root wrote pixels.
            Ok(false)
            | Err(
                PixmanError::BufferAccessError(_)
                | PixmanError::BufferDestroyed
                | PixmanError::IncompleteBuffer { .. }
                | PixmanError::ImportFailed
                | PixmanError::Failed(_)
                | PixmanError::UnsupportedWlPixelFormat(_)
                | PixmanError::Unsupported,
            ) => {
                queued.discard();
                blank(image)?;
            }
            Err(error) => return Err(io::Error::other(error)),
        }
        Ok(())
    }
}

fn blank(image: &mut Image<'static, 'static>) -> io::Result<()> {
    let full = Box32 {
        x1: 0,
        y1: 0,
        x2: image.width() as i32,
        y2: image.height() as i32,
    };
    // A rejected client draw can leave a clip on a reused Pixman target.
    image.set_clip_region32(None).map_err(io::Error::other)?;
    image
        .fill_boxes(Operation::Src, 0xff00_0000_u32, &[full])
        .map_err(io::Error::other)
}

fn tree(
    renderer: &mut PixmanRenderer,
    image: &mut Image<'static, 'static>,
    root: &WlSurface,
    queued: &mut Queued,
) -> Result<bool, PixmanError> {
    // Smithay retains the actual SHM attachment, not its protocol lifetime.
    // A locker may destroy wl_buffer and then commit only its indicator.
    let Some(view) = with_states(root, buffer::projected_view) else {
        return Ok(false);
    };
    let size: Size<i32, Physical> = (image.width() as i32, image.height() as i32).into();
    let clip = Rectangle::from_size(size);
    // Map the configured (rounded) logical edges onto the physical head.
    let scale = Scale {
        x: f64::from(size.w) / f64::from(view.dst.w),
        y: f64::from(size.h) / f64::from(view.dst.h),
    };
    let mut shown = false;
    let mut failure = None;
    with_surface_tree_upward(
        root,
        Point::<f64, Logical>::default(),
        |_, data, parent| match buffer::projected_view(data) {
            Some(view) if subsurface::visible(data) => {
                TraversalAction::DoChildren(*parent + view.offset.to_f64())
            }
            _ => TraversalAction::SkipChildren,
        },
        |surface, data, parent| {
            if failure.is_some() || !subsurface::visible(data) {
                return;
            }
            let Some(view) = buffer::projected_view(data) else {
                return;
            };
            let raster = if surface == root {
                Raster {
                    full: clip.to_f64(),
                    visible: clip,
                }
            } else {
                let origin = *parent + view.offset.to_f64();
                let full = Rectangle::new(origin, view.dst.to_f64()).to_physical(scale);
                let Some(visible) = full.intersection(clip.to_f64()) else {
                    return;
                };
                // Round edges, not the extent: a half-pixel origin and
                // half-pixel width can otherwise overshoot the last column.
                let start = visible.loc.to_i32_round::<i32>();
                let end = (visible.loc + visible.size.to_point()).to_i32_round::<i32>();
                let visible = Rectangle::new(start, (end - start).to_size());
                if visible.is_empty() {
                    return;
                }
                Raster { full, visible }
            };
            match draw(renderer, image, surface, data, raster) {
                Ok(true) => {
                    queued.pace(surface, data);
                    shown |= surface == root;
                }
                Ok(false) => {}
                Err(error) => failure = Some(error),
            }
        },
        |_, _, _| true,
    );
    failure.map_or(Ok(shown), Err)
}

fn draw(
    renderer: &mut PixmanRenderer,
    image: &mut Image<'static, 'static>,
    surface: &WlSurface,
    data: &SurfaceData,
    raster: Raster,
) -> Result<bool, PixmanError> {
    let Some(element) = WaylandSurfaceRenderElement::from_surface(
        renderer,
        surface,
        data,
        Default::default(),
        1.,
        Kind::Unspecified,
    )?
    else {
        return Ok(false);
    };
    let (transform, source) = {
        let mut attrs = data.cached_state.get::<SurfaceAttributes>();
        let current = attrs.current();
        let transform = Transform::from(current.buffer_transform).invert();
        let source = element
            .view()
            .src
            .to_physical(f64::from(current.buffer_scale));
        (transform, source)
    };
    let size = (image.width() as i32, image.height() as i32).into();
    let mut target = renderer.bind(image)?;
    let mut frame = renderer.render(&mut target, size, Transform::Normal)?;
    raster.paint(&element, &mut frame, transform, source)?;
    let _ = frame.finish()?;
    Ok(true)
}
