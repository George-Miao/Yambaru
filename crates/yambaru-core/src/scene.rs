//! Project desktop membership through persistent workspace layouts to control.
//! The session supplies logical output bounds and effective client geometry;
//! it keeps each surface's configure and presentation history across solves.

mod focus;
mod pan;
mod recent;
mod terminal;

use std::collections::BTreeMap;
use std::fmt;
use std::rc::Rc;

pub use focus::{Neighbor, Reveal, ScratchChange, valid_shortcut_name};
pub use pan::Pan;
pub use recent::{Choice, Visit, WindowScope};

use crate::control::{Change, ColorKey, Content, Control, GrabId, Lifetime, Target, View};
use crate::geometry::{Rect, Scale};
use crate::layout::{CoordinateOverflow, Direction, Layer, Layout, Limits, Mapping, Mode, Plan};
use crate::presented::Fit;
use crate::{Desktop, Error, OutputId, Placement, WindowId, WorkspaceId};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Output {
    /// Full logical bounds. The workspace's reservations reduce its work area.
    pub area: Rect,
    pub scale: Scale,
    pub color: ColorKey,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Client {
    /// Effective committed window geometry, not the last requested size.
    /// None reserves a slot for the initial configure without mapping it.
    pub geometry: Option<Rect>,
    pub limits: Limits,
}

/// No partial scene is published on overflow. Dispatch these withdrawals and
/// cancellations just as for a successful solve before handling the error.
#[derive(Debug)]
pub struct SolveError {
    pub source: CoordinateOverflow,
    pub changes: Vec<Change>,
}

impl fmt::Display for SolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.source.fmt(f)
    }
}

impl std::error::Error for SolveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

#[derive(Debug, Default)]
struct WorkspaceLayout {
    layout: Layout,
    last_join: u64,
    edges: Vec<EdgeRequest>,
    admission: Option<WindowId>,
}

#[derive(Debug)]
struct Strip {
    workspace: WorkspaceId,
    viewport: Rect,
    row_clips: BTreeMap<WindowId, Option<Rect>>,
    clipped: Option<Rc<[(Lifetime, Rect)]>>,
}

// A release and a client commit may arrive in the same dispatch. Resolve
// the edit once against the limits and geometry about to be published.
#[derive(Debug)]
struct EdgeRequest {
    source: Lifetime,
    mode: Mode,
    grouping: u64,
    side: Direction,
    keyboard: Option<Lifetime>,
}

#[derive(Debug)]
pub struct Scene {
    desktop: Desktop,
    layouts: BTreeMap<WorkspaceId, WorkspaceLayout>,
    control: Control,
    revealing: Option<Reveal>,
    order: Vec<Target>,
    strips: Vec<Strip>,
}

impl Scene {
    pub fn new(epoch: u64) -> Self {
        Self {
            desktop: Desktop::new(epoch),
            layouts: BTreeMap::new(),
            control: Control::default(),
            revealing: None,
            order: Vec::new(),
            strips: Vec::new(),
        }
    }

    pub fn desktop(&self) -> &Desktop {
        &self.desktop
    }

    /// Solve after a desktop change before routing input or drawing.
    pub fn desktop_mut(&mut self) -> &mut Desktop {
        &mut self.desktop
    }

    pub fn control(&self) -> &Control {
        &self.control
    }

    /// Route hits and transfers here. `solve` owns scene reconciliation.
    pub fn control_mut(&mut self) -> &mut Control {
        &mut self.control
    }

    /// A pan is anchored even on an empty workspace. Never attach it to a
    /// client that merely happened to be under the pointer on press.
    pub fn begin_pan(&mut self, output: OutputId) -> Option<GrabId> {
        self.control.begin_pan(&self.desktop, output)
    }

    /// Last materialized layout, including workspaces with no current host.
    pub fn layout(&self, workspace: WorkspaceId) -> Option<&Layout> {
        self.desktop.affinity(workspace)?;
        Some(&self.layouts.get(&workspace)?.layout)
    }

