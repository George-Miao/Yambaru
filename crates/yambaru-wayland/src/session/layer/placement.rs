use std::cell::RefCell;
use std::mem;
use std::rc::Rc;

use smithay::desktop::{PopupKind, PopupManager, find_popup_root_surface};
use smithay::utils::{IsAlive, Logical, Point, Transform};
use smithay::wayland::compositor::{
    RegionAttributes, SurfaceAttributes, SurfaceData, TraversalAction, get_role,
    send_surface_state, with_states,
};
use smithay::wayland::fractional_scale::with_fractional_scale;
use smithay::wayland::shell::wlr_layer::{KeyboardInteractivity, Layer};
use smithay::wayland::shell::xdg::{
    PopupSurface, XDG_POPUP_ROLE, XdgPopupSurfaceData, XdgShellState,
};
use wayland_protocols::xdg::shell::server::xdg_popup::XdgPopup;
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{Resource, Weak};

use super::super::{scene, subsurface};
use super::{Bounds, Location, Role, Settings, State, buffer};

type Position = Point<f64, Logical>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::session) enum Band {
    Above,
    Below,
}

impl Band {
    pub(super) fn layers(self) -> [Layer; 2] {
        match self {
            Self::Above => [Layer::Overlay, Layer::Top],
            Self::Below => [Layer::Bottom, Layer::Background],
        }
    }
}

// Queued and displayed snapshots share a mapping lifetime, not geometry or
// input state. A later commit cannot move a hit before its frame presents.
pub(in crate::session) struct Surface {
    pub surface: WlSurface,
    pub root: WlSurface,
    pub bounds: Bounds,
    pub layer: Layer,
    pub keyboard: KeyboardInteractivity,
    clip: Bounds,
    input: Option<RegionAttributes>,
    lifetime: u64,
}

impl Surface {
    pub fn current(&self, state: &State) -> bool {
        !state.locked()
            && self.surface.is_alive()
            && state.layer.roles.iter().any(|role| {
                role.root == self.root
                    && role.resource.is_alive()
                    && role.root.is_alive()
                    && role.tree.iter().any(|item| item.lifetime == self.lifetime)
            })
    }

    pub fn local(&self, point: Position) -> Position {
        point - self.bounds.loc.to_f64()
    }

    pub fn contains(&self, point: Position) -> bool {
        self.clip.to_f64().contains(point)
            && self.bounds.to_f64().contains(point)
            && self
                .input
                .as_ref()
                .is_none_or(|region| region.contains(self.local(point).to_i32_floor()))
    }

    pub fn band(&self) -> Band {
        match self.layer {
            Layer::Overlay | Layer::Top => Band::Above,
            Layer::Bottom | Layer::Background => Band::Below,
        }
    }

    pub fn exclusive(&self) -> bool {
        self.keyboard == KeyboardInteractivity::Exclusive
    }
}

