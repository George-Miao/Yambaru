//! Mirrors are physical outputs but not logical desktops. Only the real
//! source can own clients, input or callbacks. Each public copy belongs to
//! a permission interval that cannot be recovered by restoring a name.

use std::collections::BTreeMap;

use smithay::desktop::Window;
use smithay::output::Output;
use wayland_server::Weak;
use wayland_server::protocol::wl_surface::WlSurface;
use yambaru_color::style::Style;
use yambaru_core::control::{Lifetime, Role};

use super::scene::mapped_under;
use super::{GraphicsConfig, State, shell};

// A rendering fence is not a presentation receipt. Keep only weak identities
// and placement lifetimes for pixels that contributed to the copy. The two
// reusable lists follow the pending and front KMS slots, not the source's
// scene history. They never retain a window, client buffer or frame.
#[derive(Default)]
pub(super) struct Proof(Vec<Member>);

struct Member {
    surface: Weak<WlSurface>,
    lifetime: Lifetime,
    key: u64,
}

impl Proof {
    pub(super) fn record(&mut self, surface: Weak<WlSurface>, lifetime: Lifetime, key: u64) {
        self.0.push(Member {
            surface,
            lifetime,
            key,
        });
    }

    pub(super) fn clear(&mut self) {
        self.0.clear();
    }

    fn includes(&self, key: u64) -> bool {
        self.0.iter().any(|m| m.key == key)
    }

    fn current(&self, state: &State, sink: usize, source: usize) -> bool {
        // Keep the common case linear. A newer source flip may restack
        // public surfaces, so wrap at most once for each retained actor.
        let layers = &state.layers;
        let mut next = 0;
        self.0.iter().all(|member| {
            let Ok(surface) = member.surface.upgrade() else {
                return false;
            };
            if !state.mirror_owner(member.lifetime) {
                return false;
            }
            (next..layers.len())
                .chain(0..next)
                .find(|&i| {
                    let layer = &layers[i];
                    layer.output == Some(source)
                        && layer.surface == surface
                        && layer.lifetime == Some(member.lifetime)
                })
                .is_some_and(|i| {
                    next = i + 1;
                    let layer = &layers[i];
                    !layer.preview
                        && shell::key(&layer.window) == member.key
                        && layer.current(state)
                        && !state.private_window(&layer.window)
                        && !state.mirror_hidden(sink, &layer.window)
                        && !state.transient_window(&layer.window)
                        && mapped_under(&surface, shell::top(&layer.window).wl_surface())
                })
        })
    }
}

// Focus and urgency are local UI. Preserve the shape, alpha and optical
// occlusion of the body, but don't project the local seat's emphasis.
pub(super) fn style(style: Style) -> Style {
    Style {
        ring: 0,
        shadow: 0,
        inactive_dim: 0,
        preview_dim: 0,
        ..style
    }
}

#[derive(Default)]
pub(super) struct Mirrors {
    ports: BTreeMap<usize, Port>,
    epoch: u64,
}

struct Port {
    output: Output,
    name: String,
    source: Option<usize>,
    private_apps: Vec<String>,
    // Individual permissions protect physical copies. A source repaint
    // is shared by all its sinks and can have a newer generation.
    permission: u64,
    pending: Proof,
    shown: Proof,
}

impl Mirrors {
    pub(super) fn is_empty(&self) -> bool {
        self.ports.is_empty()
    }

    pub(super) fn outputs(&self) -> impl Iterator<Item = (usize, &Output)> {
        self.ports.iter().map(|(&id, port)| (id, &port.output))
    }

    pub(super) fn source(&self, sink: usize) -> Option<usize> {
        self.ports.get(&sink)?.source
    }

    pub(super) fn permission(&self, sink: usize) -> u64 {
        self.ports[&sink].permission
    }

    pub(super) fn withdraw(&mut self, source: usize) {
        for port in self.ports.values_mut().filter(|p| p.source == Some(source)) {
            self.epoch += 1;
            port.permission = self.epoch;
        }
    }

    pub(super) fn pending(&mut self, sink: usize) -> &mut Proof {
        &mut self.ports.get_mut(&sink).unwrap().pending
    }

    pub(super) fn present(&mut self, sink: usize) {
        let port = self.ports.get_mut(&sink).unwrap();
        std::mem::swap(&mut port.shown, &mut port.pending);
        port.pending.clear();
    }

    pub(super) fn discard(&mut self, sink: usize) {
        let port = self.ports.get_mut(&sink).unwrap();
        port.pending.clear();
        port.shown.clear();
    }
}