    /// Edit the mode, groups, sizing, floats or pan, even immediately after
    /// opening a window. Desktop membership and client limits remain
    /// authoritative.
    pub fn layout_mut(&mut self, workspace: WorkspaceId) -> Option<&mut Layout> {
        self.desktop.affinity(workspace)?;
        let state = self.layouts.entry(workspace).or_default();
        state.sync_members(&self.desktop, workspace);
        Some(&mut state.layout)
    }

    pub(crate) fn request_edge(
        &mut self,
        target: Target,
        side: Direction,
        grouping: u64,
        keyboard: Option<Target>,
    ) -> bool {
        let Some(source) = self.control.lifetime(target) else {
            return false;
        };
        let workspace = target.placement.workspace;
        let keyboard = keyboard
            .filter(|t| t.placement.workspace == workspace && t.output == target.output)
            .and_then(|t| self.control.lifetime(t));
        let state = self
            .layouts
            .get_mut(&workspace)
            .expect("validated edge workspace");
        state.edges.push(EdgeRequest {
            source,
            mode: state.layout.mode(),
            grouping,
            side,
            keyboard,
        });
        true
    }

    /// Remember local focus and reveal the placement in the current layout.
    /// This neither switches the active workspace nor transfers client input.
    pub fn focus(&mut self, placement: Placement) -> Result<(), Error> {
        self.desktop.focus(placement)?;
        if self
            .revealing
            .as_ref()
            .is_some_and(|r| r.workspace() == placement.workspace)
        {
            self.revealing = None;
        }
        self.layout_mut(placement.workspace)
            .expect("focused workspace is live")
            .focus(placement.window);
        Ok(())
    }

