//! Reserve paired input without granting a client a button serial. The
//! displayed overlay, not a queued replacement, authorizes each choice.

use std::time::{Duration, Instant};

use smithay::input::pointer::CursorImageStatus;
use smithay::utils::{Physical, Point, Rectangle};
use yambaru_core::OutputId;
use yambaru_core::control::{Lifetime, Role};

use super::{Selection, Session, Source, State, paint};
use crate::session::layer::Band;

const LEFT: u32 = 0x110;
const RIGHT: u32 = 0x111;
const ESC: u32 = 1;
const ENTER: u32 = 28;
const C: u32 = 46;

type Pixel = Point<i32, Physical>;
type Pixels = Rectangle<i32, Physical>;

pub(super) struct Picker {
    revision: u64,
    fallback: OutputId,
    drag: Option<Drag>,
    cursor: bool,
    pub(super) expires: Instant,
}

struct Drag {
    output: OutputId,
    start: Pixel,
    click: Option<Lifetime>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::session) enum Choice {
    Output,
    Window(Lifetime),
    Region,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::session) struct Mark {
    revision: u64,
    pub area: Pixels,
    pub cursor: bool,
    pub choice: Choice,
}

impl Mark {
    pub const INK: u32 = 0xff121e2c;

    // Draw the same two-tone edge on both renderers without allocating an
    // output-sized transparent texture. Keep even a single selected pixel.
    pub fn outline(&self, mut draw: impl FnMut(Pixels, bool)) {
        let mut area = self.area;
        for white in [false, true] {
            let (w, h) = (area.size.w, area.size.h);
            if w <= 2 || h <= 2 {
                draw(area, white);
                return;
            }
            let (x, y) = (area.loc.x, area.loc.y);
            for (left, top, width, height) in [
                (x, y, w, 1),
                (x, y + h - 1, w, 1),
                (x, y + 1, 1, h - 2),
                (x + w - 1, y + 1, 1, h - 2),
            ] {
                draw(
                    Pixels::new((left, top).into(), (width, height).into()),
                    white,
                );
            }
            area = Pixels::new((x + 1, y + 1).into(), (w - 2, h - 2).into());
        }
    }
}

impl Source {
    pub(super) fn pointer(&self, state: &State) -> Pixel {
        let local = state.pointer.current_location() - self.output.current_location().to_f64();
        let hot = local.to_physical(self.scale).to_i32_round::<i32>();
        (
            hot.x.clamp(0, self.mode.size.w - 1),
            hot.y.clamp(0, self.mode.size.h - 1),
        )
            .into()
    }

    fn hovered(&self, state: &State) -> Option<Lifetime> {
        let point = state.pointer.current_location();
        if !state.pointer_inside || state.layer_hit(Band::Above, point).is_some() {
            return None;
        }
        // Check the front hit first. A protected surface must not turn a
        // click into selection of the public window underneath it.
        let front = state.layers.iter().find(|layer| {
            layer.output == Some(self.frame.head) && layer.current(state) && layer.contains(point)
        })?;
        let window = paint::allowed(state, front)?;
        (state.control()?.role(window.target()) == Some(Role::Owner)).then_some(window)
    }
}

impl Picker {
    fn output(&self, state: &State) -> OutputId {
        self.drag
            .as_ref()
            .map(|drag| drag.output)
            .or_else(|| state.pointer_output())
            .unwrap_or(self.fallback)
    }

    fn current(&self, state: &State) -> bool {
        Instant::now() < self.expires
            && state.portal_ready()
            && !state.captured()
            && !state.workspace_modal()
    }

    fn mark(&self, state: &State, source: &Source) -> Mark {
        let mut mark = Mark {
            revision: self.revision,
            area: Pixels::from_size(source.mode.size),
            cursor: self.cursor,
            choice: Choice::Output,
        };
        let point = source.pointer(state);
        if let Some(drag) = &self.drag
            && drag.start != point
        {
            let a = drag.start;
            // Both endpoints denote selected pixels. Dragging in reverse
            // produces the identical crop, including the final row/column.
            mark.area = Pixels::from_extremities(
                (a.x.min(point.x), a.y.min(point.y)),
                (a.x.max(point.x) + 1, a.y.max(point.y) + 1),
            );
            mark.choice = Choice::Region;
        } else if let Some(window) = source.hovered(state)
            && self
                .drag
                .as_ref()
                .is_none_or(|drag| drag.click == Some(window))
            && let Some(area) = source.window_area(state, window)
        {
            mark.area = area;
            mark.choice = Choice::Window(window);
        }
        mark
    }

    fn shown(&self, state: &State) -> Option<(OutputId, Mark)> {
        if !self.current(state) {
            return None;
        }
        let output = self.output(state);
        let shown = state.workspaces.as_ref()?.pick_mark(output)?;
        if shown.revision != self.revision || shown.cursor != self.cursor {
            return None;
        }
        Some((output, shown))
    }

