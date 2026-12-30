use std::io;

use drm::control::{Mode, ModeFlags, ModeTypeFlags};

use crate::card;

/// An exact progressive timing, not a modeline. Only a matching DRM mode
/// supplied by this generation's connector can be programmed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoMode {
    width: u16,
    height: u16,
    refresh_mhz: u32,
}

impl VideoMode {
    pub fn new(width: u16, height: u16, refresh_mhz: u32) -> Option<Self> {
        (width != 0 && height != 0 && (1..=i32::MAX as u32).contains(&refresh_mhz)).then_some(
            Self {
                width,
                height,
                refresh_mhz,
            },
        )
    }

    fn matches(self, mode: Mode) -> bool {
        (self.width, self.height) == mode.size() && self.refresh_mhz == refresh(mode)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimingFallback {
    /// The connector did not advertise a usable match.
    Unavailable,
    /// Could not prepare, program or verify the requested black scanout.
    Rejected,
    /// Submitting or verifying the first composed frame or re-enable failed.
    Presentation,
}

pub(super) type Preferences<'a> = &'a dyn Fn(&str) -> Option<VideoMode>;

/// Retain is only issued for a proven route on an unchanged link. In
/// particular, a color restore may not try another timing if black fails.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Start {
    Requested,
    Default,
    Retain(Mode),
}

#[derive(Debug, PartialEq)]
enum Choice {
    Default,
    Unavailable,
    Custom(Mode),
}

/// Compare both candidates on reprobe. A failed request must not cause a
/// modeset loop, but a newly advertised match must not be ignored either.
#[derive(Debug, PartialEq)]
pub(super) struct Timings {
    normal: Mode,
    choice: Choice,
}

impl Timings {
    pub fn select(driver: &str, modes: &[Mode], requested: Option<VideoMode>) -> Option<Self> {
        let mut usable = modes.iter().copied().filter(|mode| {
            !mode
                .flags()
                .intersects(ModeFlags::INTERLACE | ModeFlags::DBLSCAN)
                && mode.vscan() <= 1
                && mode.size().0 != 0
                && mode.size().1 != 0
                && refresh(*mode) != 0
        });
        let normal = if driver == "vkms" {
            usable
                .clone()
                .find(|mode| mode.size() == (1280, 720) && refresh(*mode) == 60_000)?
        } else {
            usable
                .clone()
                .min_by_key(|mode| !mode.mode_type().contains(ModeTypeFlags::PREFERRED))?
        };
        let choice = match requested {
            Some(wanted) if !wanted.matches(normal) => usable
                .find(|&mode| wanted.matches(mode))
                .map_or(Choice::Unavailable, Choice::Custom),
            _ => Choice::Default,
        };
        Some(Self { normal, choice })
    }

    pub fn custom(&self, mode: Mode) -> bool {
        mode != self.normal
    }

    /// A retry after a failed first presentation or wake starts a new
    /// generation. Never retry the rejected mode, synthesize a timing or
    /// advertise a default whose own modeset failed.
    pub fn start<T>(
        &self,
        start: Start,
        mut enable: impl FnMut(Mode) -> io::Result<T>,
    ) -> io::Result<(T, Mode, Option<TimingFallback>)> {
        if let Start::Retain(mode) = start {
            return Ok((enable(mode)?, mode, None));
        }
        let fallback = match self.choice {
            Choice::Default => None,
            Choice::Unavailable => Some(TimingFallback::Unavailable),
            Choice::Custom(_) if start == Start::Default => Some(TimingFallback::Presentation),
            Choice::Custom(mode) => match enable(mode) {
                Ok(active) => return Ok((active, mode, None)),
                Err(e) if card::gone(&e) || crate::scanout::denied(&e) => return Err(e),
                Err(_) => Some(TimingFallback::Rejected),
            },
        };
        Ok((enable(self.normal)?, self.normal, fallback))
    }
}

pub(super) fn refresh(mode: Mode) -> u32 {
    let total = u64::from(mode.hsync().2) * u64::from(mode.vsync().2);
    if total == 0 {
        return 0;
    }
    let mhz = (u64::from(mode.clock()) * 1_000_000 + total / 2) / total;
    // wl_output.mode uses a signed millihertz value.
    i32::try_from(mhz).unwrap_or_default() as u32
}

#[cfg(test)]
pub(super) mod tests {
    use drm_ffi::drm_mode_modeinfo;
    use rustix::io::Errno;

