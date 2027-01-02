//! A connection owns its tools and their independent proximity sequences.
//! Routes are latched at proximity-in, not on button edges or profile reload.
//! A lost route drains until another physical proximity-in.

use smithay::input::pointer::CursorImageStatus;
use smithay::utils::{SERIAL_COUNTER, Serial};
use smithay::wayland::compositor::CompositorHandler;
use wayland_server::Resource;
use wayland_server::protocol::wl_surface::WlSurface;
use yambaru_core::geometry::Magnification;

use self::cursor::Cursor;
use self::mapping::Mapping;
use self::protocol::{Axes, Binding, Seat, Stream};
use super::absolute::Target;
use super::{Position, State, Trigger};
use crate::native::{Tablet, TabletInfo, Tip, Tool};
use crate::session::GrabOwner;

mod cursor;
mod mapping;
mod protocol;

#[derive(Default)]
pub(in crate::session) struct Tablets {
    seats: Vec<Seat>,
    devices: Vec<Device>,
    selected: Option<(u64, Tool)>,
}

struct Device {
    id: u64,
    name: String,
    bindings: Vec<Binding>,
    pens: Vec<Pen>,
}

struct Pen {
    kind: Tool,
    axes: Axes,
    streams: Vec<Stream>,
    proximity: Option<Proximity>,
}

pub(super) struct Proximity {
    mapping: Mapping,
    position: Option<Position>,
    last: Tablet,
    focus: Option<Focus>,
    cursor: Cursor,
    held: Held,
}

struct Focus {
    target: Target,
    scale: f64,
    serial: u32,
    press: Option<Serial>,
    local: Option<Position>,
}

enum Loss {
    Hover,
    Route,
}

#[derive(Default)]
struct Held {
    down: bool,
    buttons: Vec<u32>,
}

impl Held {
    fn active(&self) -> bool {
        self.down || !self.buttons.is_empty()
    }

    fn update(&mut self, phase: Tip) -> bool {
        match phase {
            Tip::Down if !self.down => self.down = true,
            Tip::Up if self.down => self.down = false,
            Tip::Button { code, down: true } if !self.buttons.contains(&code) => {
                self.buttons.push(code)
            }
            Tip::Button { code, down: false } => {
                let Some(index) = self.buttons.iter().position(|b| *b == code) else {
                    return false;
                };
                self.buttons.swap_remove(index);
            }
            Tip::Motion | Tip::In => (),
            _ => return false,
        }
        true
    }
}

impl State {
    pub(in crate::session) fn tablet_input(
        &mut self,
        device: u64,
        info: Option<TabletInfo<'_>>,
        sample: Tablet,
    ) {
        let mut tablets = std::mem::take(&mut self.tablets);
        tablets.sample(self, device, info, sample);
        // Taking the tablet set out above also keeps its other tools out
        // of the synchronous keyboard focus callback during a pen press.
        if matches!(sample.phase, Tip::Down | Tip::Button { down: true, .. }) {
            self.dirty |=
                tablets.focus_changed(&mut self.trigger, self.keyboard.current_focus().as_ref());
        }
        self.tablets = tablets;
    }

    // Draw the current raw sample through the camera being submitted.
    // Only a successful flip may update the grab, enter or client motion.
    pub(in crate::session) fn cursor_for_frame(
        &self,
        origin: Position,
        view: Magnification,
    ) -> Option<Position> {
        let Some(tool) = self
            .tablets
            .selected()
            .filter(|tool| tool.position.is_some())
        else {
            return Some(self.pointer.current_location());
        };
        if self.presented_magnification(tool.head())? == view {
            return tool.position;
        }
        let area = tool.mapping.area(self)?;
        if area.head.output.current_location().to_f64() != origin {
            return tool.position;
        }
        area.project(view, tool.last.position)
    }

    pub(super) fn sync_tablets(&mut self) {
        if self.tablets.devices.is_empty() {
            return;
        }
        let mut tablets = std::mem::take(&mut self.tablets);
        // Keyboard focus, pointer grabs and the confirmed layer stack can
        // all change between reports. Do not let a stationary hover keep
        // a revoked cursor, or let a refresh take over the mouse cursor.
        for device in &mut tablets.devices {
            for pen in &mut device.pens {
                let Some(tool) = &pen.proximity else { continue };
                let before = tool.cursor_key();
                let selected = tablets.selected == Some((device.id, pen.kind));
                if !pen.report(self, None) {
                    pen.end(&mut self.trigger);
                    if selected {
                        tablets.selected = None;
                        self.dirty = true;
                    }
                } else if selected
                    && pen
                        .proximity
                        .as_ref()
                        .is_some_and(|tool| before != tool.cursor_key())
                {
                    self.dirty = true;
                }
            }
        }
        self.tablets = tablets;
    }
}