    fn confirmed(&self, state: &State) -> Option<(OutputId, Source, Mark)> {
        let (output, shown) = self.shown(state)?;
        Some((output, state.capture_source(output)?, shown))
    }
}

impl State {
    pub(in crate::session) fn picking(&self) -> bool {
        self.cast.picker.is_some()
    }

    pub(in crate::session) fn shown_picker(&self) -> Option<OutputId> {
        let (output, _) = self.cast.picker.as_ref()?.shown(self)?;
        Some(output)
    }

    pub(in crate::session) fn start_picker(&mut self, fallback: OutputId) {
        if !self.desktop()
            || !self.portal_ready()
            || self.cast.grant.is_some()
            || self.cast.shot.is_some()
            || self.picker_blocks()
            || self
                .capture_source(self.pointer_output().unwrap_or(fallback))
                .is_none()
        {
            return;
        }
        self.cast.revision += 1;
        self.cast.picker = Some(Box::new(Picker {
            revision: self.cast.revision,
            fallback,
            drag: None,
            cursor: false,
            expires: Instant::now() + Duration::from_secs(60),
        }));
        self.suppress_shortcuts();
        self.cursor = CursorImageStatus::default_named();
        self.refocus();
        self.dirty = true;
    }

    pub(in crate::session) fn picker_mark(&self, head: usize) -> Option<Mark> {
        let picker = self.cast.picker.as_ref()?;
        let output = picker.output(self);
        if self.workspaces.as_ref()?.heads.get(&head)?.0 != output {
            return None;
        }
        Some(picker.mark(self, &self.capture_source(output)?))
    }

    pub(in crate::session) fn cancel_picker(&mut self) {
        if self.cast.picker.take().is_some() {
            self.dirty = true;
            self.refocus();
        }
    }

    pub(in crate::session) fn picker_key(&mut self, code: u32) -> bool {
        let Some(picker) = &self.cast.picker else {
            return false;
        };
        match code {
            ESC => self.cancel_picker(),
            C => {
                self.cast.picker.as_mut().unwrap().cursor = !picker.cursor;
                self.dirty = true;
            }
            ENTER if picker.drag.is_none() => {
                if let Some((output, _, shown)) = picker.confirmed(self) {
                    self.cancel_picker();
                    self.screenshot(Selection::Output(output), shown.cursor);
                }
            }
            _ => {}
        }
        true
    }

    pub(in crate::session) fn picker_press(&mut self, code: u32) -> bool {
        if !self.picker_blocks() {
            return false;
        }
        let control = self.control_mut().expect("picker on desktop");
        if control.consumed(code) {
            return true;
        }
        control.consume(code);
        if code == RIGHT {
            self.cancel_picker();
        } else if code == LEFT
            && self.pointer_inside
            && let Some((output, source, shown)) =
                self.cast.picker.as_ref().and_then(|p| p.confirmed(self))
        {
            let click = match shown.choice {
                Choice::Window(window) if source.hovered(self) == Some(window) => Some(window),
                _ => None,
            };
            self.cast.picker.as_mut().unwrap().drag = Some(Drag {
                output,
                start: source.pointer(self),
                click,
            });
        }
        true
    }

    pub(in crate::session) fn picker_motion(&mut self) {
        let Some(drag) = self.cast.picker.as_ref().and_then(|p| p.drag.as_ref()) else {
            return;
        };
        if drag.click.is_some()
            && self
                .capture_source(drag.output)
                .is_none_or(|source| source.pointer(self) != drag.start)
        {
            // Returning a drag to its start must not expand it to a window.
            self.cast
                .picker
                .as_mut()
                .unwrap()
                .drag
                .as_mut()
                .unwrap()
                .click = None;
        }
    }

    pub(in crate::session) fn picker_release(&mut self, code: u32, cancelled: bool) {
        let Some(picker) = self.cast.picker.as_ref() else {
            return;
        };
        if code != LEFT || picker.drag.is_none() {
            return;
        }
        if cancelled {
            self.cancel_picker();
            return;
        }
        let choice = picker.confirmed(self).and_then(|(output, source, shown)| {
            let mark = picker.mark(self, &source);
            let select = match mark.choice {
                Choice::Region => Selection::Region(output, mark.area),
                Choice::Window(window) if shown == mark => Selection::Window(window.target()),
                _ => return None,
            };
            Some((select, mark.cursor))
        });
        self.cancel_picker();
        if let Some((select, cursor)) = choice {
            self.screenshot(select, cursor);
        }
    }
}

impl Session {
    pub(super) fn sync_picker(&mut self) {
        if self
            .state
            .cast
            .picker
            .as_ref()
            .is_some_and(|picker| !self.portal_ready() || !picker.current(&self.state))
        {
            self.state.cancel_picker();
        }
    }
}
