//! Pin wl_touch resources on down. A client may release or bind another
//! resource during a sequence. Neither a new resource nor a replacement
//! capability can receive motion, an up or a frame from the old one.

use smithay::input::touch::TouchHandle;
use smithay::utils::{SERIAL_COUNTER, Serial};
use smithay::wayland::compositor::CompositorHandler;
use wayland_server::Resource;
use wayland_server::backend::ObjectId;
use wayland_server::protocol::wl_touch::WlTouch;

use super::{Head, Position, State, Target, Touch, Trigger, View, point};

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

    fn view<'a>(&self, state: &'a State) -> Option<(&'a Head, View<'a>)> {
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
    streams: Vec<Stream>,
    candidates: Vec<ObjectId>,
}

impl Contacts {
    pub(super) fn new(handle: TouchHandle<State>) -> Self {
        Self {
            handle,
            held: Vec::new(),
            streams: Vec::new(),
            candidates: Vec::new(),
        }
    }

    pub(super) fn idle(&self) -> bool {
        self.streams.is_empty() && self.held.is_empty()
    }

    pub(super) fn clear(&mut self, trigger: &mut Option<Trigger>) {
        self.held.clear();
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
        match phase {
            Touch::Down {
                slot,
                position,
                time,
            } => {
                let Some(head) = state.touch_head(output) else {
                    return;
                };
                let Some(location) = point(&head.output, position) else {
                    return;
                };
                let head = head.id;
                let first = self.held.is_empty();
                self.held.push((device, slot));
                state.suppress_shortcuts();
                state.trigger = None;
                let Some(target) = state.touch_target(location, first) else {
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
                    let local = view.local(location);
                    self.down(state, finger, local, time);
                }
            }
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
                        && let Some(global) = point(&head.output, position)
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
                self.held.retain(|&id| id != (device, slot));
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
            Touch::Cancel => self.device_lost(&mut state.trigger, device),
        }
    }
}
