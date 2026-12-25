//! Private Lavapipe host. Only the final page-flip decision is supplied by the test.

use std::env;
use std::io;
use std::time::Duration;

use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind;
use yambaru_render::{Renderer, Target};

use super::presentation::Stamp;
use super::{Session, server};

impl Session {
    pub fn bind_render(socket: &str, binding: impl FnMut() + 'static) -> io::Result<Self> {
        let icd = env::var("VK_DRIVER_FILES").map_err(io::Error::other)?;
        if env::var("YAMBARU_LAVAPIPE").as_ref() != Ok(&icd)
            || !icd.contains("lvp_icd")
            || icd.contains(':')
        {
            return Err(io::Error::other("pin only the Lavapipe Vulkan driver"));
        }
        let mut session = Self::create(server::bind(socket)?, "seat0", binding)?;
        let renderer = Renderer::new(None).map_err(io::Error::other)?;
        if !renderer.device_name().contains("llvmpipe") {
            return Err(io::Error::other("expected a software Vulkan device"));
        }
        eprintln!("wire compositor: {}", renderer.device_name());
        session.enable_gpu(renderer, None)?;
        for (id, origin, scale, size) in [(0, 0, 1., (640, 480)), (1, 640, 1.5, (960, 720))] {
            let head = session.state.output(id, (origin, 0).into(), scale, size);
            session.add_gpu_output(id, head)?;
        }
        Ok(session)
    }

    /// A completed SDR resolve awaiting the display controller's decision.
    pub fn submission(&self, output: usize, x: u32, y: u32) -> Option<(Target, [u8; 4])> {
        let frame = self.gpu_frame(output)?;
        let [width, height] = frame.size();
        assert!(x < width && y < height);
        let bytes = frame
            .xrgb8888()
            .expect("resolve readback")
            .expect("unready frame submitted");
        let offset = (y as usize * width as usize + x as usize) * 4;
        Some((frame.target, bytes[offset..offset + 4].try_into().unwrap()))
    }

    pub fn flip(&mut self, target: Target, time: Duration, sequence: u64) -> bool {
        self.confirm(
            target,
            Stamp {
                time,
                sequence,
                flags: Kind::empty(),
            },
        )
    }

    pub fn fail(&mut self, target: Target) -> bool {
        self.reject(target)
    }
}