impl State {
    pub(in crate::session) fn layer_surfaces(
        &self,
        id: usize,
        band: Band,
        fullscreen: bool,
    ) -> impl DoubleEndedIterator<Item = &Rc<Surface>> {
        let visible = !self.locked();
        band.layers().into_iter().flat_map(move |layer| {
            self.layer
                .roles
                .iter()
                .rev()
                .filter(move |role| {
                    visible
                        && role.target.head() == Some(id)
                        && role.current.is_some_and(|settings| {
                            settings.layer == layer
                                && (!fullscreen
                                    || layer != Layer::Top
                                    || settings.keyboard == KeyboardInteractivity::Exclusive)
                        })
                })
                .flat_map(|role| role.tree.iter())
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Placement {
    pub clip: Bounds,
    pub origin: Location,
    pub scale: f64,
    pub integer_scale: i32,
}

impl Placement {
    pub fn prefer(&self, surface: &WlSurface, data: &SurfaceData) {
        send_surface_state(surface, data, self.integer_scale, Transform::Normal);
        with_fractional_scale(data, |state| state.set_preferred_scale(self.scale));
    }
}

fn bounds(data: &SurfaceData, parent: Location) -> Option<Bounds> {
    let view = buffer::view(data)?;
    subsurface::visible(data).then(|| Bounds::new(parent + view.offset, view.dst))
}

#[derive(Default)]
pub(super) struct Trees {
    generation: u64,
    scratch: Vec<Rc<Surface>>,
}

impl Trees {
    // Rebuild only the affected tree when applied content or placement
    // changes. Reuse the vector across commits and keep prior lifetimes for
    // every continuously mapped member, including an occluded child.
    pub fn update(&mut self, role: &mut Role) -> bool {
        if let Some(placement) = role.placement
            && role.size.is_some()
            && role.root.alive()
        {
            let settings = role.current.expect("mapped layer has committed settings");
            let mut tree = |surface: &WlSurface, origin| {
                self.collect(
                    &role.root,
                    &mut role.tree,
                    settings,
                    placement,
                    surface,
                    origin,
                );
            };
            scene::popup_trees(&role.root, placement.origin, &mut tree);
            tree(&role.root, placement.origin);
        }
        let retired = !role.tree.is_empty();
        role.tree.clear();
        mem::swap(&mut role.tree, &mut self.scratch);
        retired
    }

    fn collect(
        &mut self,
        owner: &WlSurface,
        prior: &mut Vec<Rc<Surface>>,
        settings: Settings,
        placement: Placement,
        root: &WlSurface,
        origin: Location,
    ) {
        let keyboard = match (settings.layer, settings.keyboard) {
            (Layer::Background | Layer::Bottom, KeyboardInteractivity::Exclusive) => {
                KeyboardInteractivity::OnDemand
            }
            (_, value) => value,
        };
        buffer::with_tree(
            root,
            origin,
            |surface, data, parent| {
                if surface.alive() {
                    placement.prefer(surface, data);
                    if let Some(bounds) = bounds(data, *parent) {
                        return TraversalAction::DoChildren(bounds.loc);
                    }
                }
                TraversalAction::SkipChildren
            },
            |surface, data, parent| {
                let Some(bounds) = bounds(data, *parent).filter(|_| surface.alive()) else {
                    return;
                };
                let lifetime = match prior.iter().position(|item| item.surface == *surface) {
                    Some(index) => prior.swap_remove(index).lifetime,
                    None => {
                        self.generation += 1;
                        self.generation
                    }
                };
                let input = match buffer::sample(data) {
                    Some(sample) => sample.input,
                    None => data
                        .cached_state
                        .get::<SurfaceAttributes>()
                        .current()
                        .input_region
                        .clone(),
                };
                self.scratch.push(Rc::new(Surface {
                    surface: surface.clone(),
                    root: owner.clone(),
                    bounds,
                    clip: placement.clip,
                    input,
                    layer: settings.layer,
                    keyboard,
                    lifetime,
                }));
            },
            |_, _, _| true,
        );
    }
}

// A parentless xdg_popup is still in Smithay's unmapped list between
// get_popup and the first commit. A rejected grab or a parent withdrawal
// must prevent that later commit from inserting an already dismissed menu.
// Tie the marker to the exact popup resource, not a reusable surface ID.
struct Denied(RefCell<Weak<XdgPopup>>);

pub(super) fn denied(surface: &WlSurface) -> bool {
    with_states(surface, |data| {
        data.data_map
            .get::<Denied>()
            .is_some_and(|marker| marker.0.borrow().is_alive())
    })
}

fn deny_pending(popup: &PopupSurface) -> bool {
    if !popup.alive() || denied(popup.wl_surface()) {
        return true;
    }
    let pending = with_states(popup.wl_surface(), |data| {
        let attrs = data
            .data_map
            .get::<XdgPopupSurfaceData>()
            .unwrap()
            .lock()
            .unwrap();
        if attrs.committed {
            return false;
        }
        let marker = popup.xdg_popup().downgrade();
        if let Some(old) = data.data_map.get::<Denied>() {
            old.0.replace(marker);
        } else {
            data.data_map
                .insert_if_missing(|| Denied(RefCell::new(marker)));
        }
        true
    });
    if pending {
        // Unlike the first popup, nested children already entered the tree
        // at get_popup. Remove them there to avoid repeating popup_done.
        let kind = PopupKind::Xdg(popup.clone());
        if popup
            .get_parent_surface()
            .is_some_and(|parent| get_role(&parent) == Some(XDG_POPUP_ROLE))
            && let Ok(root) = find_popup_root_surface(&kind)
        {
            let _ = PopupManager::dismiss_popup(&root, &kind);
        } else {
            popup.send_popup_done();
        }
    }
    pending
}

pub(super) fn dismiss(shell: &XdgShellState, root: &WlSurface) {
    for popup in shell.popup_surfaces() {
        if popup.alive() && popup.get_parent_surface().as_ref() == Some(root) {
            deny_pending(popup);
        }
    }
    // Dismissing an immediate child also dismisses its nested menus.
    for (kind, _) in PopupManager::popups_for_surface(root) {
        let PopupKind::Xdg(popup) = &kind else {
            continue;
        };
        if !root.alive() {
            // PopupManager refuses a dead root. Its children may still be
            // waiting for dismissal on a live connection.
            if popup.wl_surface().client().is_some() {
                popup.send_popup_done();
            }
        } else if popup.get_parent_surface().as_ref() == Some(root) {
            let _ = PopupManager::dismiss_popup(root, &kind);
        }
    }
}

impl State {
    pub(in crate::session) fn deny_layer_popup(&mut self, popup: &PopupSurface) {
        if !deny_pending(popup) {
            let kind = PopupKind::Xdg(popup.clone());
            if let Ok(root) = find_popup_root_surface(&kind) {
                let _ = PopupManager::dismiss_popup(&root, &kind);
                self.layer_tree_changed();
            }
        }
    }

    pub(in crate::session) fn dismiss_layer_popups(&mut self, root: &WlSurface) {
        dismiss(&self.shell, root);
        self.layer_tree_changed();
    }
}
