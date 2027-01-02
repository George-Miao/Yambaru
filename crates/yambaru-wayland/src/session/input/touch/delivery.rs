//! Pin wl_touch resources on down. A client may release or bind another
//! resource during a sequence. Neither a new resource nor a replacement
//! capability can receive motion, an up or a frame from the old one.

use smithay::input::touch::TouchHandle;
use smithay::utils::{SERIAL_COUNTER, Serial};
use smithay::wayland::compositor::CompositorHandler;
use wayland_server::Resource;
use wayland_server::backend::ObjectId;
use wayland_server::protocol::wl_touch::WlTouch;

use super::{Head, Plane, Position, State, Target, Touch, Trigger};

#[derive(Clone)]
pub(super) struct Finger {
    pub device: u64,
    pub slot: u32,
    pub head: usize,
    pub target: Target,
    press: Serial,
}

impl Finger {
    fn matches(&self, device: u64, slot: u32) -> bool {
        self.device == device && self.slot == slot
    }

    fn view<'a>(&self, state: &'a State) -> Option<(&'a Head, Plane<'a>)> {
        let head = state.heads.iter().find(|head| head.id == self.head)?;
        Some((head, self.target.view(state, head)?))
    }
}

struct Stream {
    resource: WlTouch,
    fingers: Vec<Finger>,
    pending: Option<u64>,
}

impl Stream {
    fn owns(&self, serial: Serial) -> bool {
        self.fingers.iter().any(|f| f.press == serial)
    }

    fn cancel(&self) {
        if self.resource.is_alive() {
            if self.fingers.is_empty() {
                self.resource.frame();
            } else {
                self.resource.cancel();
            }
        }
    }
}

pub(in crate::session) struct Contacts {
    handle: TouchHandle<State>,
    // Focus is chosen once per physical sequence, even if the first app
    // has not requested wl_touch or its last binding disappears.
    held: Vec<(u64, u32)>,
    // A compositor contact cannot turn into a client down, or vice versa,
    // until all contacts have lifted. Dismissal drains the old sequence.
    intercepted: bool,
    streams: Vec<Stream>,
    candidates: Vec<ObjectId>,
}

impl Contacts {
    pub(super) fn new(handle: TouchHandle<State>) -> Self {
        Self {
            handle,
            held: Vec::new(),
            intercepted: false,
            streams: Vec::new(),
            candidates: Vec::new(),
        }
    }

    pub(super) fn idle(&self) -> bool {
        self.streams.is_empty() && self.held.is_empty()
    }

    pub(super) fn clear(&mut self, trigger: &mut Option<Trigger>) {
        self.held.clear();
        self.interrupt(trigger);
    }

    pub(super) fn interrupt(&mut self, trigger: &mut Option<Trigger>) {
        self.intercepted = true;
        self.retire(trigger, |_| true);
    }

    pub(super) fn device_lost(&mut self, trigger: &mut Option<Trigger>, device: u64) {
        self.held.retain(|&(source, _)| source != device);
        self.cancel(trigger, |finger| finger.device == device);
        self.frame(device);
    }

    // Cancellation applies to all points of a wl_touch, even when several
    // devices participate. Do not interrupt independent clients.
    pub(super) fn cancel(&mut self, trigger: &mut Option<Trigger>, lost: impl Fn(&Finger) -> bool) {
        self.retire(trigger, |stream| {
            !stream.resource.is_alive() || stream.fingers.iter().any(&lost)
        });
    }

    fn retire(&mut self, trigger: &mut Option<Trigger>, lost: impl Fn(&Stream) -> bool) {
        let mut revoked = false;
        self.streams.retain(|stream| {
            if !lost(stream) {
                return true;
            }
            revoked |= trigger.as_ref().is_some_and(|t| stream.owns(t.press));
            stream.cancel();
            false
        });
        // Multiple bindings receive the same down serial. Releasing a single
        // wl_touch doesn't invalidate a popup request on a surviving binding.
        if revoked
            && trigger
                .as_ref()
                .is_some_and(|t| !self.streams.iter().any(|s| s.owns(t.press)))
        {
            *trigger = None;
        }
    }

    pub(super) fn reconcile(&mut self, state: &mut State) {
        let mut trigger = state.trigger.take();
        self.cancel(&mut trigger, |finger| finger.view(state).is_none());
        state.trigger = trigger;
    }

    fn frame(&mut self, device: u64) {
        self.streams.retain_mut(|stream| {
            if stream.pending == Some(device) {
                stream.resource.frame();
                stream.pending = None;
            }
            !stream.fingers.is_empty() || stream.pending.is_some()
        });
    }

