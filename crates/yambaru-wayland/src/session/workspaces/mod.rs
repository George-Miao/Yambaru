//! Opt-in workspace policy. Space keeps role stacking; only the core scene
//! assigns output membership, controllers and layout in this session.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use smithay::desktop::Window;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::utils::{Logical, Rectangle};
use smithay::wayland::shell::xdg::dialog::XdgDialogState;
use yambaru_core::control::{Change, ColorKey, Control, GrabId, Lifetime, Target, Transfer};
use yambaru_core::geometry::{Magnification, Point, Rect, Scale, Size, Zoom};
use yambaru_core::layout::Mode;
use yambaru_core::navigation::{Navigation, Preview};
use yambaru_core::presented::Surface;
use yambaru_core::scene::{Output, Reveal, Scene};
use yambaru_core::{OutputId, Placement, SavedOutput, Subscription, WindowId, WorkspaceId};

pub use self::background::Background;
use self::client::Client;
pub use self::corners::OverviewCorners;
pub use self::feedback::{Announcement, Feedback};
pub use self::groups::WorkspaceGroups;
pub(super) use self::hud::Hud;
pub(super) use self::interaction::ButtonPress;
pub use self::motion::SceneProfile;
pub(super) use self::motion::Visual;
use self::paint::Targets;
pub(super) use self::paint::WorkspaceFrame;
pub(super) use self::protocol::Lists;
pub use self::rules::{
    AppearanceRules, InitialPlacement, PlacementEffect, PlacementOutput, PlacementRules,
    PlacementWorkspace,
};
use super::shell::key;
use super::{KeyboardShortcutsInhibitState, Session, State, ime};

mod activation;
mod background;
mod client;
mod commands;
mod corners;
mod dialog;
mod feedback;
mod focus;
mod groups;
mod hud;
mod indicators;
mod interaction;
mod labels;
mod launch;
mod magnification;
mod motion;
mod navigation;
mod paint;
mod preview;
mod protocol;
mod recent;
mod rules;
mod scratchpad;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceMode {
    Idle,
    Pan,
    Switch,
    Overview,
    Help,
    KeyMode,
}

/// Evidence from the last confirmed scanout, never the current gesture intent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkspaceStatus {
    pub slot: u32,
    pub generation: u32,
    pub switches: u64,
    pub mode: WorkspaceMode,
    pub offset: i32,
    pub overview_number: Option<u32>,
}

// Historical counts and an outstanding typing barrier are the only
// things an unpublishable replacement inherits from the prior scene.
struct Withheld {
    workspace: WorkspaceId,
    switches: u64,
    dialog: bool,
}

struct Displayed {
    magnification: Magnification,
    picture: motion::Picture,
    focus_revision: u64,
    targets: Targets,
    workspace: WorkspaceId,
    switches: u64,
    preview: Option<Preview>,
}

static NEXT_EPOCH: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Policy {
    Lab,
    Desktop,
}

pub(super) struct Workspaces {
    policy: Policy,
    zoom: Zoom,
    pointer_device: bool,
    pub(super) scene: Scene,
    _dialogs: XdgDialogState,
    activation: activation::Activation,
    labels: labels::Labels,
    fps: Option<BTreeMap<usize, indicators::Counter>>,
    profile: Option<SceneProfile>,
    appearance: AppearanceRules,
    background: background::Budget,
    rules: PlacementRules,
    corners: corners::Trigger,
    groups: WorkspaceGroups,
    // Group followers publish independently. Until their next matching
    // frame they block input locally, never the initiating keyboard.
    followers: BTreeSet<OutputId>,
    launches: launch::Launches,
    canvases: BTreeMap<OutputId, super::projected::Canvas>,
    #[cfg(feature = "test-input")]
    manual: Option<std::time::Duration>,
    #[cfg(feature = "test-input")]
    callback_clock: background::VirtualClock,
    ghost: Option<smithay::reexports::pixman::Image<'static, 'static>>,
    interaction: interaction::Interaction,
    pages: BTreeMap<OutputId, (GrabId, usize)>,
    reveal: Option<Reveal>,
    follow: Option<Target>,
    navigation: Navigation,
    swipe: preview::Swipe,
    pub(super) motion_pending: Option<OutputId>,
    dialog: Option<dialog::Dialog>,
    dialog_serial: u64,
    parked: BTreeSet<OutputId>,
    input: navigation::Input,
    displayed: BTreeMap<OutputId, Displayed>,
    withheld: BTreeMap<OutputId, Withheld>,
    methods: Vec<paint::ShownMethod>,
    pending_focus: Option<Focus>,
    // An empty survivor must not block ordinary input or consume a
    // returning workspace's chance to restore its untouched owner.
    displaced: Option<(Lifetime, u64)>,
    focus_revision: u64,
    keyboard_output: Option<OutputId>,
    cap: Option<Instant>,
    waiting: Vec<WindowId>,
    pub(super) heads: BTreeMap<usize, (OutputId, Output)>,
    open_on: usize,
    // Role identities survive parent changes. Membership IDs do not.
    clients: BTreeMap<u64, Client>,
    members: BTreeMap<WindowId, u64>,
    // Independent fullscreen histories for a viewer and its hidden terminal.
    restore: BTreeSet<Placement>,
    #[cfg(feature = "test-input")]
    frame: u64,
}

