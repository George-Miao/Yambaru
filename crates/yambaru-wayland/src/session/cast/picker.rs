//! Reserve paired input without granting a client a button serial. The
//! displayed overlay, not a queued replacement, authorizes each choice.

use std::task::Poll;
use std::time::{Duration, Instant};

use smithay::input::pointer::CursorImageStatus;
use smithay::utils::{Physical, Point, Rectangle};
use yambaru_core::OutputId;
use yambaru_core::control::{Lifetime, Role, Target};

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
    task: Task,
    drag: Option<Drag>,
    cursor: bool,
    pub(super) expires: Instant,
}

/// A one-shot desktop selection. The target of a color sample is evidence
/// for the publisher, not part of the public color reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Picked {
    Window(Target),
    Color { target: Target, rgb: [u8; 3] },
}

enum Task {
    Screenshot,
    Window,
    Color,
    // Bind the whole transaction to the clicked lifetime and geometry.
    // The preview and final reply carry one immutable sample, never a
    // second read of a window that could have changed after the preview.
    Reading(Mark),
    Review(Mark),
    Submitted(Mark),
}

impl Task {
    fn prompt(&self) -> Prompt {
        match self {
            Self::Screenshot => Prompt::Screenshot,
            Self::Window => Prompt::PickWindow,
            Self::Color => Prompt::PickColor,
            Self::Reading(mark) | Self::Review(mark) | Self::Submitted(mark) => mark.prompt,
        }
    }

