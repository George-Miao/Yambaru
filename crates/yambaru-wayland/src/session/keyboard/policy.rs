use std::collections::BTreeMap;

use smithay::input::keyboard::{KeyboardTarget, Layout, ModifiersState, XkbContext, xkb};
use smithay::utils::SERIAL_COUNTER;

use super::bindings::{Bindings, Held, Plan};
use super::{Locks, Memory, Prepared, Profile, Repeat, Status};
use crate::session::State;

/// Smithay exposes only the effective group on ModifiersState. A one-shot
/// group or modifier can still be armed when all physical keys are up.
#[derive(Default)]
pub(in crate::session) struct Masks {
    transient: bool,
    group: u32,
}

impl Masks {
    pub(in crate::session) fn read(ctx: XkbContext<'_>) -> Self {
        let keyboard = ctx.xkb().lock().unwrap();
        // SAFETY: no XKB object leaves the locked callback; only scalar
        // component values are retained.
        let state = unsafe { keyboard.state() };
        let mut mods = ModifiersState::default();
        mods.update_with(state);
        // set_modifier_state reconstructs masks from booleans, not from the
        // wire components. Only Caps and Num can round-trip as locks.
        let supported = mods.serialize_back(state);
        Self {
            transient: mods.serialized.depressed != 0
                || mods.serialized.latched != 0
                || mods.serialized.locked != supported.locked
                || state.serialize_layout(xkb::STATE_LAYOUT_DEPRESSED) != 0
                || state.serialize_layout(xkb::STATE_LAYOUT_LATCHED) != 0,
            group: mods.serialized.layout_effective,
        }
    }
}

pub(in crate::session) struct Policy<I> {
    text: String,
    names: Vec<String>,
    group: u32,
    memory: Memory,
    root: Option<u64>,
    remembered: BTreeMap<u64, u32>,
    locks: Locks,
    pending: Option<(Prepared, bool)>,
    pub(super) bindings: Bindings,
    pub(super) held: BTreeMap<u32, Held<I>>,
    pub(super) repeat: Repeat,
}

impl<I> Default for Policy<I> {
    fn default() -> Self {
        let defaults = Profile::default();
        Self {
            text: String::new(),
            names: Vec::new(),
            group: 0,
            memory: Memory::Global,
            root: None,
            remembered: BTreeMap::new(),
            locks: Locks::default(),
            pending: None,
            bindings: Bindings::default(),
            held: BTreeMap::new(),
            repeat: Repeat {
                delay: defaults.repeat_delay_ms,
                rate: defaults.repeat_rate_hz,
            },
        }
    }
}

impl<I> Policy<I> {
    pub(in crate::session) fn new(ctx: &XkbContext<'_>) -> Self {
        let keyboard = ctx.xkb().lock().unwrap();
        // SAFETY: only the serialized bytes are retained. No XKB reference or
        // refcount escapes Smithay's locked, thread-local keyboard.
        let map = unsafe { keyboard.keymap() };
        let text = map.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
        let names: Vec<_> = keyboard
            .layouts()
            .map(|layout| keyboard.layout_name(layout).to_owned())
            .collect();
        let mut bindings = Bindings::default();
        bindings.install(Plan::workspace(map));
        Self {
            text,
            names,
            group: keyboard.active_layout().0,
            bindings,
            ..Self::default()
        }
    }

    pub(in crate::session) fn keymap(&self) -> &str {
        &self.text
    }

