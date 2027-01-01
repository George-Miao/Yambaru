use wayland_protocols::wp::tearing_control::v1::client::wp_tearing_control_manager_v1::Error;
use wayland_protocols::wp::tearing_control::v1::client::wp_tearing_control_v1::{
    PresentationHint as Hint, WpTearingControlV1 as Control,
};

use super::*;

delegate_noop!(Client: ignore Tearing);
delegate_noop!(Client: ignore Control);

impl Peer {
    fn control(&self, surface: &wl_surface::WlSurface) -> Control {
        self.client.tearing.as_ref().unwrap().get_tearing_control(
            surface,
            &self.events.handle(),
            (),
        )
    }

    fn primary(&self, surface: &wl_surface::WlSurface) -> Option<(Commit, bool)> {
        with_states(&self.server_surface(surface), primary)
    }
}

#[test]
fn duplicate_control_is_a_manager_error() {
    let mut peer = Peer::new(false);
    let surface = peer.surface();
    let _first = peer.control(&surface);
    let _duplicate = peer.control(&surface);
    let error = peer.protocol_error().unwrap();
    let manager = peer.client.tearing.as_ref().unwrap();
    assert_eq!(error.object_id, manager.id().protocol_id());
    assert_eq!(error.code, Error::TearingControlExists as u32);
}

#[test]
fn destroyed_surface_leaves_an_inert_control_on_pixman() {
    let mut peer = Peer::new(false);
    let surface = peer.surface();
    let control = peer.control(&surface);
    surface.destroy();
    peer.turn();

    let next = peer.surface();
    let _next = peer.control(&next);
    control.set_presentation_hint(Hint::Async);
    control.destroy();
    attach(&next, &peer.shm(1, 16));
    peer.turn();
    assert!(mapped(&peer.server_surface(&next)));
    assert!(peer.primary(&next).is_none());
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn state_only_commits_latch_persistent_hints_per_surface() {
    let mut peer = Peer::new(true);
    let surface = peer.surface();
    let other = peer.surface();
    let control = peer.control(&surface);
    attach(&surface, &peer.shm(1, 16));
    attach(&other, &peer.shm(2, 16));
    peer.turn();
    let first = peer.current(&surface).unwrap();
    assert_eq!(peer.primary(&surface), Some((first.commit, false)));
    let other_id = peer.current(&other).unwrap().commit;
    assert_eq!(peer.primary(&other), Some((other_id, false)));

    let second = peer.control(&other);
    peer.client.tearing.as_ref().unwrap().destroy();
    control.set_presentation_hint(Hint::Async);
    peer.turn();
    assert_eq!(peer.primary(&surface), Some((first.commit, false)));
    surface.commit();
    peer.turn();
    let active = peer.current(&surface).unwrap();
    assert_ne!(active.commit, first.commit);
    assert!(Rc::ptr_eq(&active.content, &first.content));
    assert_eq!(peer.primary(&surface), Some((active.commit, true)));
    assert_eq!(peer.primary(&other), Some((other_id, false)));

    surface.commit();
    control.set_presentation_hint(Hint::Vsync);
    second.set_presentation_hint(Hint::Async);
    other.commit();
    peer.turn();
    let retained = peer.current(&surface).unwrap().commit;
    assert_ne!(retained, active.commit);
    assert_eq!(peer.primary(&surface), Some((retained, true)));
    let updated = peer.primary(&other).unwrap();
    assert_ne!(updated.0, other_id);
    assert!(updated.1);

    surface.commit();
    peer.turn();
    assert!(!peer.primary(&surface).unwrap().1);
    assert_eq!(peer.primary(&other), Some(updated));
    other.attach(None, 0, 0);
    other.commit();
    peer.turn();
    assert!(peer.primary(&other).is_none());
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn destroy_resets_on_commit_and_allows_immediate_recreation() {
    let mut peer = Peer::new(true);
    let surface = peer.surface();
    let control = peer.control(&surface);
    control.set_presentation_hint(Hint::Async);
    attach(&surface, &peer.shm(1, 16));
    peer.turn();
    let active = peer.primary(&surface).unwrap();
    assert!(active.1);
    control.destroy();
    peer.turn();
    assert_eq!(peer.primary(&surface), Some(active));
    surface.commit();
    peer.turn();
    assert!(!peer.primary(&surface).unwrap().1);

    let control = peer.control(&surface);
    control.set_presentation_hint(Hint::Async);
    surface.commit();
    control.destroy();
    let replacement = peer.control(&surface);
    peer.turn();
    assert!(peer.primary(&surface).unwrap().1);
    surface.commit();
    peer.turn();
    assert!(!peer.primary(&surface).unwrap().1);
    replacement.set_presentation_hint(Hint::Async);
    surface.commit();
    peer.turn();
    assert!(peer.primary(&surface).unwrap().1);
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn synchronized_upload_uses_the_hint_of_the_flushed_child_commit() {
    let mut peer = Peer::new(true);
    let parent = peer.surface();
    let child = peer.surface();
    let role = peer.client.sub.as_ref().unwrap().get_subsurface(
        &child,
        &parent,
        &peer.events.handle(),
        (),
    );
    let control = peer.control(&child);
    attach(&child, &peer.shm(1, 16));
    parent.commit();
    peer.turn();
    let old = peer.primary(&child).unwrap();
    assert!(!old.1);

    control.set_presentation_hint(Hint::Async);
    attach(&child, &peer.shm(2, 32));
    control.set_presentation_hint(Hint::Vsync);
    peer.turn();
    assert_eq!(peer.primary(&child), Some(old));
    parent.commit();
    peer.submit();
    assert_eq!(peer.primary(&child), Some(old));

    // Queue another child commit before dispatching the first upload.
    child.commit();
    peer.turn();
    let uploaded = peer.current(&child).unwrap();
    assert_ne!(uploaded.commit, old.0);
    assert_eq!(uploaded.content.texture().unwrap().size(), [32, 2]);
    assert_eq!(peer.primary(&child), Some((uploaded.commit, true)));

    control.set_presentation_hint(Hint::Async);
    role.set_desync();
    peer.turn();
    let flushed = peer.primary(&child).unwrap();
    assert_ne!(flushed.0, uploaded.commit);
    assert!(!flushed.1);
    child.commit();
    peer.turn();
    assert!(peer.primary(&child).unwrap().1);
}