    /// Mapped views in paint order. Reverse for hit testing against presented
    /// transforms; a slot or a clip alone is not proof of a client hit.
    pub fn views(&self, output: OutputId) -> impl DoubleEndedIterator<Item = View> + '_ {
        self.order
            .iter()
            .filter(move |target| target.output == output)
            .filter_map(|&target| self.control.view(target))
    }

    /// The tile viewport includes neither panel reservations nor outer
    /// gaps. A floating or expanded window does not follow this crop.
    pub fn strip_viewport(&self, target: Target) -> Option<Rect> {
        let placement = target.placement;
        let strip = self
            .strips
            .iter()
            .find(|s| s.workspace == placement.workspace)?;
        if self.layout(placement.workspace)?.layer(placement.window) != Some(Layer::Tile) {
            return None;
        }
        strip
            .row_clips
            .get(&placement.window)
            .copied()
            .unwrap_or(Some(strip.viewport))
    }

    /// Fully clipped mapped strip tiles, ordered by window. A frame
    /// can keep their positions for motion without retaining any client
    /// images or granting control, feedback or input to a hidden target.
    pub fn clipped_tiles(&self, workspace: WorkspaceId) -> Option<Rc<[(Lifetime, Rect)]>> {
        self.strips
            .iter()
            .find(|s| s.workspace == workspace)?
            .clipped
            .clone()
    }

    /// Passive paint order for a workspace on this output generation. Call
    /// after `solve` has materialized membership. `None` rejects a stale host
    /// or unsynchronized join; an empty workspace returns `Some(Vec::new())`.
    ///
    /// `pan` is a cumulative logical displacement from the canonical strip,
    /// not an increment on the preceding preview. Dropping a preview cancels
    /// it. Its views do not establish input, feedback or presentation rights.
    pub fn preview(
        &self,
        output: OutputId,
        workspace: WorkspaceId,
        head: Output,
        pan: Option<i32>,
        mut client: impl FnMut(WindowId) -> Client,
    ) -> Result<Option<Vec<View>>, CoordinateOverflow> {
        let desktop = &self.desktop;
        if desktop.output(workspace) != Some(output) {
            return Ok(None);
        }
        let mut eligible = desktop.eligible(workspace).peekable();
        if eligible.peek().is_none() {
            return Ok(Some(Vec::new()));
        }
        let Some(state) = self.layouts.get(&workspace) else {
            return Ok(None);
        };
        if state.last_join != desktop.last_join(workspace) {
            return Ok(None);
        }
        let clients: BTreeMap<_, _> = eligible.map(|id| (id, client(id))).collect();
        let projection = state.layout.project(
            head.area,
            pan,
            |id, _| clients.get(&id).map(|c| c.limits),
            |id| Mapping::Surface(clients[&id].geometry),
        )?;
        let views = project_views(&projection.plan, workspace, output, head, &clients)
            .filter(|view| view.content == Content::Mapped)
            .collect();
        Ok(Some(views))
    }

    /// Reconcile one complete scene, including when no outputs remain. Supply
    /// current data by live generation. Shared clients are sampled once, so
    /// every placement fits the same commit. Publish changes before sending
    /// new configures or submitting frames. An overflow publishes no views.
    pub fn solve(
        &mut self,
        mut output: impl FnMut(OutputId) -> Output,
        mut client: impl FnMut(WindowId) -> Client,
    ) -> Result<Vec<Change>, SolveError> {
        let desktop = &mut self.desktop;
        self.layouts.retain(|&id, _| desktop.affinity(id).is_some());
        for workspace in desktop.workspaces() {
            self.layouts.entry(workspace).or_default();
        }
        let mut clients = BTreeMap::new();
        let mut views = Vec::new();
        self.strips.clear();
        for (&workspace, state) in &mut self.layouts {
            state.sync_members(desktop, workspace);
            let edges = state.edges.drain(..);
            let layout = &mut state.layout;
            let Some(first) = desktop.eligible(workspace).next() else {
                continue;
            };
            if !desktop.is_visible(Placement {
                window: first,
                workspace,
            }) {
                continue;
            }
            let id = desktop
                .output(workspace)
                .expect("visible workspace has a host");
            let head = output(id);
            for window in desktop.eligible(workspace) {
                let state = clients.entry(window).or_insert_with(|| client(window));
                layout.set_client(window, state.limits, state.geometry);
            }
            for edge in edges {
                let window = edge.source.target().placement.window;
                if edge.mode != layout.mode()
                    || layout.grouping(window) != Some(edge.grouping)
                    || !edge.source.current(desktop)
                    || clients[&window].geometry.is_none()
                {
                    continue;
                }
                let guard = edge.keyboard.filter(|k| k.current(desktop)).and_then(|k| {
                    let owner = k.target().placement.window;
                    let geometry = clients[&owner].geometry?;
                    Some((owner, move |rect, clip| {
                        Fit::new(geometry, rect, clip).is_some()
                    }))
                });
                layout.activate_edge(window, edge.side, head.area, guard);
            }
            let mut propose = |layout: &mut Layout, desktop: &Desktop| {
                layout.propose(head.area).map_err(|source| {
                    self.order.clear();
                    self.strips.clear();
                    self.revealing = None;
                    SolveError {
                        source,
                        changes: self.control.withdraw(desktop),
                    }
                })
            };
            let start = views.len();
            let mut projection = propose(layout, desktop)?;
            views.extend(project_views(
                &projection.plan,
                workspace,
                id,
                head,
                &clients,
            ));
            if let Some(restored) = state.reject_clipped(desktop, workspace, &views[start..]) {
                drop(projection);
                views.truncate(start);
                for window in restored {
                    if desktop.is_visible(Placement { window, workspace }) {
                        let snapshot = clients.entry(window).or_insert_with(|| client(window));
                        state
                            .layout
                            .set_client(window, snapshot.limits, snapshot.geometry);
                    }
                }
                projection = propose(&mut state.layout, desktop)?;
                views.extend(project_views(
                    &projection.plan,
                    workspace,
                    id,
                    head,
                    &clients,
                ));
            }
            // A fallback tab chosen for a clipped viewer must not displace
            // the terminal when its borrowed slot is returned.
            state.layout.accept(&projection);
            let Some((viewport, tiles)) = projection.strip() else {
                continue;
            };
            // Use the final fitted views, not just slot.clip: a narrow
            // client can have nothing but its letterbox bars on screen.
            let mut visible = views[start..].iter().peekable();
            let mut clipped = Vec::new();
            for slot in tiles {
                if visible
                    .next_if(|v| v.target.placement.window == slot.window)
                    .is_some()
                    || clients[&slot.window].geometry.is_none()
                {
                    continue;
                }
                let target = Target {
                    placement: Placement {
                        window: slot.window,
                        workspace,
                    },
                    output: id,
                };
                if let Some(member) = Lifetime::eligible(desktop, target) {
                    clipped.push((member, slot.rect));
                }
            }
            clipped.sort_unstable_by_key(|(member, _)| member.target().placement.window);
            self.strips.push(Strip {
                workspace,
                viewport,
                row_clips: projection.row_clips,
                clipped: (!clipped.is_empty()).then(|| clipped.into()),
            });
        }
        self.order.clear();
        self.order.extend(
            views
                .iter()
                .filter(|v| v.content == Content::Mapped)
                .map(|v| v.target),
        );
        let changes = self.control.reconcile_scene(desktop, views);
        self.retain_reveal(&clients);
        Ok(changes)
    }
}

