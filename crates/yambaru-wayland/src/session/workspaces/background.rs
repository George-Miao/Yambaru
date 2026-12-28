//! Hidden toplevel callbacks use a clock, never a synthetic presentation.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io;
use std::time::{Duration, Instant};

use rustix::time::{ClockId, clock_gettime};
use smithay::desktop::Window;
use smithay::reexports::wayland_server::Resource;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::wayland::compositor::{SurfaceAttributes, with_states};
use smithay::wayland::shell::xdg::XdgToplevelSurfaceData;
use yambaru_core::WindowId;

use super::super::scene;
use super::super::shell::{key, top};
use super::{State, invalid};

/// Exact, case-sensitive XDG app IDs. Unlisted windows stay paused offscreen.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Background(BTreeMap<String, u8>);

impl Background {
    /// At most 64 applications, each limited to 1 through 30 callbacks per
    /// second.
    pub fn new(rates: BTreeMap<String, u8>) -> io::Result<Self> {
        if rates.len() > 64 {
            return Err(invalid("at most 64 background applications are supported"));
        }
        for (app, fps) in &rates {
            if !super::valid_selector(app) {
                return Err(invalid("invalid background application ID"));
            }
            if !(1..=30).contains(fps) {
                return Err(invalid("background frame rate must be in 1..=30"));
            }
        }
        Ok(Self(rates))
    }
}

// Smithay updates the XDG role on set_app_id. Capture the value at the
// surface commit, even if the acquire fence delays its callbacks or the
// application is opted in later while its request is still outstanding.
#[derive(Default)]
struct App {
    id: String,
    revision: u64,
    deferred: bool,
}

impl State {
    pub(in crate::session) fn latch_background(surface: &WlSurface, deferred: bool) {
        with_states(surface, |data| {
            let Some(role) = data.data_map.get::<XdgToplevelSurfaceData>() else {
                return;
            };
            let role = role.lock().unwrap();
            let id = role
                .app_id
                .as_deref()
                .filter(|id| id.len() <= 255)
                .unwrap_or_default();
            let mut current = data
                .data_map
                .get_or_insert(RefCell::<App>::default)
                .borrow_mut();
            if current.id != id {
                current.id.clear();
                current.id.push_str(id);
                current.revision += 1;
            }
            current.deferred = deferred;
        });
    }
}

pub(super) fn committed_app<T>(
    window: &Window,
    read: impl FnOnce(&String) -> Option<T>,
) -> Option<T> {
    with_states(top(window).wl_surface(), |data| {
        let app = data.data_map.get::<RefCell<App>>()?.borrow();
        read(&app.id)
    })
}

fn monotonic_ms() -> u32 {
    Duration::try_from(clock_gettime(ClockId::Monotonic))
        .unwrap()
        .as_millis() as u32
}

// Direct software frames use scene time. Real-time virtual scanout supplies
// CLOCK_MONOTONIC, while the manual renderer may inject a different epoch.
// Only a confirmed receipt establishes that epoch; policy changes do not.
#[cfg(feature = "test-input")]
pub(super) enum VirtualClock {
    Scene,
    Monotonic,
    Manual(u32),
}

#[cfg(feature = "test-input")]
impl VirtualClock {
    pub(super) fn accepted(vblank: Option<u32>, manual: Option<Duration>) -> Self {
        match (vblank, manual) {
            (None, _) => Self::Scene,
            (Some(_), None) => Self::Monotonic,
            (Some(time), Some(at)) => Self::Manual(time.wrapping_sub(at.as_millis() as u32)),
        }
    }

    fn millis(&self, now: Duration) -> u32 {
        match self {
            Self::Scene => now.as_millis() as u32,
            Self::Monotonic => monotonic_ms(),
            Self::Manual(epoch) => epoch.wrapping_add(now.as_millis() as u32),
        }
    }
}

#[derive(Default)]
pub(super) struct Budget {
    policy: Background,
    pending: Vec<Request>,
    next: Option<Duration>,
}

// One clock per role, not per placement or per callback in the prefix.
struct Request {
    key: u64,
    revision: u64,
    period: Duration,
    armed: Option<(WindowId, Duration)>,
}

impl Budget {
    pub(super) fn pause(&mut self) {
        self.next = None;
        for pending in &mut self.pending {
            pending.armed = None;
        }
    }

    pub(super) fn withdraw(&mut self, key: u64) {
        if let Some(index) = self.pending.iter().position(|request| request.key == key) {
            self.pending.swap_remove(index);
            if self.pending.is_empty() {
                self.next = None;
            }
        }
    }

    pub(super) fn applied(&mut self, window: &Window) {
        with_states(top(window).wl_surface(), |data| {
            if let Some(app) = data.data_map.get::<RefCell<App>>() {
                app.borrow_mut().deferred = false;
            }
        });
        self.watch(window);
    }

