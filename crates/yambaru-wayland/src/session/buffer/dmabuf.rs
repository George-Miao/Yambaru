//! Advertise only explicit single-plane linear RGB. Keep the supplied plane
//! index, modifier and flags intact until validated, including on create_immed.

use std::os::fd::{AsFd, OwnedFd};
use std::sync::Mutex;

use smithay::backend::allocator::Fourcc;
use wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_buffer_params_v1::{
    Error, Request, ZwpLinuxBufferParamsV1 as Params,
};
use wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_v1::{
    self, ZwpLinuxDmabufV1 as Factory,
};
use wayland_server::protocol::wl_buffer::{self, WlBuffer};
use wayland_server::protocol::wl_shm;
use wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource};
use yambaru_render::{Format, Layout, Renderer};

use super::State;

pub(super) const LINEAR: u64 = 0;
const RGB: [(Fourcc, Format); 4] = [
    (Fourcc::Argb8888, Format::Argb8888),
    (Fourcc::Xrgb8888, Format::Xrgb8888),
    (Fourcc::Argb2101010, Format::Argb2101010),
    (Fourcc::Xrgb2101010, Format::Xrgb2101010),
];

pub(in crate::session) fn shm_formats(renderer: &Renderer) -> impl Iterator<Item = wl_shm::Format> {
    RGB.into_iter().filter_map(|(fourcc, format)| {
        renderer
            .supports_shm(format)
            .then(|| smithay::wayland::shm::fourcc_to_shm_format(fourcc))
            .flatten()
    })
}

pub(super) struct Dma {
    pub layout: Layout,
    pub fd: OwnedFd,
}

pub(super) fn register(
    display: &DisplayHandle,
    renderer: &Renderer,
) -> Option<wayland_server::backend::GlobalId> {
    let formats: Vec<_> = RGB
        .iter()
        .filter(|(_, format)| renderer.accepts(*format, LINEAR))
        .map(|(code, _)| *code)
        .collect();
    (!formats.is_empty()).then(|| display.create_global::<State, Factory, _>(3, formats))
}

impl GlobalDispatch<Factory, Vec<Fourcc>> for State {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<Factory>,
        formats: &Vec<Fourcc>,
        init: &mut DataInit<'_, Self>,
    ) {
        let factory = init.init(resource, ());
        for &code in formats {
            if factory.version() >= 3 {
                factory.modifier(code as u32, 0, 0);
            } else {
                factory.format(code as u32);
            }
        }
    }
}

impl Dispatch<Factory, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &Factory,
        request: zwp_linux_dmabuf_v1::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let zwp_linux_dmabuf_v1::Request::CreateParams { params_id } = request {
            init.init(params_id, Mutex::new(Planes::default()));
        }
    }
}

#[derive(Default)]
struct Planes {
    used: bool,
    rgb: Option<Plane>,
    extra: u32,
}

struct Plane {
    fd: OwnedFd,
    offset: u32,
    stride: u32,
    modifier: u64,
}

impl Planes {
    fn add(&mut self, index: u32, plane: Plane) -> Result<(), Error> {
        if self.used {
            return Err(Error::AlreadyUsed);
        }
        match index {
            0 if self.rgb.is_none() => self.rgb = Some(plane),
            1..=3 if self.extra & (1 << index) == 0 => self.extra |= 1 << index,
            0..=3 => return Err(Error::PlaneSet),
            _ => return Err(Error::PlaneIdx),
        }
        Ok(())
    }

    fn create(
        &mut self,
        renderer: &Renderer,
        width: i32,
        height: i32,
        code: u32,
        flags: u32,
    ) -> Result<Option<Dma>, Error> {
        if std::mem::replace(&mut self.used, true) {
            return Err(Error::AlreadyUsed);
        }
        let plane = self.rgb.take().ok_or(Error::Incomplete)?;
        if self.extra != 0 {
            return Err(Error::Incomplete);
        }
        if width <= 0 || height <= 0 {
            return Err(Error::InvalidDimensions);
        }
        let (_, format) = RGB
            .into_iter()
            .find(|(fourcc, _)| *fourcc as u32 == code)
            .ok_or(Error::InvalidFormat)?;
        let layout = Layout {
            size: [width as u32, height as u32],
            format,
            offset: plane.offset,
            stride: plane.stride,
        };
        if flags != 0 || plane.modifier != LINEAR || !renderer.accepts(format, LINEAR) {
            return Ok(None);
        }
        match renderer.validate_dmabuf(layout, LINEAR, plane.fd.as_fd()) {
            Ok(()) => Ok(Some(Dma {
                layout,
                fd: plane.fd,
            })),
            Err(yambaru_render::Error::InvalidLayout) => Err(Error::OutOfBounds),
            Err(_) => Ok(None),
        }
    }
}

impl Dispatch<Params, Mutex<Planes>> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        params: &Params,
        request: Request,
        data: &Mutex<Planes>,
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let mut planes = data.lock().unwrap();
        let (immediate, width, height, format, flags) = match request {
            Request::Add {
                fd,
                plane_idx,
                offset,
                stride,
                modifier_hi,
                modifier_lo,
            } => {
                let plane = Plane {
                    fd,
                    offset,
                    stride,
                    modifier: (u64::from(modifier_hi) << 32) | u64::from(modifier_lo),
                };
                if let Err(error) = planes.add(plane_idx, plane) {
                    params.post_error(error, "invalid DMA-BUF plane");
                }
                return;
            }
            Request::Create {
                width,
                height,
                format,
                flags,
            } => (None, width, height, format, flags),
            Request::CreateImmed {
                buffer_id,
                width,
                height,
                format,
                flags,
            } => (Some(buffer_id), width, height, format, flags),
            _ => return,
        };
        let result = planes.create(
            state.buffers.renderer(),
            width,
            height,
            format,
            flags.into(),
        );
        if let Some(id) = immediate {
            // Even the fatal create_immed path has allocated a client ID.
            let dma = match result {
                Ok(Some(dma)) => Some(dma),
                other => {
                    params.post_error(
                        other.err().unwrap_or(Error::InvalidWlBuffer),
                        "invalid DMA-BUF",
                    );
                    None
                }
            };
            init.init(id, dma);
        } else {
            match result {
                Ok(Some(dma)) => {
                    match client.create_resource::<WlBuffer, _, State>(display, 1, Some(dma)) {
                        Ok(buffer) => params.created(&buffer),
                        Err(_) => params.failed(),
                    }
                }
                Ok(None) => params.failed(),
                Err(error) => params.post_error(error, "invalid DMA-BUF"),
            }
        }
    }
}

impl Dispatch<WlBuffer, Option<Dma>> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &WlBuffer,
        _: wl_buffer::Request,
        _: &Option<Dma>,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        // wl_buffer.destroy only drops the protocol reference. The committed
        // lease owns a duplicate of this exact plane through the final copy.
    }
}