fn project_views(
    plan: &Plan,
    workspace: WorkspaceId,
    output: OutputId,
    head: Output,
    clients: &BTreeMap<WindowId, Client>,
) -> impl Iterator<Item = View> {
    plan.slots.iter().filter_map(move |slot| {
        let clip = slot.clip?;
        let content = match clients[&slot.window].geometry {
            None => Content::Provisional,
            Some(geometry) if Fit::new(geometry, slot.rect, clip).is_some() => Content::Mapped,
            // A clipped deck cell can contain only the old buffer's bars.
            // Ask for the chosen size without granting ownership or input.
            Some(_) if plan.mode == Mode::Deck && slot.layer == Layer::Tile => Content::Provisional,
            Some(_) => return None,
        };
        Some(View {
            target: Target {
                placement: Placement {
                    window: slot.window,
                    workspace,
                },
                output,
            },
            tab: slot.tab_position(),
            slot: slot.rect,
            clip,
            scale: head.scale,
            color: head.color,
            content,
        })
    })
}

impl WorkspaceLayout {
    fn sync_members(&mut self, desktop: &Desktop, workspace: WorkspaceId) {
        // Existence alone cannot distinguish a surviving placement from a new
        // one that reused its pair of IDs since we last looked.
        self.layout.retain(
            |window| {
                desktop
                    .slot_join(Placement { window, workspace })
                    .is_some_and(|joined| joined <= self.last_join)
            },
            |terminal| desktop.focused(workspace) == Some(terminal),
        );
        self.last_join = desktop.last_join(workspace);
        self.layout.scratchpad = desktop.scratchpad(workspace);
        // Eligibility is a filtered subsequence of the membership order. Keep
        // suppressed tiles in every layout order without projecting them.
        let mut eligible = desktop.eligible(workspace).peekable();
        for window in desktop.members(workspace) {
            if self.layout.placement(window).is_none() {
                if let Some(terminal) = desktop.terminal_for(window)
                    && desktop.home(window) == Some(workspace)
                {
                    // The home terminal was already solved at admission.
                    // A tagged copy elsewhere gets its own ordinary slot.
                    assert!(self.layout.insert_replacement(terminal, window));
                } else {
                    self.layout.insert(window, Limits::default());
                    if let Some(bounds) = desktop.sticky_seed(Placement { window, workspace }) {
                        self.layout.set_float_bounds(window, Some(bounds));
                    }
                }
            }
            let tile = self
                .layout
                .placement_mut(window)
                .expect("inserted placement");
            tile.visible = eligible.next_if_eq(&window).is_some();
        }
    }
}