    pub(in crate::session) fn status(&self) -> Status<'_> {
        Status {
            group: self.group,
            name: &self.names[self.group as usize],
            memory: self.memory,
            repeat_delay_ms: self.repeat.delay,
            repeat_rate_hz: self.repeat.rate,
        }
    }

    pub(in crate::session) fn repeat(&self) -> (i32, i32) {
        (self.repeat.rate as i32, self.repeat.delay as i32)
    }

    pub(in crate::session) fn install(&mut self, prepared: Prepared) {
        let replace = self.text != prepared.text;
        self.pending = Some((prepared, replace));
    }

    pub(in crate::session) fn pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(in crate::session) fn can_unzoom(&self) -> bool {
        self.bindings.can_unzoom
    }

    // A deferred keymap can take effect as soon as the minimize chord is up.
    pub(in crate::session) fn can_restore_minimized(&self) -> bool {
        self.bindings.can_restore_minimized
            && self
                .pending
                .as_ref()
                .is_none_or(|(next, _)| next.can_restore_minimized())
    }

    pub(in crate::session) fn can_recover_scratchpad(&self) -> bool {
        self.bindings.can_recover_scratchpad
            && self
                .pending
                .as_ref()
                .is_none_or(|(next, _)| next.can_recover_scratchpad())
    }

    pub(in crate::session) fn apply(&mut self, allowed: bool, masks: Masks) -> Option<Update> {
        let (next, replace) = self.pending.as_ref()?;
        let locks = Locks {
            caps: next
                .locks
                .caps
                .filter(|_| self.locks.caps != next.locks.caps),
            num: next.locks.num.filter(|_| self.locks.num != next.locks.num),
        };
        // Keep the old map live until the next genuine key consumes a latch.
        // A binding-only reload never reconstructs XKB state and need not wait.
        if !allowed
            || ((!self.held.is_empty() || masks.transient)
                && (*replace || locks != Locks::default()))
        {
            return None;
        }
        let (next, replace) = self.pending.take().expect("pending profile");
        if self.memory != next.memory || self.names != next.names {
            self.remembered.clear();
        }
        self.group = if self.names == next.names {
            masks.group
        } else {
            0
        };
        let repeat = self.repeat != next.repeat;
        self.memory = next.memory;
        self.locks = next.locks;
        self.repeat = next.repeat;
        if self.repeat.rate == 0 {
            self.stop_repeats();
        }
        self.bindings.install(next.bindings);
        if !replace && locks == Locks::default() && !repeat {
            return None;
        }
        let text = replace.then(|| {
            self.names = next.names;
            self.text = next.text;
            self.text.clone()
        });
        Some(Update {
            text,
            locks,
            group: self.group,
            repeat: repeat.then(|| self.repeat()),
        })
    }

    // Reconcile only after leaving the Smithay keyboard lock. The effective
    // group may change on any XKB edge, not only our NextLayout command.
    pub(in crate::session) fn focus(
        &mut self,
        root: Option<u64>,
        mods: ModifiersState,
    ) -> Option<Layout> {
        let actual = mods.serialized.layout_effective;
        let changed = self.root != root;
        if changed {
            self.disarm_close();
        }
        self.root = root;
        self.group = actual;
        if self.memory == Memory::PerWindow
            && let Some(id) = root
        {
            if changed {
                self.group = self.remembered.get(&id).copied().unwrap_or(0);
            } else if actual == 0 {
                self.remembered.remove(&id);
            } else {
                self.remembered.insert(id, actual);
            }
        }
        (actual != self.group).then_some(Layout(self.group))
    }

    pub(in crate::session) fn forget(&mut self, root: u64) {
        self.remembered.remove(&root);
        if self.root == Some(root) {
            self.root = None;
        }
    }
}

pub(in crate::session) struct Update {
    text: Option<String>,
    locks: Locks,
    group: u32,
    repeat: Option<(i32, i32)>,
}

impl Update {
    pub(in crate::session) fn apply(self, state: &mut State) {
        let keyboard = state.keyboard.clone();
        if let Some((rate, delay)) = self.repeat {
            keyboard.change_repeat_info(rate, delay);
        }
        if self.text.is_none() && self.locks == Locks::default() {
            return;
        }
        let previous = keyboard.modifier_state();
        if let Some(text) = self.text {
            keyboard
                .set_keymap_from_string(state, text)
                .expect("prevalidated XKB text");
        }
        let mut mods = keyboard.modifier_state();
        mods.caps_lock = self.locks.caps.unwrap_or(previous.caps_lock);
        mods.num_lock = self.locks.num.unwrap_or(previous.num_lock);
        let changed = keyboard.set_modifier_state(mods) != 0;
        // set_modifier_state sets locks but does not notify clients. Restore
        // the active group through the broadcasting layout API when needed.
        if self.group != 0 {
            keyboard.with_xkb_state(state, |mut ctx| ctx.set_layout(Layout(self.group)));
        } else if changed && let Some(surface) = keyboard.current_focus() {
            surface.modifiers(
                &state.seat.clone(),
                state,
                keyboard.modifier_state(),
                SERIAL_COUNTER.next_serial(),
            );
        }
    }
}