impl State {
    pub(super) fn mirror_owner(&self, lifetime: Lifetime) -> bool {
        let target = lifetime.target();
        self.control().is_some_and(|control| {
            control.lifetime(target) == Some(lifetime) && control.role(target) == Some(Role::Owner)
        })
    }

    pub(super) fn mirror_current(&self, sink: usize, source: usize, epoch: u64) -> bool {
        !self.locked()
            && self.mirrors.ports.get(&sink).is_some_and(|port| {
                port.source == Some(source)
                    && port.permission == epoch
                    && port.shown.current(self, sink, source)
            })
    }

    pub(super) fn add_mirror(
        &mut self,
        id: usize,
        output: Output,
        source: String,
        private_apps: Vec<String>,
    ) {
        self.mirrors.ports.insert(
            id,
            Port {
                output,
                name: source,
                source: None,
                private_apps,
                permission: 0,
                pending: Proof::default(),
                shown: Proof::default(),
            },
        );
    }

    pub(super) fn reload_mirror_privacy(&mut self, config: &GraphicsConfig) {
        for port in self.mirrors.ports.values_mut() {
            let next = &config.outputs[&port.output.name()].mirror_private_apps;
            if port.private_apps != *next {
                port.private_apps.clone_from(next);
                self.mirrors.epoch += 1;
                port.permission = self.mirrors.epoch;
                self.dirty = true;
            }
        }
    }

    pub(super) fn remove_mirror(&mut self, id: usize) {
        if let Some(source) = self.mirrors.ports.remove(&id).and_then(|p| p.source) {
            self.remove_mirror_paint(source, id);
            self.dirty = true;
        }
    }

    // Resolve the whole hotplug batch. A missing or ambiguous name stays
    // black, never falls through to a replacement logical output.
    pub(super) fn sync_mirrors(&mut self) {
        for port in self.mirrors.ports.values_mut() {
            let mut matches = self
                .heads
                .iter()
                .filter(|head| head.output.name() == port.name);
            let source = matches
                .next()
                .map(|h| h.id)
                .filter(|_| matches.next().is_none());
            if source != port.source {
                self.mirrors.epoch += 1;
                port.permission = self.mirrors.epoch;
                port.source = source;
                self.dirty = true;
            }
        }
        self.lock_outputs();
    }

    pub(super) fn mirror_sinks(&self, source: usize) -> impl Iterator<Item = usize> + '_ {
        self.mirrors
            .ports
            .iter()
            .filter_map(move |(&id, port)| (port.source == Some(source)).then_some(id))
    }

    pub(super) fn mirror_epoch(&self, source: usize) -> u64 {
        self.mirrors
            .ports
            .values()
            .filter(|port| port.source == Some(source))
            .map(|port| port.permission)
            .max()
            .unwrap_or(0)
    }

    pub(super) fn mirror_hidden(&self, sink: usize, window: &Window) -> bool {
        self.mirrors.ports.get(&sink).is_none_or(|port| {
            !port.private_apps.is_empty() && self.private_for(window, &port.private_apps)
        })
    }

    pub(super) fn invalidate_mirrors(&mut self) {
        if !self.mirrors.is_empty() {
            self.mirrors.epoch += 1;
            for port in self.mirrors.ports.values_mut() {
                port.permission = self.mirrors.epoch;
            }
            self.clear_mirror_paint(None);
            self.dirty = true;
        }
    }

    // A transient or protected role can come and go within one server
    // dispatch. The sink may lag several workspace changes behind the
    // source; include both physical slots as well as the source layers.
    pub(super) fn mirror_role_changed(&mut self, root: &WlSurface) {
        if self.mirrors.is_empty() {
            return;
        }
        let key = self
            .windows
            .iter()
            .find(|(w, _)| shell::top(w).wl_surface() == root)
            .map(|(w, _)| shell::key(w));
        for port in self.mirrors.ports.values_mut() {
            let Some(source) = port.source else { continue };
            let sampled =
                key.is_some_and(|key| port.pending.includes(key) || port.shown.includes(key));
            let projected = || {
                self.heads
                    .iter()
                    .filter(|head| head.id == source)
                    .flat_map(|head| &head.queued.layers)
                    .chain(
                        self.layers
                            .iter()
                            .filter(|layer| layer.output == Some(source)),
                    )
                    .any(|layer| shell::top(&layer.window).wl_surface() == root)
            };
            if sampled || projected() {
                self.mirrors.epoch += 1;
                port.permission = self.mirrors.epoch;
                self.dirty = true;
            }
        }
    }
}