    // Smithay keeps its touch resource list private. Resolve the receiving
    // client's objects outside the backend lock and only on a new down.
    fn down(&mut self, state: &mut State, finger: Finger, local: Position, time: u32) {
        let surface = finger.target.surface();
        let Some(client) = surface.client() else {
            return;
        };
        let scale = state.client_compositor_state(&client).client_scale();
        let _ = state
            .display
            .backend_handle()
            .with_all_objects_for(client.id(), |id| {
                if id.interface().name == WlTouch::interface().name {
                    self.candidates.push(id);
                }
            });
        let mut delivered = false;
        for id in self.candidates.drain(..) {
            let Ok(resource) = WlTouch::from_id(&state.display, id) else {
                continue;
            };
            if TouchHandle::<State>::from_resource(&resource).as_ref() != Some(&self.handle) {
                continue;
            }
            let stream = match self.streams.iter_mut().find(|s| s.resource == resource) {
                Some(stream) => stream,
                None => {
                    self.streams.push(Stream {
                        resource,
                        fingers: Vec::new(),
                        pending: None,
                    });
                    self.streams.last_mut().unwrap()
                }
            };
            stream.resource.down(
                finger.press.into(),
                time,
                surface,
                finger.slot as i32,
                local.x * scale,
                local.y * scale,
            );
            stream.fingers.push(finger.clone());
            stream.pending = Some(finger.device);
            delivered = true;
        }
        if delivered {
            state.trigger = Some(Trigger {
                owner: surface.id(),
                layer: match finger.target {
                    Target::Panel(item) => Some(item),
                    Target::Window(..) => None,
                },
                button: None,
                press: finger.press,
                release: None,
            });
        }
    }

    pub(super) fn event(
        &mut self,
        state: &mut State,
        device: u64,
        output: Option<&str>,
        phase: Touch,
    ) {
        let clients = state.accepts_absolute();
        if clients {
            self.reconcile(state);
        } else {
            self.interrupt(&mut state.trigger);
        }
        if let Touch::Up { slot, .. } = phase {
            self.held.retain(|&id| id != (device, slot));
        }
        match phase {
            Touch::Cancel => {
                self.device_lost(&mut state.trigger, device);
                state.cancel_overview_touch(Some(device));
            }
            Touch::Down {
                slot,
                position,
                time,
            } => {
                let first = self.held.is_empty();
                if first {
                    self.intercepted = !clients;
                }
                let head = state.absolute_head(output);
                // A mapped finger occupies the first-contact slot even
                // before a flip authorizes a hit. Intercepted sequences
                // also drain fingers from unmapped devices.
                if self.intercepted || head.is_some() {
                    self.held.push((device, slot));
                }
                let start = head
                    .filter(|head| !state.awaiting_group_frame(head.id))
                    .and_then(|head| Some((head.id, state.mapped_panel(head)?.point(position)?)));
                let Some((head, location)) = start else {
                    state.cancel_overview_touch(None);
                    return;
                };
                state.suppress_shortcuts();
                state.trigger = None;
                if self.intercepted {
                    state.overview_down(device, slot, head, location, first);
                    return;
                }
                let Some(target) = state.absolute_target(location, first) else {
                    return;
                };
                let finger = Finger {
                    device,
                    slot,
                    head,
                    target,
                    press: SERIAL_COUNTER.next_serial(),
                };
                if let Some((_, view)) = finger.view(state) {
                    let local = view.entered(location);
                    self.down(state, finger, local, time);
                }
            }
            _ if self.intercepted => state.overview_touch(device, phase),
            Touch::Motion {
                slot,
                position,
                time,
            } => {
                for stream in &mut self.streams {
                    let Some(finger) = stream.fingers.iter().find(|f| f.matches(device, slot))
                    else {
                        continue;
                    };
                    if let Some((head, view)) = finger.view(state)
                        && let Some(panel) = state.mapped_panel(head)
                        && let Some(global) = panel.point(position)
                        && let Some(client) = stream.resource.client()
                    {
                        let scale = state.client_compositor_state(&client).client_scale();
                        let local = view.local(global);
                        stream
                            .resource
                            .motion(time, slot as i32, local.x * scale, local.y * scale);
                        stream.pending = Some(device);
                    }
                }
            }
            Touch::Up { slot, time } => {
                let serial = SERIAL_COUNTER.next_serial();
                for stream in &mut self.streams {
                    let Some(index) = stream.fingers.iter().position(|f| f.matches(device, slot))
                    else {
                        continue;
                    };
                    stream.fingers.swap_remove(index);
                    stream.resource.up(serial.into(), time, slot as i32);
                    stream.pending = Some(device);
                }
            }
            Touch::Frame => self.frame(device),
        }
    }
}
