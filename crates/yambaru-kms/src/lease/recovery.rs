//! A master change revokes the old descriptor, not the image scanning out.
//! Pin the device inode and the exact routes, never a seat fd or lessee ID.

use std::cell::RefCell;
use std::io;
use std::rc::Rc;

use drm::control::connector;

use super::Offered;
use crate::card::Node;
use crate::modeset::Route;

#[derive(Default)]
pub(super) struct Cleanup(pub Vec<Offered>);

impl Cleanup {
    pub fn reserves(&self, connector: connector::Handle, route: Route) -> bool {
        self.0.iter().any(|old| {
            old.connector() == connector
                || old.route.encoder == route.encoder
                || old.route.conflicts(route)
        })
    }

    // A driver can reject the atomic disable, including when a different
    // attachment has taken over on resume. Retain the whole reservation
    // until the next topology/ownership change; never spin on a rejection.
    pub fn reconcile(
        &mut self,
        clear: impl FnOnce(&[Offered]) -> io::Result<()>,
    ) -> io::Result<bool> {
        if self.0.is_empty() {
            return Ok(false);
        }
        match clear(&self.0) {
            Ok(()) => {
                self.0.clear();
                Ok(true)
            }
            Err(error) if crate::scanout::denied(&error) => Err(error),
            Err(_) => Ok(false),
        }
    }
}

#[derive(Default)]
pub(crate) struct Retirements(RefCell<Vec<(Rc<Node>, Cleanup)>>);

impl Retirements {
    pub(super) fn save(&self, node: &Rc<Node>, pending: Cleanup) {
        if !pending.0.is_empty() && !node.detached() {
            self.0.borrow_mut().push((node.clone(), pending));
        }
    }

    pub(super) fn take(&self, node: &Node) -> Cleanup {
        let mut entries = self.0.borrow_mut();
        entries.retain(|(old, _)| !old.detached());
        match entries.iter().position(|(old, _)| old.same(node)) {
            Some(index) => entries.swap_remove(index).1,
            None => Cleanup::default(),
        }
    }
}
