//! Opt-in primary presentation. Never infer scanout from a plan or an
//! accepted commit: only the controller can identify the latched primary.

use std::io;
use std::os::fd::{AsFd, BorrowedFd};

use yambaru_kms::{DirectFailure, DirectSource, FlipMode};
use yambaru_render::Target;

use super::{Activation, Native, NativeStatus, Screen};
use crate::session::buffer::Plane;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectReason {
    Disabled,
    Software,
    Unsettled,
    Locked,
    NotFullscreen,
    Geometry,
    Color,
    Effects,
    Capture,
    Cursor,
    Layers,
    Private,
    NoBuffer,
    Layout,
    Import,
    Framebuffer,
    Test,
    Commit,
}

impl From<DirectFailure> for DirectReason {
    fn from(failure: DirectFailure) -> Self {
        match failure {
            DirectFailure::Unavailable => Self::Unsettled,
            DirectFailure::Layout => Self::Layout,
            DirectFailure::Import => Self::Import,
            DirectFailure::Framebuffer => Self::Framebuffer,
            DirectFailure::Test => Self::Test,
            DirectFailure::Commit => Self::Commit,
        }
    }
}

impl AsFd for Plane {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.read.dmabuf().expect("only DMA-BUFs supply planes")
    }
}

impl DirectSource for Plane {
    fn abandon(self: Box<Self>) {
        self.read.abandon();
    }
}

impl Screen {
    fn accepts_offers(&self) -> bool {
        self.direct_scanout
            && self.ready()
            && self.head.current_transform() == smithay::utils::Transform::Normal
            && self.head.current_scale().fractional_scale() == 1.
            && self
                .destination()
                .is_ok_and(|target| target == Some(yambaru_color::Target::SDR))
    }

    pub(super) fn direct_reason(&self, status: &NativeStatus<'_>) -> Option<DirectReason> {
        if !self.direct_scanout {
            Some(DirectReason::Disabled)
        } else if status.state.locked() {
            Some(DirectReason::Locked)
        } else if !status.vulkan {
            Some(DirectReason::Software)
        } else if status.route.cross_device() {
            // This is a route constraint, not a failed scanout attempt.
            None
        } else if !status.active || !self.ready() {
            Some(DirectReason::Unsettled)
        } else {
            self.direct_reason
        }
    }
}

impl Native {
    // Both client-buffer retention and plane submission must take this gate.
    // Cross-device presentation always uses the acquired, immutable copy.
    fn can_scan_out(&self) -> bool {
        self.seat == Activation::Ready && !self.paused() && !self.route.cross_device()
    }

    pub(in crate::session) fn primary_enabled(&self) -> bool {
        self.can_scan_out() && self.screens.iter().any(Screen::accepts_offers)
    }

    pub(in crate::session) fn accepts_offers(&self, id: usize) -> bool {
        self.screens
            .iter()
            .any(|s| s.mode.id.get() as usize == id && s.accepts_offers())
    }

    pub(in crate::session) fn wants_plane(&self, id: usize) -> bool {
        self.can_scan_out()
            && self
                .screens
                .iter()
                .any(|s| s.mode.id.get() as usize == id && s.direct_scanout && s.ready())
    }

    pub(in crate::session) fn return_for_capture(&mut self, id: usize) {
        let screen = self
            .screens
            .iter_mut()
            .find(|s| s.mode.id.get() as usize == id)
            .unwrap();
        screen.direct_reason = Some(DirectReason::Capture);
    }

    pub(in crate::session) fn try_primary(
        &mut self,
        target: Target,
        candidate: impl FnOnce() -> Result<(Plane, bool), DirectReason>,
    ) -> io::Result<Option<FlipMode>> {
        let screen = self
            .screens
            .iter_mut()
            .find(|s| s.mode.id.get() == target.output)
            .ok_or(io::ErrorKind::NotFound)?;
        if !screen.direct_scanout {
            return Ok(None);
        }
        let id = screen.mode.id;
        let result = if !screen.ready() {
            Err(DirectReason::Unsettled)
        } else if screen.head.current_transform() != smithay::utils::Transform::Normal {
            Err(DirectReason::Geometry)
        } else {
            match candidate() {
                Ok(_) if self.display.vrr(id)?.pending => Err(DirectReason::Unsettled),
                Ok((plane, hint)) => {
                    let layout = plane.layout;
                    let mode = if screen.allow_tearing && hint {
                        FlipMode::Async
                    } else {
                        FlipMode::Sync
                    };
                    self.display
                        .present_direct(id, target.frame, plane, layout.size, layout.stride, mode)?
                        .map_err(DirectReason::from)
                }
                Err(reason) => Err(reason),
            }
        };
        screen.direct_reason = result.err();
        if result.is_ok() {
            // Neither composited slot describes this image any more.
            screen.damage = None;
        }
        Ok(result.ok())
    }
}
