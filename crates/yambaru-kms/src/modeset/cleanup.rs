use std::io;

use drm::control::{Device, ResourceHandle, ResourceHandles, connector, plane};
use rustix::io::Errno;

use super::{Card, Field, Object, Properties, Request};
use crate::lease::Offered;

type Outputs<'a> = &'a [Offered];

struct Snapshot {
    resources: ResourceHandles,
    planes: Vec<plane::Handle>,
}

impl Snapshot {
    fn read(card: &Card, outputs: Outputs<'_>) -> io::Result<Self> {
        let resources = card.resource_handles()?;
        let planes = card.plane_handles()?;
        // Only connectors can disappear without invalidating cleanup.
        if outputs.iter().any(|output| {
            !resources.crtcs().contains(&output.route.crtc) || !planes.contains(&output.route.plane)
        }) {
            return Err(Errno::NOENT.into());
        }
        Ok(Self { resources, planes })
    }
}

enum Lookup<'a> {
    Connector(connector::Handle),
    Atomic(&'a [connector::Handle]),
}

impl Lookup<'_> {
    fn vanished(&self, outputs: Outputs<'_>, current: &[connector::Handle]) -> bool {
        match self {
            Self::Connector(handle) => !current.contains(handle),
            // Neither an unrelated unplug nor an already absent connector
            // explains ENOENT from the tested or submitted object array.
            Self::Atomic(previous) => outputs.iter().any(|output| {
                previous.contains(&output.connector()) && !current.contains(&output.connector())
            }),
        }
    }

    fn refresh(self, card: &Card, outputs: Outputs<'_>, error: io::Error) -> io::Result<Snapshot> {
        if Errno::from_io_error(&error) != Some(Errno::NOENT) {
            return Err(error);
        }
        let next = Snapshot::read(card, outputs)?;
        if !self.vanished(outputs, next.resources.connectors()) {
            return Err(error);
        }
        Ok(next)
    }
}

// A lessee can cross-route objects within a grant. After a VT switch, also
// check the reverse direction: another master's connector or plane may be
// using one of the granted controllers.
fn check_attachment(outputs: Outputs<'_>, leased: bool, crtc: u64) -> io::Result<()> {
    if crtc == 0 {
        return Ok(());
    }
    let target = outputs
        .iter()
        .any(|output| u64::from(u32::from(output.route.crtc)) == crtc);
    if leased != target {
        return Err(io::ErrorKind::ResourceBusy.into());
    }
    Ok(())
}

#[derive(Default)]
struct Disable {
    request: Request,
    changed: bool,
}

impl Disable {
    fn zero(&mut self, id: u32, field: Field) {
        self.changed |= field.value != 0;
        self.request.add(id, field.id, 0);
    }

    fn clear<H: ResourceHandle>(&mut self, object: &impl Object<H>, name: &str) -> io::Result<()> {
        let field = object.lookup(name).ok_or(io::ErrorKind::Unsupported)?;
        self.zero(object.handle().into(), field);
        Ok(())
    }

    fn detach<H: ResourceHandle>(
        &mut self,
        object: &impl Object<H>,
        outputs: Outputs<'_>,
        leased: bool,
    ) -> io::Result<()> {
        let field = object.lookup("CRTC_ID").ok_or(io::ErrorKind::Unsupported)?;
        check_attachment(outputs, leased, field.value)?;
        if leased {
            self.zero(object.handle().into(), field);
        }
        Ok(())
    }
}

// Revocation removes access, not the lessee's KMS state. Rebuild both the
// ownership checks and the complete request on a confirmed unplug. Bound
// rebuilds even if connector IDs are repeatedly removed and reused.
pub(crate) fn clear_lease(card: &Card, outputs: Outputs<'_>) -> io::Result<()> {
    let mut snapshot = Snapshot::read(card, outputs)?;
    let mut remaining = snapshot.resources.connectors().len();
    'build: loop {
        let connectors = snapshot.resources.connectors();
        let mut off = Disable::default();
        for &handle in connectors {
            let read = Properties::read(card, handle).and_then(|port| {
                let leased = match outputs.iter().find(|output| output.connector() == handle) {
                    Some(output) => output.owns(
                        card,
                        port.get("EDID")
                            .and_then(|(_, value)| (*value != 0).then_some(*value)),
                    )?,
                    None => false,
                };
                off.detach(&port, outputs, leased)
            });
            match read {
                Ok(()) => {}
                Err(error) if remaining != 0 => {
                    snapshot = Lookup::Connector(handle).refresh(card, outputs, error)?;
                    remaining -= 1;
                    continue 'build;
                }
                Err(error) => return Err(error),
            }
        }
        for &plane in &snapshot.planes {
            if !outputs.iter().any(|output| output.route.plane == plane)
                && let Some(crtc) = card.get_plane(plane)?.crtc()
            {
                check_attachment(outputs, false, u64::from(u32::from(crtc)))?;
            }
        }
        for output in outputs {
            let route = output.route;
            let controller = Properties::read(card, route.crtc)?;
            off.clear(&controller, "ACTIVE")?;
            off.clear(&controller, "MODE_ID")?;
            let primary = Properties::read(card, route.plane)?;
            off.detach(&primary, outputs, true)?;
            off.clear(&primary, "FB_ID")?;
        }
        if !off.changed {
            return Ok(());
        }
        let request = off.request;
        if let Err((_, error)) =
            request.commit(None, |arrays, flags, key| arrays.submit(card, flags, key))
        {
            if remaining == 0 {
                return Err(error);
            }
            snapshot = Lookup::Atomic(connectors).refresh(card, outputs, error)?;
            remaining -= 1;
            continue;
        }
        // The commit succeeded. Don't submit it again or skip readback of
        // any surviving object if an MST connector disappears now.
        for output in outputs {
            let handle = output.connector();
            let route = output.route;
            if request.contains(handle)
                && let Err(error) = request.verify(card, handle)
            {
                Lookup::Connector(handle).refresh(card, outputs, error)?;
            }
            request.verify(card, route.crtc)?;
            request.verify(card, route.plane)?;
        }
        return Ok(());
    }
}

#[cfg(test)]
mod tests {
    use drm::control::from_u32;

    use super::*;

    fn output(id: u32) -> Offered {
        crate::lease::tests::offer(id, id + 1, id + 2)
    }

    #[test]
    fn an_unrelated_unplug_does_not_explain_a_missing_object() {
        let outputs = [output(11), output(21)];
        let [a, b] = outputs.each_ref().map(Offered::connector);
        let other = from_u32(31).unwrap();
        assert!(!Lookup::Connector(a).vanished(&outputs, &[a, other]));
        assert!(Lookup::Connector(a).vanished(&outputs, &[b, other]));
        let previous = [a, other];
        let commit = Lookup::Atomic(&previous);
        assert!(!commit.vanished(&outputs, &[a]));
        assert!(commit.vanished(&outputs, &[other]));
    }

    #[test]
    fn a_route_crossing_the_grant_in_either_direction_blocks_cleanup() {
        let outputs = [output(11), output(21)];
        check_attachment(&outputs, true, 22).unwrap();
        check_attachment(&outputs, false, 32).unwrap();
        for (leased, crtc) in [(true, 32), (false, 12)] {
            let error = check_attachment(&outputs, leased, crtc).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::ResourceBusy);
        }
    }
}