enum Focus {
    // A scratchpad dismissal can be reversed only until this fallback
    // receives a matching presentation. Ordinary moves carry no pad.
    Workspace(OutputId, WorkspaceId, Option<WindowId>),
    // Only automatic close recovery follows a second prune before receipt.
    Replacement(OutputId, WorkspaceId),
    Window(Window),
    // The new owner occupies an already selected slot. Only its own frame
    // may complete the keyboard handoff. This is not another layout edit.
    Arrival(Placement),
    Target(Lifetime),
    Switch(Box<recent::Switch>),
    Survivor(Option<WindowId>),
}

pub(super) fn valid_selector(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 255
        && value.trim() == value
        && !value.contains(char::is_control)
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn rect(bounds: Rectangle<i32, Logical>) -> Rect {
    Rect {
        origin: Point {
            x: bounds.loc.x,
            y: bounds.loc.y,
        },
        size: Size::new(bounds.size.w as u32, bounds.size.h as u32)
            .expect("positive mapped extent"),
    }
}

impl Workspaces {
    pub(super) fn switching_workspace(&self) -> bool {
        match self.pending_focus {
            Some(Focus::Workspace(output, workspace, _)) => {
                self.scene.desktop().active(output) == Some(workspace)
            }
            // The outgoing terminal may unmap before the child's first flip.
            Some(Focus::Arrival(_)) => true,
            _ => false,
        }
    }

    // An incoming child has no presented owner to look up on disconnect.
    // Remember its membership instead of an outgoing tagged terminal that
    // can acquire a different controller while this home is detached.
    fn arrival(&self, head: usize) -> Option<Lifetime> {
        let Some(Focus::Arrival(placement)) = self.pending_focus else {
            return None;
        };
        let output = self.heads.get(&head)?.0;
        self.scene.control().lifetime(Target { output, placement })
    }

    fn pending_pad(&self) -> Option<Target> {
        let desktop = self.scene.desktop();
        let target = match self.pending_focus {
            Some(Focus::Workspace(output, workspace, Some(window))) => {
                return desktop.is_scratchpad(window).then_some(Target {
                    output,
                    placement: Placement { workspace, window },
                });
            }
            Some(Focus::Target(from)) => from.target(),
            None => self.follow?,
            _ => return None,
        };
        (Some(target.placement) == desktop.summoned()).then_some(target)
    }

    fn new(display: &DisplayHandle, policy: Policy) -> io::Result<Self> {
        Ok(Self {
            policy,
            zoom: Zoom::default(),
            pointer_device: true,
            labels: labels::Labels::new()?,
            fps: None,
            profile: None,
            appearance: AppearanceRules::default(),
            background: background::Budget::default(),
            rules: PlacementRules::default(),
            corners: corners::Trigger::default(),
            groups: WorkspaceGroups::default(),
            followers: BTreeSet::new(),
            launches: launch::Launches::default(),
            canvases: BTreeMap::new(),
            #[cfg(feature = "test-input")]
            manual: None,
            #[cfg(feature = "test-input")]
            callback_clock: background::VirtualClock::Scene,
            ghost: None,
            _dialogs: XdgDialogState::new::<State>(display),
            activation: activation::Activation::new(display),
            interaction: interaction::Interaction::default(),
            pages: BTreeMap::new(),
            reveal: None,
            follow: None,
            scene: Scene::new(NEXT_EPOCH.fetch_add(1, Ordering::Relaxed)),
            navigation: Navigation::default(),
            swipe: preview::Swipe::default(),
            motion_pending: None,
            dialog: None,
            dialog_serial: 0,
            parked: BTreeSet::new(),
            input: navigation::Input::default(),
            displayed: BTreeMap::new(),
            withheld: BTreeMap::new(),
            methods: Vec::new(),
            pending_focus: None,
            displaced: None,
            focus_revision: 0,
            keyboard_output: None,
            cap: None,
            waiting: Vec::new(),
            heads: BTreeMap::new(),
            open_on: 0,
            clients: BTreeMap::new(),
            members: BTreeMap::new(),
            restore: BTreeSet::new(),
            #[cfg(feature = "test-input")]
            frame: 0,
        })
    }

    fn displayed_targets(&self, output: OutputId) -> Option<&Targets> {
        Some(&self.displayed.get(&output)?.targets)
    }

    fn urgent(&self, id: WindowId) -> bool {
        self.members
            .get(&id)
            .is_some_and(|member| self.clients[member].urgent)
    }

    pub(super) fn pick_mark(&self, output: OutputId) -> Option<super::cast::Mark> {
        self.displayed.get(&output)?.targets.picker
    }

    pub(super) fn capture_page(&self, head: usize) -> Option<(WorkspaceId, u64)> {
        let output = self.heads.get(&head)?.0;
        let shown = self.displayed.get(&output)?;
        (shown.preview.is_none()
            && !shown.targets.is_passive()
            && self.scene.desktop().active(output) == Some(shown.workspace))
        .then_some((shown.workspace, shown.switches))
    }

    fn connect(&mut self, head: usize, connector: &str, output: Output) -> io::Result<OutputId> {
        let saved = SavedOutput::new(connector, None);
        let id = self
            .scene
            .desktop_mut()
            .connect(saved)
            .map_err(io::Error::other)?;
        self.heads.insert(head, (id, output));
        Ok(id)
    }

    pub(super) fn discard_canvas(&mut self, head: usize) {
        self.canvases.remove(&self.heads[&head].0);
    }

    pub(super) fn disconnect(&mut self, head: usize) {
        let (id, _) = self.heads.remove(&head).expect("registered head");
        if let Some(Focus::Survivor(Some(window))) = self.pending_focus
            && let Some(member) = self.members.get(&window)
            && let Some(surface) = self.clients[member].surface()
            && let Some(owner) = surface.last_presented_owner(id)
        {
            self.displaced = Some((owner, self.focus_revision));
        }
        if let Some(fps) = &mut self.fps {
            fps.remove(&head);
        }
        self.parked.remove(&id);
        self.followers.remove(&id);
        self.displayed.remove(&id);
        self.withheld.remove(&id);
        self.canvases.remove(&id);
        self.methods.retain(|shown| shown.head != head);
        self.pages.remove(&id);
        if self.keyboard_output == Some(id) {
            self.keyboard_output = None;
        }
        if matches!(self.pending_focus, Some(Focus::Workspace(output, _, _) | Focus::Replacement(output, _)) if output == id)
        {
            self.pending_focus = None;
        }
        if self.heads.is_empty() {
            self.cap = None;
            self.background.pause();
        }
        self.scene
            .desktop_mut()
            .disconnect(id)
            .expect("connected output");
        self.navigation.reconcile(self.scene.desktop());
        for client in self.clients.values_mut() {
            if let Some(surface) = client.surface_mut() {
                surface.retire(id);
            }
        }
    }

    pub(super) fn keyboard_disconnected(&mut self) {
        self.focus_revision += 1;
        self.keyboard_output = None;
        self.pending_focus.get_or_insert(Focus::Survivor(None));
    }

    pub(super) fn family(&self, window: &Window) -> Option<WindowId> {
        self.clients.get(&key(window))?.family()
    }
}

impl Session {
    /// Start the two-output workspace lab without changing ordinary headless,
    /// nested or native session policy. Apply actions before dispatching.
    pub fn bind_workspaces(socket: &str, binding: impl FnMut() + 'static) -> io::Result<Self> {
        let mut session = Self::bind(socket, super::Target::Headless, binding)?;
        session.state.enable_workspaces()?;
        session.state.enable_idle();
        session.connect_headless()
    }

    /// Exercise normal desktop policy on virtual outputs without lab IME
    /// admission.
    #[cfg(feature = "test-input")]
    pub fn bind_desktop_headless(
        socket: &str,
        binding: impl FnMut() + 'static,
    ) -> io::Result<Self> {
        let mut session = Self::bind(socket, super::Target::Headless, binding)?;
        session.state.enable_desktop()?;
        session.connect_headless()
    }

    fn connect_headless(mut self) -> io::Result<Self> {
        for output in &self.outputs {
            self.state
                .connect_workspace(output.id, &output.head, &output.head.name())?;
        }
        Ok(self)
    }

    /// Show each output's presentation rate on the desktop, never in captures.
    pub fn set_show_fps(&mut self, enabled: bool) {
        if let Some(lab) = &mut self.state.workspaces
            && lab.fps.is_some() != enabled
        {
            lab.fps = enabled.then(BTreeMap::new);
            self.state.dirty = true;
        }
    }

    pub fn workspace_scene(&self) -> Option<&Scene> {
        Some(&self.state.workspaces.as_ref()?.scene)
    }

    pub fn workspace_urgent(&self, window: WindowId) -> bool {
        self.state
            .workspaces
            .as_ref()
            .is_some_and(|lab| lab.urgent(window))
    }

    pub fn workspace_status(&self, head: usize) -> Option<WorkspaceStatus> {
        self.state.workspace_status(head)
    }

    pub fn workspace_output(&self, head: usize) -> Option<OutputId> {
        Some(self.state.workspaces.as_ref()?.heads.get(&head)?.0)
    }

    pub fn workspace_surface(&self, window: WindowId) -> Option<&Surface> {
        let lab = self.state.workspaces.as_ref()?;
        lab.clients.get(lab.members.get(&window)?)?.surface()
    }

    fn edit_workspaces(&mut self) -> io::Result<&mut Workspaces> {
        let lab = self
            .state
            .workspaces
            .as_deref_mut()
            .ok_or_else(|| invalid("not a workspace session"))?;
        self.state.dirty = true;
        Ok(lab)
    }

    pub fn workspace_share(&mut self, window: WindowId, tag: &str) -> io::Result<()> {
        self.edit_workspaces()?
            .scene
            .desktop_mut()
            .share(window, tag)
            .map_err(io::Error::other)
    }

    pub fn workspace_unshare(&mut self, window: WindowId, tag: &str) -> io::Result<()> {
        self.edit_workspaces()?
            .scene
            .desktop_mut()
            .unshare(window, tag)
            .map_err(io::Error::other)
    }

    pub fn workspace_subscribe(
        &mut self,
        workspace: WorkspaceId,
        tag: &str,
        mode: Subscription,
    ) -> io::Result<()> {
        self.edit_workspaces()?
            .scene
            .desktop_mut()
            .subscribe(workspace, tag, mode)
            .map_err(io::Error::other)
    }

    pub fn workspace_unsubscribe(&mut self, workspace: WorkspaceId, tag: &str) -> io::Result<()> {
        self.edit_workspaces()?
            .scene
            .desktop_mut()
            .unsubscribe(workspace, tag)
            .map_err(io::Error::other)
    }

    pub fn workspace_layout(&mut self, workspace: WorkspaceId, mode: Mode) -> io::Result<()> {
        let lab = self.edit_workspaces()?;
        let layout = lab
            .scene
            .layout_mut(workspace)
            .ok_or_else(|| invalid("unknown workspace"))?;
        if mode != layout.mode() {
            layout.set_mode(mode);
            if lab.navigation.swipe_origin() == Some(workspace) {
                self.state.cancel_navigation();
            }
        }
        Ok(())
    }

    pub fn workspace_pan(&mut self, workspace: WorkspaceId, delta: i32) -> io::Result<()> {
        self.edit_workspaces()?
            .scene
            .layout_mut(workspace)
            .ok_or_else(|| invalid("unknown workspace"))?
            .pan(delta);
        Ok(())
    }

    pub fn workspace_move_home(
        &mut self,
        window: WindowId,
        workspace: WorkspaceId,
    ) -> io::Result<()> {
        self.edit_workspaces()?
            .scene
            .desktop_mut()
            .move_home(window, workspace)
            .map_err(io::Error::other)
    }

    pub fn workspace_hide(&mut self, placement: Placement) -> io::Result<()> {
        self.edit_workspaces()?
            .scene
            .desktop_mut()
            .hide(placement)
            .map_err(io::Error::other)
    }

    pub fn workspace_unhide(&mut self, placement: Placement) -> io::Result<()> {
        self.edit_workspaces()?
            .scene
            .desktop_mut()
            .unhide(placement)
            .map_err(io::Error::other)
    }

    /// Float only this placement. Offsets are relative to its work area;
    /// `None` restores its saved slot in the active tiling layout.
    pub fn workspace_float(
        &mut self,
        placement: Placement,
        bounds: Option<Rect>,
    ) -> io::Result<()> {
        self.edit_workspaces()?
            .scene
            .layout_mut(placement.workspace)
            .is_some_and(|layout| layout.set_float_bounds(placement.window, bounds))
            .then_some(())
            .ok_or_else(|| invalid("unknown workspace placement"))
    }

    pub fn workspace_activate(&mut self, workspace: WorkspaceId) -> io::Result<()> {
        let desktop = self.edit_workspaces()?.scene.desktop_mut();
        let output = desktop
            .output(workspace)
            .ok_or_else(|| invalid("workspace has no output"))?;
        desktop
            .activate(output, workspace)
            .map_err(io::Error::other)?;
        self.state.schedule_workspace_focus(workspace, None);
        Ok(())
    }

    pub fn workspace_open_on(&mut self, head: usize) -> io::Result<()> {
        self.workspace_output(head)
            .ok_or_else(|| invalid("unknown virtual head"))?;
        self.edit_workspaces()?.open_on = head;
        Ok(())
    }

    pub fn workspace_focus(&mut self, target: Target) -> io::Result<Transfer> {
        if self.state.locked() || self.state.layer_focused() {
            return Ok(Transfer::Rejected);
        }
        self.edit_workspaces()?;
        if self.state.navigation_blocked() {
            return Ok(Transfer::Rejected);
        }
        Ok(self.state.take_control(target))
    }

    pub fn workspace_replug(&mut self, head: usize) -> io::Result<OutputId> {
        if self.state.virtual_display.is_some() {
            return Err(invalid("a private desktop has one fixed output"));
        }
        if self.native.is_some() {
            return Err(invalid("native heads are managed by the display"));
        }
        if self.edit_workspaces()?.heads.contains_key(&head) {
            return Err(invalid("virtual head already connected"));
        }
        #[cfg(feature = "test-input")]
        if self.gpu.is_some() {
            self.add_render_workspace(head)?;
            return Ok(self.workspace_output(head).expect("registered head"));
        }
        let output = self.state.headless_output(head)?;
        let logical = self.state.logical_output(&output.head);
        let id = self
            .edit_workspaces()?
            .connect(head, &output.head.name(), logical)?;
        self.outputs.push(output);
        Ok(id)
    }
}

impl State {
    pub(super) fn enable_workspaces(&mut self) -> io::Result<()> {
        self.enable_render_workspaces()?;
        self.ime = Some(ime::Ime::new(&self.display));
        Ok(())
    }

    pub(super) fn enable_render_workspaces(&mut self) -> io::Result<()> {
        self.start_workspaces(Policy::Lab)
    }

    // Desktop policy is independent of the renderer and never grants
    // the lab's input-method admission, even in builds with fixture support.
    pub(super) fn enable_desktop(&mut self) -> io::Result<()> {
        self.start_workspaces(Policy::Desktop)?;
        self.enable_idle();
        Ok(())
    }

    pub(super) fn desktop(&self) -> bool {
        self.workspaces
            .as_ref()
            .is_some_and(|lab| lab.policy == Policy::Desktop)
    }

    // A newly probed head alone is not evidence of an active desktop.
    pub(super) fn desktop_visible(&self) -> bool {
        self.keyboard_active
            && !self.locked()
            && self
                .workspaces
                .as_ref()
                .is_some_and(|lab| !lab.displayed.is_empty())
    }

    fn start_workspaces(&mut self, policy: Policy) -> io::Result<()> {
        self.workspaces = Some(Box::new(Workspaces::new(&self.display, policy)?));
        self.shortcuts = Some(KeyboardShortcutsInhibitState::new::<State>(&self.display));
        Ok(())
    }

    pub(super) fn connect_workspace(
        &mut self,
        id: usize,
        output: &smithay::output::Output,
        connector: &str,
    ) -> io::Result<()> {
        let logical = self.logical_output(output);
        let lab = self.workspaces.as_mut().expect("workspace session");
        lab.connect(id, connector, logical)?;
        self.dirty = true;
        Ok(())
    }

    pub(super) fn workspace_barrier(&self) -> Option<Instant> {
        if self.covering() {
            return None;
        }
        let lab = self.workspaces.as_ref()?;
        lab.cap.filter(|_| !lab.waiting.is_empty())
    }

    // The configure cohort has one immutable upper bound. A head sampling
    // unrelated, already-confirmed motion need not wait for that cohort.
    pub(super) fn workspace_barrier_for(&self, head: usize) -> Option<Instant> {
        let cap = self.workspace_barrier()?;
        let lab = self.workspaces.as_ref()?;
        let output = lab.heads.get(&head)?.0;
        let blocked = lab.profile.is_none()
            || lab
                .scene
                .views(output)
                .any(|view| lab.waiting.contains(&view.target.placement.window))
            || lab.displayed.get(&output).is_some_and(|shown| {
                shown
                    .picture
                    .visuals
                    .iter()
                    .any(|v| !v.frozen && lab.waiting.contains(&v.target.placement.window))
            });
        blocked.then_some(cap)
    }

    pub(super) fn workspace_admitted(&mut self) {
        self.workspaces.as_mut().expect("workspace session").cap = None;
    }

    pub(super) fn withheld_scanout(&self, head: usize) -> bool {
        self.workspaces.as_ref().is_some_and(|lab| {
            lab.heads
                .get(&head)
                .is_some_and(|(id, _)| lab.withheld.contains_key(id))
        })
    }

    pub(super) fn workspace_status(&self, head: usize) -> Option<WorkspaceStatus> {
        let lab = self.workspaces.as_ref()?;
        let shown = lab.displayed.get(&lab.heads.get(&head)?.0)?;
        let (mode, offset) = match shown.preview {
            None => (
                shown
                    .targets
                    .dialog
                    .and_then(dialog::Mark::mode)
                    .unwrap_or(WorkspaceMode::Idle),
                0,
            ),
            Some(Preview::Pan { delta, .. }) => (WorkspaceMode::Pan, delta),
            Some(Preview::Switch { delta, .. }) => (WorkspaceMode::Switch, delta),
            Some(Preview::Overview { .. }) => (WorkspaceMode::Overview, 0),
        };
        Some(WorkspaceStatus {
            slot: shown.workspace.slot(),
            generation: shown.workspace.generation(),
            switches: shown.switches,
            mode,
            offset,
            overview_number: shown
                .targets
                .labels
                .filter(|_| shown.targets.numbered)
                .and_then(|labels| labels.selected().try_into().ok()),
        })
    }

    fn logical_output(&self, output: &smithay::output::Output) -> Output {
        let bounds = self.space.output_geometry(output).expect("mapped head");
        let units = (output.current_scale().fractional_scale() * 120.).round() as u32;
        Output {
            area: rect(bounds),
            scale: Scale::new(units).expect("positive head scale"),
            // Workspace geometry uses a common SDR color preference.
            color: ColorKey(1),
        }
    }

    pub(super) fn control(&self) -> Option<&Control> {
        Some(self.workspaces.as_ref()?.scene.control())
    }

    pub(super) fn control_mut(&mut self) -> Option<&mut Control> {
        Some(self.workspaces.as_mut()?.scene.control_mut())
    }

    pub(super) fn focused_target(&self) -> Option<Target> {
        let lab = self.workspaces.as_ref()?;
        lab.scene.control().owner(lab.family(self.focused()?)?)
    }

    // Keep input reserved until a real presentation removes the prompt.
    pub(super) fn picker_blocks(&self) -> bool {
        self.picking()
            || self.workspaces.as_ref().is_some_and(|lab| {
                lab.displayed
                    .values()
                    .any(|shown| shown.targets.picker.is_some())
                    || self.heads.iter().any(|head| {
                        head.queued
                            .workspace
                            .as_ref()
                            .is_some_and(|plan| plan.picker().is_some())
                    })
            })
    }

    pub(super) fn navigation_blocked(&self) -> bool {
        self.workspaces
            .as_ref()
            .is_some_and(|lab| matches!(lab.pending_focus, Some(Focus::Switch(_))))
            || self.navigation_unsettled()
    }

    fn navigation_unsettled(&self) -> bool {
        let Some(lab) = &self.workspaces else {
            return false;
        };
        self.picker_blocks()
            || lab.navigation.active()
            || self.dialog_blocks()
            || lab.displayed.iter().any(|(&output, shown)| {
                shown.preview.is_some()
                    || shown.targets.is_passive()
                    || (!lab.followers.contains(&output)
                        && lab.scene.desktop().active(output) != Some(shown.workspace))
            })
            || self.heads.iter().any(|head| {
                head.queued
                    .workspace
                    .as_ref()
                    .is_some_and(|plan| !lab.parked.contains(&plan.output) && plan.passive())
            })
    }

    pub(super) fn visible_owner(&self, window: &Window) -> Option<OutputId> {
        let lab = self.workspaces.as_ref()?;
        let target = lab.scene.control().owner(lab.family(window)?)?;
        let shown = lab.displayed.get(&target.output)?;
        if shown.preview.is_some()
            || shown.targets.is_passive()
            || shown.workspace != target.placement.workspace
            || lab.scene.desktop().active(target.output) != Some(shown.workspace)
            || !lab.scene.desktop().is_visible(target.placement)
        {
            return None;
        }
        self.layers
            .iter()
            .any(|layer| {
                layer.window == *window
                    && layer.permits_input(self)
                    && layer.current(self)
                    && layer
                        .projection
                        .is_some_and(|projection| projection.target == target)
            })
            .then_some(target.output)
    }

    // The keyboard seat keeps its old resource until a replacement frame
    // actually presents. Do not send new presses to a retired placement.
    pub(super) fn workspace_keyboard_blocked(&self) -> bool {
        self.workspaces.as_ref().is_some_and(|lab| {
            matches!(
                lab.pending_focus,
                Some(Focus::Survivor(_) | Focus::Arrival(_))
            ) || self.focused().is_some_and(|window| {
                self.visible_owner(window).is_none() || !self.modal_allows(window)
            })
        })
    }

    // Shell mapping precedes the controller solve and sometimes even the
    // first connector. Do not send keyboard.enter for speculative content.
    pub(super) fn defer_workspace_focus(&mut self, window: Option<&Window>) -> bool {
        let output = window.and_then(|window| self.visible_owner(window));
        let defer = window.is_some() && (self.navigation_blocked() || output.is_none());
        let lab = self.workspaces.as_mut().expect("workspace session");
        // A map on another output must not steal a confirmed navigation
        // destination between the switch request and its first scanout.
        if defer
            && matches!(
                lab.pending_focus,
                Some(
                    Focus::Workspace(..)
                        | Focus::Replacement(..)
                        | Focus::Arrival(_)
                        | Focus::Switch(_)
                )
            )
        {
            return true;
        }
        lab.focus_revision += 1;
        lab.reveal = None;
        lab.follow = None;
        lab.displaced = None;
        lab.pending_focus = window.filter(|_| defer).cloned().map(Focus::Window);
        if !defer {
            lab.keyboard_output = output;
        }
        defer
    }

    pub(super) fn retire_last_input(&mut self, head: usize) {
        // Another home can already be parked when its final peer goes
        // away. Seat cancellation alone must not supersede that request.
        let arrival = self
            .workspaces
            .as_ref()
            .and_then(|lab| lab.arrival(head))
            .or_else(|| self.parked_owner());
        self.cancel_input();
        if let Some(owner) = arrival {
            let lab = self.workspaces.as_mut().unwrap();
            lab.displaced = Some((owner, lab.focus_revision));
        }
    }

    pub(super) fn retire_workspace_focus(&mut self, head: usize) {
        let lab = self.workspaces.as_ref().expect("workspace session");
        let output = lab.heads[&head].0;
        let arrival = lab.arrival(head);
        if arrival.is_none() && (lab.keyboard_output != Some(output) || self.focused().is_none()) {
            return;
        }
        let family = self.focused().and_then(|window| lab.family(window));
        let pending = self.workspaces.as_mut().unwrap().pending_focus.take();
        self.focus(None);
        let lab = self.workspaces.as_mut().unwrap();
        lab.pending_focus = match pending {
            Some(Focus::Arrival(_)) => {
                lab.displaced = arrival.map(|owner| (owner, lab.focus_revision));
                None
            }
            None => Some(Focus::Survivor(family)),
            Some(Focus::Workspace(id, ..)) if id == output => Some(Focus::Survivor(family)),
            Some(Focus::Target(lifetime)) if lifetime.target().output == output => {
                Some(Focus::Survivor(family))
            }
            request => request,
        };
    }

    pub(super) fn schedule_workspace_focus(
        &mut self,
        workspace: WorkspaceId,
        dismissed: Option<WindowId>,
    ) {
        let lab = self.workspaces.as_mut().expect("workspace session");
        lab.focus_revision += 1;
        lab.reveal = None;
        lab.follow = None;
        lab.pending_focus = lab
            .scene
            .desktop()
            .output(workspace)
            .map(|output| Focus::Workspace(output, workspace, dismissed));
    }

    fn restore_workspace_focus(&mut self, output: Option<OutputId>) {
        let next = output
            .and_then(|output| self.remembered_window(output))
            .or_else(|| {
                self.space
                    .elements()
                    .rev()
                    .find(|window| {
                        self.modal_allows(window)
                            && self
                                .visible_owner(window)
                                .is_some_and(|id| output.is_none_or(|output| id == output))
                    })
                    .cloned()
            });
        if next.as_ref() != self.focused() {
            self.focus(next.as_ref());
        }
    }

    pub(super) fn focus_workspace(&mut self) {
        if self.navigation_blocked() {
            return;
        }
        // The first flip after losing every head happened with the keyboard
        // inactive. Apply the saved home before consulting shell stack order.
        let lab = self.workspaces.as_ref().expect("workspace session");
        if let Some(owner) = self.parked_owner() {
            let workspace = owner.target().placement.workspace;
            let desktop = lab.scene.desktop();
            if let Some(output) = desktop.output(workspace)
                && desktop.active(output) == Some(workspace)
                && !lab.parked.contains(&output)
            {
                // A peer can present first. Only the home receipt may
                // complete this return; a newer seat action still wins.
                if let Some(window) = self.returning_window(output) {
                    self.focus(Some(&window));
                    return;
                }
                if !lab.displayed.contains_key(&output) {
                    // There is no deliberate background focus. If this head
                    // disappears before its first receipt, a surviving head
                    // must resume recovery on its next confirmed frame.
                    self.workspaces.as_mut().unwrap().pending_focus =
                        Some(Focus::Survivor(Some(owner.target().placement.window)));
                    return;
                }
            }
        }
        self.restore_workspace_focus(None);
    }

    fn confirm_workspace_focus(&mut self, output: OutputId, revision: u64) {
        if matches!(
            self.workspaces.as_ref().unwrap().pending_focus,
            Some(Focus::Switch(_))
        ) {
            self.confirm_switch(output, revision);
            return;
        }
        if !self.keyboard_active
            || self.navigation_blocked()
            || self.popup_grab.is_some()
            || self
                .control()
                .is_some_and(|control| control.grab().is_some())
        {
            return;
        }
        let lab = self.workspaces.as_ref().unwrap();
        if lab.focus_revision != revision {
            // A superseded dismissal can still reach scanout. Withdraw
            // the missing pad's keyboard and selection, without granting
            // its old fallback or cancelling the newer recall.
            if let Some(pad) = lab.pending_pad()
                && pad.output == output
                && self.focused().is_some_and(|window| {
                    lab.family(window) == Some(pad.placement.window)
                        && self.visible_owner(window).is_none()
                })
            {
                self.withdraw_window_focus();
            }
            return;
        }
        if let Some(window) = self.returning_window(output) {
            self.focus(Some(&window));
            return;
        }
        match &lab.pending_focus {
            Some(Focus::Window(window)) => {
                let window = self.modal_for(window).unwrap_or(window);
                if self.visible_owner(window) == Some(output) {
                    let window = window.clone();
                    self.focus(Some(&window));
                }
            }
            Some(Focus::Arrival(placement)) => {
                let target = Target {
                    output,
                    placement: *placement,
                };
                if lab.scene.control().owner(placement.window) == Some(target)
                    && let Some(window) = self.presented_window(target, None)
                {
                    self.focus(Some(&window));
                }
            }
            Some(Focus::Target(lifetime)) => {
                let target = lifetime.target();
                if lab.scene.control().lifetime(target) != Some(*lifetime)
                    || lab.scene.control().owner(target.placement.window) != Some(target)
                {
                    self.workspaces.as_mut().unwrap().pending_focus = None;
                } else if target.output == output {
                    // A move keeps the original keyboard resource until this
                    // flip. Any intervening focus change cancels the request.
                    // Prefer that same live member over a non-modal sibling;
                    // focus_target still resolves the current modal leaf.
                    let requested = self
                        .focused()
                        .filter(|window| {
                            lab.family(window) == Some(target.placement.window)
                                && self.visible_owner(window) == Some(output)
                        })
                        .cloned();
                    self.focus_target(target, requested);
                }
            }
            Some(Focus::Workspace(id, workspace, _) | Focus::Replacement(id, workspace)) => {
                if *id == output && lab.scene.desktop().active(output) == Some(*workspace) {
                    self.workspaces.as_mut().unwrap().pending_focus = None;
                    self.restore_workspace_focus(Some(output));
                    // An empty tail has no focused client. Keep its confirmed
                    // head for the next keyboard command even if the pointer
                    // is on another output.
                    self.workspaces.as_mut().unwrap().keyboard_output = Some(output);
                }
            }
            Some(Focus::Switch(_)) => unreachable!("handled before ordinary focus"),
            Some(Focus::Survivor(family)) => {
                let owner = family.and_then(|window| lab.scene.control().owner(window));
                if owner.is_none_or(|target| target.output == output) {
                    self.workspaces.as_mut().unwrap().pending_focus = None;
                    self.restore_workspace_focus(Some(output));
                }
            }
            None => {
                let Some(window) = self.focused() else {
                    // A deliberate background click must not refocus a client.
                    return;
                };
                if let Some(owner) = self.visible_owner(window) {
                    if owner == output
                        && let Some(modal) = self.modal_for(window)
                        && modal != window
                        && self.visible_owner(modal) == Some(owner)
                    {
                        let modal = modal.clone();
                        self.focus(Some(&modal));
                    } else {
                        self.workspaces.as_mut().unwrap().keyboard_output = Some(owner);
                    }
                    return;
                }
                // Only the old owner's replacement can retire focus. If the
                // head was unplugged, use the first surviving presentation.
                if lab
                    .keyboard_output
                    .is_some_and(|id| id != output && lab.displayed.contains_key(&id))
                {
                    return;
                }
                if self
                    .focused_target()
                    .is_some_and(|target| target.output != output)
                {
                    return;
                }
                // Returning to a deck may have covered the old owner. A
                // master raised more recently in another layout isn't the
                // replacement if the deck's own focus survived this flip.
                if let Some(next) = self.deck_replacement(output) {
                    self.focus(Some(&next));
                } else {
                    self.restore_workspace_focus(Some(output));
                }
            }
        }
    }

    // Offset changes can race a client commit or a release in the same
    // dispatch. Never let a motion request consume the ordinary dirty bit.
    pub(super) fn take_workspace_motion(&mut self) -> Option<usize> {
        let lab = self.workspaces.as_mut()?;
        let output = lab.motion_pending.take()?;
        lab.heads
            .iter()
            .find_map(|(&head, (id, _))| (*id == output).then_some(head))
    }

    pub(super) fn prepare_workspaces(&mut self) -> io::Result<()> {
        if !self.locked() {
            self.sync_grab();
        }
        // Never repopulate a revoked scene while painting a cover. The first
        // authenticated desktop repaint solves against current clients.
        let motion = self.take_workspace_motion();
        if !self.covering() {
            if self.dirty {
                self.update_workspaces()?;
            } else {
                self.dirty = motion.is_some();
            }
        }
        Ok(())
    }

    pub(super) fn update_workspaces(&mut self) -> io::Result<()> {
        self.refresh();
        let lab = self.workspaces.as_mut().expect("workspace session");
        lab.swipe = preview::Swipe::default();
        lab.membership()?;
        self.reserve_layers();
        self.reconcile_navigation();
        let lab = self.workspaces.as_deref_mut().unwrap();
        let changes = lab
            .scene
            .solve(
                |output| {
                    lab.heads
                        .values()
                        .find(|(id, _)| *id == output)
                        .expect("live head")
                        .1
                },
                |window| lab.clients[&lab.members[&window]].state(),
                // An unrepresentable layout publishes an empty scene. Continue to
                // retire grabs, feedback and presentations, not the Wayland server.
            )
            .unwrap_or_else(|error| error.changes);
        for change in changes {
            // Enter/leave track successful draws of individual surfaces, not
            // the earlier, window-level visibility proposals from solve.
            if let Change::Cancelled(id) = change {
                self.lost_grab(id);
            }
        }
        self.reconcile_drag();
        self.resolve_switch();
        self.resolve_focus();
        self.sync_seat();
        self.workspaces.as_mut().unwrap().configure(self.started)
    }
}

#[cfg(all(test, feature = "test-input"))]
#[test]
fn idle_cover_preempts_an_unanswered_layout_without_ticking() {
    use std::io::Write;
    use std::time::Duration;

    use smithay::reexports::wayland_server::ListeningSocket;

    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("idle-cover")).unwrap();
    let mut session = Session::new(
        listener,
        super::Target::Virtual {
            width: 96,
            height: 64,
        },
        || {},
    )
    .unwrap();
    session.state.enable_desktop().unwrap();
    session
        .state
        .connect_workspace(0, &session.outputs[0].head, "Virtual-1")
        .unwrap();
    session.workspace_time(Duration::ZERO).unwrap();
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(&[0x5a; 16384]).unwrap();
    let _client = super::tests::attach(&mut session, &file);
    session.present_workspaces().unwrap();
    let output = session.workspace_output(0).unwrap();
    let target = session
        .workspace_scene()
        .unwrap()
        .views(output)
        .next()
        .unwrap()
        .target;
    let [left, top, right, bottom] = session
        .workspace_surface(target.placement.window)
        .unwrap()
        .displayed(output)
        .unwrap()
        .fit()
        .clip();
    let x = ((left + right) / 2.) as usize;
    let y = ((top + bottom) / 2.) as usize;
    assert_eq!(session.workspace_pixel(0, x, y), Some([0x5a; 3]));

    // Keep the client alive without answering its new size request.
    session
        .workspace_layout(target.placement.workspace, Mode::Master)
        .unwrap();
    session.state.update_workspaces().unwrap();
    let cap = session.state.workspace_barrier().unwrap();
    assert_eq!(session.deadline(), Some(cap));

    let delay = Duration::from_secs(1);
    session.set_idle_lock(Some(delay)).unwrap();
    let due = session.state.started;
    session.state.activity(due - delay);
    assert_eq!(session.deadline(), Some(due));
    session.finish_dispatch().unwrap();
    assert!(session.locked());
    assert!(session.deadline().unwrap() < cap);
    session.dispatch().unwrap();
    assert_eq!(session.workspace_pixel(0, x, y), Some([0; 3]));
    assert_eq!(session.workspace_focus(target).unwrap(), Transfer::Rejected);
    assert_eq!(session.deadline(), None);
}