    use super::*;

    pub(crate) fn panel() -> [Mode; 2] {
        [
            Mode::from(drm_mode_modeinfo {
                hdisplay: 1280,
                vdisplay: 720,
                htotal: 1650,
                vtotal: 750,
                clock: 74_250,
                ..Default::default()
            }),
            Mode::from(drm_mode_modeinfo {
                hdisplay: 1920,
                vdisplay: 1080,
                htotal: 2200,
                vtotal: 1125,
                clock: 148_352,
                type_: ModeTypeFlags::PREFERRED.bits(),
                ..Default::default()
            }),
        ]
    }

    #[test]
    fn exact_millihertz_never_round_to_another_rate_or_accept_interlacing() {
        let [small, native] = panel();
        let interlaced = Mode::from(drm_mode_modeinfo {
            flags: ModeFlags::INTERLACE.bits(),
            ..small.into()
        });
        let modes = [interlaced, small, native];
        let pick = |driver, modes: &[Mode], request| {
            Timings::select(driver, modes, request)?
                .start(Start::Requested, |_| Ok(()))
                .ok()
        };
        assert_eq!(pick("amdgpu", &modes, None), Some(((), native, None)));
        assert_eq!(pick("vkms", &modes, None), Some(((), small, None)));
        assert_eq!(pick("vkms", &[native, interlaced], None), None);
        assert_eq!(refresh(native), 59_940);
        let exact = VideoMode::new(1920, 1080, 59_940);
        assert_eq!(pick("vkms", &modes, exact), Some(((), native, None)));
        assert_eq!(
            pick("vkms", &modes, VideoMode::new(1920, 1080, 60_000)),
            Some(((), small, Some(TimingFallback::Unavailable)))
        );
        let request = VideoMode::new(1280, 720, 60_000);
        let without = [native, interlaced];
        assert_eq!(
            pick("amdgpu", &without, request),
            Some(((), native, Some(TimingFallback::Unavailable)))
        );
        assert_ne!(
            Timings::select("amdgpu", &modes, request),
            Timings::select("amdgpu", &without, request)
        );
        assert_eq!(pick("amdgpu", &modes, request), Some(((), small, None)));
    }

    #[test]
    fn only_a_working_default_can_replace_a_failed_timing() {
        let modes = panel();
        let [small, native] = modes;
        let timings = Timings::select("amdgpu", &modes, VideoMode::new(1280, 720, 60_000)).unwrap();
        for (rollback, reason) in [
            (Start::Requested, TimingFallback::Rejected),
            (Start::Default, TimingFallback::Presentation),
        ] {
            let mut attempts = Vec::new();
            let (_, actual, failure) = timings
                .start(rollback, |mode| {
                    attempts.push(mode);
                    if mode == native {
                        Ok(())
                    } else {
                        Err(Errno::NOSPC.into())
                    }
                })
                .unwrap();
            assert_eq!(
                attempts,
                if rollback == Start::Default {
                    vec![native]
                } else {
                    vec![small, native]
                }
            );
            assert_eq!((actual, failure), (native, Some(reason)));
            let error = timings
                .start(rollback, |_| Err::<(), _>(Errno::IO.into()))
                .unwrap_err();
            assert_eq!(Errno::from_io_error(&error), Some(Errno::IO));
        }
        for loss in [Errno::NODEV, Errno::ACCESS] {
            let error = timings
                .start(Start::Requested, |mode| {
                    assert_eq!(mode, small);
                    Err::<(), _>(loss.into())
                })
                .unwrap_err();
            assert_eq!(Errno::from_io_error(&error), Some(loss));
        }
    }
}