    fn watch(&mut self, window: &Window) {
        if self.policy.0.is_empty() {
            return;
        }
        let key = key(window);
        let surface = top(window).wl_surface();
        let matched = with_states(surface, |data| {
            let app = data.data_map.get::<RefCell<App>>()?.borrow();
            let fps = *self.policy.0.get(&app.id)?;
            data.cached_state
                .get::<SurfaceAttributes>()
                .current()
                .frame_callbacks
                .last()?;
            Some((
                app.revision,
                Duration::from_nanos(1_000_000_000_u64.div_ceil(u64::from(fps))),
            ))
        });
        let Some((revision, period)) = matched else {
            self.withdraw(key);
            return;
        };
        if let Some(prior) = self.pending.iter_mut().find(|request| request.key == key) {
            if prior.revision != revision || prior.period != period {
                prior.revision = revision;
                prior.period = period;
                prior.armed = None;
            }
        } else {
            self.pending.push(Request {
                key,
                revision,
                period,
                armed: None,
            });
        }
    }
}

impl State {
    pub(in crate::session) fn install_background(&mut self, policy: Background) {
        let lab = self.workspaces.as_mut().expect("workspace session");
        if lab.background.policy == policy {
            return;
        }
        if policy.0.is_empty() {
            lab.background = Budget::default();
            return;
        }
        lab.background.policy = policy;
        for client in lab.clients.values() {
            lab.background.watch(&client.window);
        }
        self.update_background(false);
    }

    pub(in crate::session) fn background_deadline(&self) -> Option<Instant> {
        let next = self.workspaces.as_ref()?.background.next?;
        if self.scene_manual() {
            return (self.scene_time() >= next).then_some(self.started);
        }
        self.started.checked_add(next)
    }

    pub(in crate::session) fn pace_background(&mut self) {
        self.update_background(true);
    }

    fn update_background(&mut self, grant: bool) {
        let Some(lab) = self.workspaces.as_ref() else {
            return;
        };
        if lab.background.pending.is_empty() {
            return;
        }
        let paused = lab.displayed.is_empty() || self.navigation_blocked();
        let now = self.scene_time();
        let lab = self.workspaces.as_mut().unwrap();
        if paused {
            lab.background.pause();
            return;
        }
        let mut next: Option<Duration> = None;
        let mut timestamp = None;
        lab.background.pending.retain_mut(|request| {
            let client = &lab.clients[&request.key];
            let root = top(&client.window).wl_surface();
            if !root.is_alive() || root.client().is_none() {
                return false;
            }
            let (deferred, last) = with_states(root, |data| {
                let app = data
                    .data_map
                    .get::<RefCell<App>>()
                    .expect("committed app")
                    .borrow();
                (app.deferred, scene::last_callback(data))
            });
            let Some(last) = last else {
                return false;
            };
            // A solved placement, the old confirmed image and an in-flight
            // replacement are independent evidence of visibility. A queued
            // exclusion cannot retire the old image before its real flip.
            let Some((window, surface)) = client.family().zip(client.surface()) else {
                request.armed = None;
                return true;
            };
            if deferred
                || surface.committed().is_none()
                || lab.scene.control().outputs(window).next().is_some()
                || lab.displayed.iter().any(|(&output, shown)| {
                    surface.displayed(output).is_some()
                        || shown
                            .picture
                            .visuals
                            .iter()
                            .any(|v| v.target.placement.window == window)
                })
                || self
                    .layers
                    .iter()
                    .any(|layer| layer.window == client.window)
                || self.heads.iter().any(|head| {
                    head.queued
                        .layers
                        .iter()
                        .any(|layer| layer.window == client.window)
                        || head.queued.workspace.as_ref().is_some_and(|plan| {
                            plan.visuals()
                                .iter()
                                .any(|v| v.target.placement.window == window)
                                || plan
                                    .ghost_layers()
                                    .iter()
                                    .any(|layer| layer.window == client.window)
                        })
                })
            {
                request.armed = None;
                return true;
            }
            let due = match request.armed {
                Some((member, due)) if member == window => due,
                _ => {
                    let Some(due) = now.checked_add(request.period) else {
                        return false;
                    };
                    request.armed = Some((window, due));
                    due
                }
            };
            if grant && now >= due {
                // KMS reports visible callbacks in CLOCK_MONOTONIC. Keep
                // that epoch across visibility changes without involving
                // the vblank clock in rate control or inventing a flip.
                let time = timestamp.get_or_insert_with(|| {
                    if self.native {
                        return monotonic_ms();
                    }
                    #[cfg(feature = "test-input")]
                    {
                        lab.callback_clock.millis(now)
                    }
                    #[cfg(not(feature = "test-input"))]
                    {
                        now.as_millis() as u32
                    }
                });
                scene::complete(root, &last, *time);
                return false;
            }
            next = Some(next.map_or(due, |earliest| earliest.min(due)));
            true
        });
        lab.background.next = next;
    }
}
