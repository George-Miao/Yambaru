//! Once a client buffer has an owner, output loss must not select another one.
use std::io;
use std::rc::Rc;

use yambaru_kms::{Output, RenderFile, RenderNode};
use yambaru_render::{DrmNode, Renderer};

use super::{Native, Pipeline, State};

pub(in crate::session) enum Route {
    Pending,
    Pixman,
    Display,
    Preferred {
        file: RenderFile,
        cross_device: bool,
    },
    #[cfg(feature = "test-input")]
    Lavapipe,
}

impl Route {
    pub(super) fn render_device(&self) -> Option<(u32, u32)> {
        match self {
            Self::Preferred { file, .. } => Some(file.device()),
            _ => None,
        }
    }

    pub(in crate::session) fn disconnected(&self, state: &mut State) {
        // A preferred unprivileged render file belongs to the renderer, not
        // the KMS seat. Existing clients can import timelines with no heads.
        if matches!(self, Self::Display) {
            state.buffers.set_device(&state.display, None);
        }
    }

    pub(super) fn cross_device(&self) -> bool {
        matches!(
            self,
            Self::Preferred {
                cross_device: true,
                ..
            }
        )
    }
}

fn drm((major, minor): (u32, u32)) -> DrmNode {
    DrmNode { major, minor }
}

fn verify(renderer: &Renderer, device: (u32, u32)) -> io::Result<()> {
    if !renderer
        .matches_node(drm(device))
        .map_err(io::Error::other)?
    {
        return Err(io::Error::other(
            "DRM device changed; restart the graphics session",
        ));
    }
    Ok(())
}

impl Native {
    pub(super) fn connect_renderer(
        &mut self,
        state: &mut State,
        gpu: &mut Option<Box<Pipeline>>,
        mode: &Output,
    ) -> io::Result<()> {
        match &self.route {
            Route::Pending => (),
            Route::Pixman => return Ok(()),
            #[cfg(feature = "test-input")]
            Route::Lavapipe => return Ok(()),
            Route::Display => {
                verify(state.buffers.renderer(), mode.primary)?;
                if self.screens.is_empty() {
                    let device = self.display.open_render(mode.id)?.map(Rc::new);
                    state.buffers.set_device(&state.display, device);
                }
                return Ok(());
            }
            Route::Preferred { file, cross_device } => {
                let renderer = state.buffers.renderer();
                verify(renderer, file.device())?;
                if !*cross_device {
                    // Direct scanout still requires a matching primary.
                    verify(renderer, mode.primary)?;
                }
                return file.verify();
            }
        }

        // A display can arrive after the first Smithay SHM attachment.
        self.route = Route::Pixman;
        if state.buffers.software_bound() {
            return Ok(());
        }
        if let Some(node) = state.graphics.render_node {
            match preferred(state, mode, node) {
                Ok((pipeline, route)) => {
                    self.display.pin_primary(mode.id)?;
                    self.route = route;
                    *gpu = Some(pipeline);
                    return Ok(());
                }
                Err(error) => {
                    eprintln!("Vulkan unavailable for {node}: {error}; using display defaults")
                }
            }
        }
        if mode.driver != "vkms" {
            match Renderer::new(Some(drm(mode.primary))) {
                Ok(renderer) => {
                    self.display.pin_primary(mode.id)?;
                    let device = self.display.open_render(mode.id)?.map(Rc::new);
                    *gpu = Some(Pipeline::new(state, renderer, device)?);
                    self.route = Route::Display;
                }
                Err(error) => {
                    let (major, minor) = mode.primary;
                    eprintln!("Vulkan unavailable for DRM {major}:{minor}: {error}; using Pixman");
                }
            }
        }
        Ok(())
    }
}

fn preferred(
    state: &mut State,
    mode: &Output,
    node: RenderNode,
) -> io::Result<(Box<Pipeline>, Route)> {
    let file = node.open()?;
    let renderer = Renderer::new(Some(drm(file.device()))).map_err(io::Error::other)?;
    // Primary and render minors differ even when they refer to one GPU.
    let cross_device = !renderer
        .matches_node(drm(mode.primary))
        .map_err(io::Error::other)?;
    let device = file.timeline()?;
    let pipeline = Pipeline::new(state, renderer, device)?;
    Ok((pipeline, Route::Preferred { file, cross_device }))
}
