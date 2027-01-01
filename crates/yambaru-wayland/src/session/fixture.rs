//! Private Lavapipe host. Only the final page-flip decision is supplied by the
//! test.

use std::env;
use std::io;
use std::time::Duration;

use smithay::output::Mode;
use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind;
use yambaru_color::{Kind as Encoding, Target as Display};
use yambaru_render::{Renderer, Target};

use super::presentation::Stamp;
use super::{Session, server};

// Reconnecting the primary must create a new queue with the same mode and
// destination, not inherit a previous generation's presentation state.
#[derive(Clone, Copy)]
pub(super) struct Primary {
    refresh: i32,
    display: Display,
}

impl Session {
    fn software(socket: &str, binding: impl FnMut() + 'static) -> io::Result<Self> {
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
        Ok(session)
    }

    pub fn bind_render(socket: &str, binding: impl FnMut() + 'static) -> io::Result<Self> {
        let mut session = Self::software(socket, binding)?;
        for (id, origin, scale, size) in [(0, 0, 1., (640, 480)), (1, 640, 1.5, (960, 720))] {
            let head = session.state.output(id, (origin, 0).into(), scale, size);
            session.add_gpu_output(id, head)?;
        }
        Ok(session)
    }

    /// Two independently paced projected outputs on the same pinned renderer.
    pub fn bind_render_workspaces(
        socket: &str,
        binding: impl FnMut() + 'static,
    ) -> io::Result<Self> {
        Self::software(socket, binding)?.projected_outputs()
    }

    /// A 120 Hz HDR10 primary beside a 60 Hz SDR workspace. Install each
    /// current mode before advertising it or creating its presentation queue.
    pub fn bind_render_mixed(socket: &str, binding: impl FnMut() + 'static) -> io::Result<Self> {
        let mut session = Self::software(socket, binding)?;
        session.fixture_primary = Some(Primary {
            refresh: 120_000,
            display: Display::hdr10(203, 1000).map_err(io::Error::other)?,
        });
        session.projected_outputs()
    }

    fn projected_outputs(mut self) -> io::Result<Self> {
        self.state.enable_render_workspaces()?;
        for id in 0..2 {
            self.add_render_workspace(id)?;
        }
        Ok(self)
    }

    pub(super) fn add_render_workspace(&mut self, id: usize) -> io::Result<()> {
        let (x, scale, size) = match id {
            0 => (0, 1., (640, 480)),
            1 => (640, 1.5, (960, 720)),
            _ => return Err(io::ErrorKind::InvalidInput.into()),
        };
        let primary = self.fixture_primary.filter(|_| id == 0);
        let origin = (x, 0).into();
        let head = if let Some(primary) = primary {
            let mode = Mode {
                size: size.into(),
                refresh: primary.refresh,
            };
            self.state.output_mode(id, origin, scale, mode)
        } else {
            self.state.output(id, origin, scale, size)
        };
        self.state.connect_workspace(id, &head, &head.name())?;
        self.add_gpu_output(id, head)?;
        if let Some(primary) = primary {
            self.fixture_target(id, primary.display)?;
        }
        Ok(())
    }

    /// Controlled readback only. No physical connector or metadata is
    /// simulated.
    pub fn bind_color(socket: &str, display: Display) -> io::Result<Self> {
        let mut session = Self::software(socket, || panic!("unexpected binding"))?;
        session.fixture_time(375);
        session.mirror(0, display)?;
        Ok(session)
    }

    pub fn mirror(&mut self, id: usize, display: Display) -> io::Result<()> {
        if self.gpu.is_none() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let head = self.state.output(id, (0, 0).into(), 1., (640, 480));
        self.add_gpu_output(id, head)?;
        self.fixture_target(id, display)
    }

    /// Reject the real queued resolve and switch to SDR before another
    /// dispatch.
    pub fn fallback(&mut self, target: Target) -> io::Result<()> {
        assert!(self.fail(target));
        self.fixture_target(target.output as usize, Display::SDR)
    }

    pub fn capture_display(&mut self, id: usize) -> io::Result<()> {
        self.fixture_export(id).map(drop)
    }

    pub fn resolved(&self, id: usize, encoding: Encoding) -> Option<(Target, &[u8])> {
        let frame = self.gpu_frame(id)?;
        let head = self.state.heads.iter().find(|head| head.id == id)?;
        let size = super::render::upright_mode(&head.output)?.size;
        assert_eq!(frame.size(), [size.w as u32, size.h as u32]);
        let bytes = match encoding {
            Encoding::Hdr10 => frame.xrgb2101010(),
            Encoding::Sdr => frame.xrgb8888(),
            Encoding::Capture => panic!("capture is not scanout"),
        }
        .expect("display resolve format")
        .expect("unready frame submitted");
        Some((frame.target, bytes))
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
                variable: false,
            },
        )
    }

    pub fn fail(&mut self, target: Target) -> bool {
        self.reject(target)
    }
}