impl Tablets {
    fn sample(
        &mut self,
        state: &mut State,
        device: u64,
        info: Option<TabletInfo<'_>>,
        sample: Tablet,
    ) {
        if sample.phase == Tip::In
            && let Some(info) = info
        {
            self.discover(&state.display, device, info.name, sample);
        }
        let Some(pen) = self.pen_mut(device, sample.tool) else {
            return;
        };
        if sample.phase == Tip::In {
            pen.end(&mut state.trigger);
            pen.proximity = info.and_then(|info| Proximity::start(state, info, sample));
        }
        if pen.proximity.is_none() && sample.phase != Tip::In {
            return;
        }
        if pen.report(state, Some(sample)) {
            self.selected = Some((device, sample.tool));
            state.dirty = true;
        } else {
            pen.end(&mut state.trigger);
            if self.selected == Some((device, sample.tool)) {
                self.selected = None;
                state.dirty = true;
            }
        }
    }

    fn pen_mut(&mut self, device: u64, kind: Tool) -> Option<&mut Pen> {
        self.devices
            .iter_mut()
            .find(|d| d.id == device)?
            .pens
            .iter_mut()
            .find(|p| p.kind == kind)
    }

    pub(super) fn interrupt(
        &mut self,
        trigger: &mut Option<Trigger>,
        lost: impl Fn(&Proximity) -> bool,
    ) -> bool {
        self.reconcile(trigger, |tool| lost(tool).then_some(Loss::Route))
    }

    pub(super) fn focus_changed(
        &mut self,
        trigger: &mut Option<Trigger>,
        focused: Option<&WlSurface>,
    ) -> bool {
        self.interrupt(trigger, |tool| {
            tool.mapping
                .root()
                .is_some_and(|root| Some(root) != focused)
        })
    }

    pub(super) fn revoke_surfaces(
        &mut self,
        trigger: &mut Option<Trigger>,
        revoked: impl Fn(&WlSurface) -> bool,
    ) -> bool {
        self.reconcile(trigger, |tool| {
            if tool.mapping.root().is_some_and(&revoked) {
                return Some(Loss::Route);
            }
            tool.surface()
                .is_some_and(&revoked)
                .then(|| tool.lost_surface())
        })
    }

    fn reconcile(
        &mut self,
        trigger: &mut Option<Trigger>,
        lost: impl Fn(&Proximity) -> Option<Loss>,
    ) -> bool {
        let mut changed = false;
        for device in &mut self.devices {
            for pen in &mut device.pens {
                let Some(tool) = &mut pen.proximity else {
                    continue;
                };
                let Some(reason) = lost(tool) else {
                    continue;
                };
                let selected = self.selected == Some((device.id, pen.kind));
                changed |= selected;
                tool.leave(&mut pen.streams, trigger);
                if matches!(reason, Loss::Route) {
                    pen.proximity = None;
                    if selected {
                        self.selected = None;
                    }
                }
            }
        }
        changed
    }

    pub(super) fn mouse(&mut self) -> bool {
        self.selected.take().is_some()
    }

    fn selected(&self) -> Option<&Proximity> {
        let (device, kind) = self.selected?;
        let pen = self
            .devices
            .iter()
            .find(|d| d.id == device)?
            .pens
            .iter()
            .find(|p| p.kind == kind)?;
        pen.proximity.as_ref()
    }

    pub(super) fn cursor(&self) -> Option<(&CursorImageStatus, Position)> {
        let proximity = self.selected()?;
        Some((&proximity.cursor.image, proximity.position?))
    }
}

impl Pen {
    fn end(&mut self, trigger: &mut Option<Trigger>) {
        if let Some(mut tool) = self.proximity.take() {
            tool.leave(&mut self.streams, trigger);
        }
    }