    fn selection(&self) -> Option<&Mark> {
        match self {
            Self::Reading(mark) | Self::Review(mark) | Self::Submitted(mark) => Some(mark),
            Self::Screenshot | Self::Window | Self::Color => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::session) enum Prompt {
    Screenshot,
    PickWindow,
    ShareWindow,
    PickColor,
    ReadingColor,
    ShareColor([u8; 3]),
}

impl Prompt {
    fn color(self) -> bool {
        matches!(
            self,
            Self::PickColor | Self::ReadingColor | Self::ShareColor(_)
        )
    }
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
    pub prompt: Prompt,
}

impl Mark {
    pub const INK: u32 = 0xff121e2c;

    // Draw the same two-tone edge on both renderers without allocating an
    // output-sized transparent texture. Keep even a single selected pixel.
    pub fn outline(&self, mut draw: impl FnMut(Pixels, bool)) {
        if self.prompt != Prompt::Screenshot && self.choice == Choice::Output {
            return;
        }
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
    // Readback retires the shot, not its contributors. No other copy can
    // start while the color is awaiting review or delivery.
    pub(super) fn sample_permitted(&self, state: &State) -> bool {
        !matches!(self.task.prompt(), Prompt::ShareColor(_)) || state.cast.sampled.permitted(state)
    }

    fn output(&self, state: &State) -> OutputId {
        self.drag
            .as_ref()
            .map(|drag| drag.output)
            .or_else(|| state.pointer_output())
            .unwrap_or(self.fallback)
    }

    fn current(&self, state: &State) -> bool {
        if Instant::now() >= self.expires
            || !state.portal_ready()
            || state.captured()
            || state.workspace_modal()
        {
            return false;
        }
        if matches!(self.task, Task::Screenshot) {
            return true;
        }
        !state.layer_focused()
            && state
                .picker_source(self.output(state), &self.task)
                .is_some_and(|source| {
                    self.task
                        .selection()
                        .is_none_or(|selection| self.mark(state, &source) == *selection)
                })
    }

    fn mark(&self, state: &State, source: &Source) -> Mark {
        let mut mark = Mark {
            revision: self.revision,
            area: Pixels::from_size(source.mode.size),
            cursor: self.cursor,
            choice: Choice::Output,
            prompt: self.task.prompt(),
        };
        let point = source.pointer(state);
        if let Some(drag) = &self.drag
            && drag.start != point
            && matches!(self.task, Task::Screenshot)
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
            mark.area = if mark.prompt.color() {
                // Use the crosshair's upright physical hotspot, including
                // fractional rounding and clamping at the output edges.
                if !area.contains(point) {
                    return mark;
                }
                Pixels::new(point, (1, 1).into())
            } else {
                area
            };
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
        if shown.revision != self.revision
            || shown.cursor != self.cursor
            || shown.prompt != self.task.prompt()
            || self
                .task
                .selection()
                .is_some_and(|selection| *selection != shown)
        {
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

    pub(in crate::session) fn shown_picker(&self) -> Option<(OutputId, Prompt)> {
        let (output, mark) = self.cast.picker.as_ref()?.shown(self)?;
        Some((output, mark.prompt))
    }

    fn picker_source(&self, output: OutputId, task: &Task) -> Option<Source> {
        let source = self.capture_source(output)?;
        if matches!(task, Task::Screenshot) {
            return Some(source);
        }
        self.workspaces.as_ref()?.capture_page(source.frame.head)?;
        let fits = if task.prompt().color() {
            self.color_prompt_fits(&source.output)
        } else {
            self.window_prompt_fits(&source.output)
        };
        fits.then_some(source)
    }

    pub(in crate::session) fn start_picker(&mut self, fallback: OutputId) {
        self.open_picker(fallback, Task::Screenshot);
    }

    fn open_picker(&mut self, fallback: OutputId, task: Task) -> bool {
        if !self.desktop()
            || !self.portal_ready()
            || self.cast.grant.is_some()
            || self.cast.shot.is_some()
            || self.picker_blocks()
        {
            return false;
        }
        let output = self.pointer_output().unwrap_or(fallback);
        if self.picker_source(output, &task).is_none() {
            return false;
        }
        self.cast.revision += 1;
        self.cast.picker = Some(Box::new(Picker {
            revision: self.cast.revision,
            fallback,
            task,
            drag: None,
            cursor: false,
            expires: Instant::now() + Duration::from_secs(60),
        }));
        self.suppress_shortcuts();
        self.cursor = CursorImageStatus::default_named();
        self.refocus();
        self.dirty = true;
        true
    }

    pub(in crate::session) fn picker_mark(&self, head: usize) -> Option<Mark> {
        let picker = self.cast.picker.as_ref()?;
        let output = picker.output(self);
        if self.workspaces.as_ref()?.heads.get(&head)?.0 != output {
            return None;
        }
        let source = self.picker_source(output, &picker.task)?;
        let mark = picker.mark(self, &source);
        if picker
            .task
            .selection()
            .is_some_and(|selection| mark != *selection)
        {
            return None;
        }
        Some(mark)
    }

    pub(in crate::session) fn cancel_pick(&mut self) {
        if self
            .cast
            .picker
            .as_ref()
            .is_some_and(|picker| !matches!(picker.task, Task::Screenshot))
        {
            self.cancel_picker();
        }
    }

    pub(in crate::session) fn cancel_picker(&mut self) {
        if let Some(picker) = self.cast.picker.take() {
            if matches!(picker.task, Task::Reading(_)) {
                self.cancel_sample();
            }
            self.dirty = true;
            self.refocus();
        }
    }

    pub(in crate::session) fn picker_key(&mut self, code: u32) -> bool {
        let Some(picker) = &self.cast.picker else {
            return false;
        };
        match (code, &picker.task) {
            (ESC, _) => self.cancel_picker(),
            (C, Task::Screenshot) => {
                self.cast.picker.as_mut().unwrap().cursor = !picker.cursor;
                self.dirty = true;
            }
            (ENTER, Task::Review(mark)) if picker.shown(self).is_some() => {
                self.cast.picker.as_mut().unwrap().task = Task::Submitted(*mark);
            }
            (ENTER, Task::Screenshot) if picker.drag.is_none() => {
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
            && let Some(picker) = &self.cast.picker
            && picker.task.selection().is_none()
            && let Some((output, source, shown)) = picker.confirmed(self)
            && (matches!(picker.task, Task::Screenshot) || shown == picker.mark(self, &source))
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
        let Some(picker) = &self.cast.picker else {
            return;
        };
        if picker.task.selection().is_some() && !picker.current(self) {
            self.cancel_picker();
            return;
        }
        let Some(drag) = &picker.drag else {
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

    // Only a current, one-shot sample ticket can reach this callback. A
    // subsequent display flip must still publish this exact review mark.
    pub(super) fn sampled_color(&mut self, rgb: [u8; 3]) {
        let picker = self.cast.picker.as_mut().expect("active color picker");
        let Task::Reading(mut mark) = picker.task else {
            unreachable!()
        };
        mark.prompt = Prompt::ShareColor(rgb);
        picker.task = Task::Review(mark);
        self.dirty = true;
    }

    pub(in crate::session) fn picker_release(&mut self, code: u32, cancelled: bool) {
        let Some(picker) = self.cast.picker.as_ref() else {
            return;
        };
        if cancelled && !matches!(picker.task, Task::Screenshot) {
            self.cancel_picker();
            return;
        }
        if code != LEFT || picker.drag.is_none() {
            return;
        }
        if cancelled {
            self.cancel_picker();
            return;
        }
        if matches!(picker.task, Task::Window | Task::Color) {
            let selection = picker.confirmed(self).and_then(|(output, source, shown)| {
                (matches!(shown.choice, Choice::Window(_)) && shown == picker.mark(self, &source))
                    .then_some((output, shown))
            });
            let picker = self.cast.picker.as_mut().unwrap();
            picker.drag = None;
            self.dirty = true;
            if let Some((output, mut mark)) = selection {
                if matches!(picker.task, Task::Color) {
                    mark.prompt = Prompt::ReadingColor;
                    picker.task = Task::Reading(mark);
                    if !self.start_sample(output, mark.area.loc) {
                        self.cancel_picker();
                    }
                } else {
                    mark.prompt = Prompt::ShareWindow;
                    picker.task = Task::Review(mark);
                }
            }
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
    /// Reserve input for a desktop request. The caller retains the IPC lease
    /// and must withdraw the prompt if the peer goes away.
    pub fn begin_window_pick(&mut self) -> bool {
        self.begin_pick(Task::Window)
    }

    /// Same exclusive input lease as a window pick. The selected sRGB
    /// pixel needs a successful readback and a separate preview flip.
    pub fn begin_color_pick(&mut self) -> bool {
        self.begin_pick(Task::Color)
    }

    fn begin_pick(&mut self, task: Task) -> bool {
        if !self.portal_ready() || !self.state.desktop_keys_open() || self.state.layer_focused() {
            return false;
        }
        let Some(output) = self
            .state
            .pointer_output()
            .or_else(|| self.workspace_keyboard().map(|(id, _)| id))
        else {
            return false;
        };
        self.state.open_picker(output, task)
    }

    /// Settle after the whole dispatch, so a lock, unplug or later press in
    /// the same input batch can still withdraw a confirmed selection.
    pub fn poll_pick(&mut self) -> Poll<Option<Picked>> {
        self.sync_picker();
        let Some(picker) = &self.state.cast.picker else {
            return Poll::Ready(None);
        };
        let mark = match picker.task {
            Task::Screenshot => return Poll::Ready(None),
            Task::Submitted(mark) => mark,
            _ => return Poll::Pending,
        };
        let Choice::Window(window) = mark.choice else {
            unreachable!()
        };
        let target = window.target();
        let current = picker.shown(&self.state).is_some()
            && self.displayed_role(target) == Some(Role::Owner)
            && picker.sample_permitted(&self.state);
        self.state.cancel_picker();
        Poll::Ready(current.then(|| match mark.prompt {
            Prompt::ShareWindow => Picked::Window(target),
            Prompt::ShareColor(rgb) => Picked::Color { target, rgb },
            _ => unreachable!(),
        }))
    }

    /// Never dismiss a screenshot opened by the user after an IPC pick ended.
    pub fn cancel_pick(&mut self) {
        self.state.cancel_pick();
    }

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