    // None reprojects the last physical sample without replaying a
    // transition or wheel delta. A grab pins the surface, not the point.
    fn report(&mut self, state: &mut State, input: Option<Tablet>) -> bool {
        let Some(tool) = self.proximity.as_mut() else {
            return false;
        };
        let sample = if let Some(sample) = input {
            tool.last = sample;
            sample
        } else {
            Tablet {
                phase: Tip::Motion,
                wheel: None,
                ..tool.last
            }
        };
        if matches!(sample.phase, Tip::Cancel | Tip::Out) || !state.absolute_available() {
            return false;
        }
        let Some(area) = tool.mapping.area(state) else {
            return false;
        };
        let on_target = tool.has_target(state, area.head);
        if !on_target && matches!(tool.lost_surface(), Loss::Route) {
            return false;
        }
        let (x, y) = sample.position;
        // An ordinary mouse click suspends hover, not proximity. Other
        // grab owners revoke delivery; no press may begin during a pause.
        let paused = state.popup_grab.is_none() && state.grabbed();
        if paused && state.grab_owner() != Some(GrabOwner::Implicit) {
            return false;
        }
        if paused || !(0.0..=1.).contains(&x) || !(0.0..=1.).contains(&y) {
            // A valid hover just outside the sensor may return without a
            // physical proximity edge. Never clamp or restart a lost grab.
            if tool.held.active()
                || !matches!(sample.phase, Tip::In | Tip::Motion)
                || !x.is_finite()
                || !y.is_finite()
            {
                return false;
            }
            tool.leave(&mut self.streams, &mut state.trigger);
            tool.position = None;
            return true;
        }
        let Some(position) = area.position(sample.position) else {
            return false;
        };
        if !on_target {
            tool.leave(&mut self.streams, &mut state.trigger);
        }
        tool.position = Some(position);
        let press = matches!(sample.phase, Tip::Down | Tip::Button { down: true, .. });
        if press {
            state.suppress_shortcuts();
            state.trigger = None;
        }
        let captured = tool.held.active();
        if !captured {
            // A physical stroke started over a blank / unbound surface also
            // owns its subsequent edges. It cannot begin halfway across.
            let activate = press && tool.mapping.root().is_none();
            let target = state
                .absolute_target(position, activate)
                .filter(|t| tool.mapping.permits(state, t));
            if target.as_ref().map(Target::surface) != tool.surface() {
                tool.leave(&mut self.streams, &mut state.trigger);
                if let Some(target) = target {
                    tool.enter(state, &mut self.streams, target);
                }
            }
        }
        if !tool.held.update(sample.phase) {
            return false;
        }
        let Some(focus) = &mut tool.focus else {
            return true;
        };
        let Some(head) = state.heads.iter().find(|h| h.id == tool.mapping.head) else {
            return false;
        };
        let Some(view) = focus.target.view(state, head) else {
            return false;
        };
        let local = if captured {
            view.local(position)
        } else {
            view.entered(position)
        };
        if input.is_none() && focus.local == Some(local) {
            return true;
        }
        focus.local = Some(local);
        let serial = matches!(sample.phase, Tip::Down | Tip::Button { .. })
            .then(|| SERIAL_COUNTER.next_serial());
        let mut delivered = false;
        for stream in &self.streams {
            if stream.entered {
                stream.report(&self.axes, sample, local, focus.scale, serial);
                delivered = true;
            }
        }
        if press && delivered {
            let serial = serial.unwrap();
            focus.press = Some(serial);
            state.trigger = Some(Trigger {
                owner: focus.target.surface().id(),
                layer: match &focus.target {
                    Target::Panel(item) => Some(item.clone()),
                    Target::Window(..) => None,
                },
                button: None,
                press: serial,
                release: None,
            });
        }
        true
    }
}

impl Proximity {
    fn start(state: &State, info: TabletInfo<'_>, sample: Tablet) -> Option<Self> {
        let mapping = Mapping::new(state, info.target)?;
        Some(Self {
            mapping,
            position: None,
            last: sample,
            focus: None,
            cursor: Cursor::default(),
            held: Held::default(),
        })
    }

    fn cursor_key(&self) -> (Option<Position>, Option<u32>) {
        (self.position, self.focus.as_ref().map(|focus| focus.serial))
    }

    pub(super) fn head(&self) -> usize {
        self.mapping.head
    }

    pub(super) fn surface(&self) -> Option<&WlSurface> {
        Some(self.focus.as_ref()?.target.surface())
    }

    fn lost_surface(&self) -> Loss {
        // On a display mapping the disappearing surface may be only a
        // menu under a hovering pen. A pressed pen must drain instead.
        if self.held.active() || self.mapping.root().is_some() {
            Loss::Route
        } else {
            Loss::Hover
        }
    }

    fn has_target(&self, state: &State, head: &crate::session::Head) -> bool {
        self.focus
            .as_ref()
            .is_none_or(|focus| focus.target.view(state, head).is_some())
    }

    fn enter(&mut self, state: &State, streams: &mut [Stream], target: Target) {
        let surface = target.surface();
        let Some(client) = surface.client() else {
            return;
        };
        let scale = state.client_compositor_state(&client).client_scale();
        let serial = SERIAL_COUNTER.next_serial().into();
        for stream in streams {
            stream.enter(serial, surface);
        }
        self.focus = Some(Focus {
            target,
            scale,
            serial,
            press: None,
            local: None,
        });
    }

    fn revoke(&mut self, trigger: &mut Option<Trigger>) {
        if let Some(focus) = &mut self.focus
            && let Some(press) = focus.press.take()
            && trigger.as_ref().is_some_and(|t| t.press == press)
        {
            *trigger = None;
        }
        self.cursor = Cursor::default();
    }

    fn leave(&mut self, streams: &mut [Stream], trigger: &mut Option<Trigger>) {
        if self.focus.is_none() {
            return;
        }
        for stream in streams {
            stream.leave(&self.held, self.last.time);
        }
        self.revoke(trigger);
        self.focus = None;
    }
}
