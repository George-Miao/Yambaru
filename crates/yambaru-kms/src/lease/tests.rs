use super::*;
use crate::modeset::tests::panel;

pub(crate) fn offer(connector: u32, crtc: u32, plane: u32) -> Offered {
    let mut route = panel(false).route;
    route.encoder = from_u32(connector + 3).unwrap();
    route.crtc = from_u32(crtc).unwrap();
    route.plane = from_u32(plane).unwrap();
    Offered {
        pin: Node::pin(std::fs::File::open(".").unwrap().into()).unwrap(),
        master: Node::pin(std::fs::File::open(".").unwrap().into()).unwrap(),
        offer: LeaseOffer {
            id: LeaseOfferId(generation()),
            connector,
            name: format!("DP-{connector}"),
        },
        route,
        edid: None,
    }
}

fn inventory() -> LeaseDevice {
    let mut device = LeaseDevice::new();
    device.publish(vec![offer(11, 12, 13), offer(21, 22, 23)], false);
    device
}

fn issue(
    device: &mut LeaseDevice,
    ids: &[LeaseOfferId],
    finished: impl FnOnce() + 'static,
) -> LeaseId {
    device
        .grant(device.id(), ids, finished, |objects| {
            assert_eq!(
                objects.iter().map(|id| id.get()).collect::<Vec<_>>(),
                [11, 12, 13]
            );
            Ok((control::LeaseId::new(7).unwrap(), ()))
        })
        .unwrap()
        .0
}

#[test]
fn unchanged_probe_keeps_requests_but_replug_and_resource_changes_expire_them() {
    let mut device = inventory();
    let id = device.id();
    let first = device.offers().next().unwrap().id;
    let rev = device.revision();
    device.publish(vec![offer(11, 12, 13), offer(21, 22, 23)], false);
    assert!(device.accepts(id, &[first]));
    assert_eq!(rev, device.revision());
    device.publish(vec![offer(11, 12, 13), offer(21, 22, 23)], true);
    assert!(!device.accepts(id, &[first]));
    assert_ne!(rev, device.revision());
    let replug = device.offers().next().unwrap().id;
    device.publish(vec![offer(11, 12, 33)], false);
    assert!(!device.accepts(id, &[replug]));
    let new = device.offers().next().unwrap().id;
    assert!(!device.accepts(inventory().id(), &[new]));
    assert!(device.accepts(id, &[new]));
}

#[test]
fn grant_is_all_or_nothing_and_rejects_foreign_or_duplicate_keys() {
    let mut device = inventory();
    let ids: Vec<_> = device.offers().map(|item| item.id).collect();
    let foreign = inventory().offers().next().unwrap().id;
    for bad in [&[][..], &[ids[0], ids[0]], &[ids[0], foreign]] {
        assert!(
            device
                .grant::<()>(
                    device.id(),
                    bad,
                    || panic!("unissued"),
                    |_| panic!("issued invalid grant")
                )
                .is_err()
        );
    }
    let rev = device.revision();
    assert!(
        device
            .grant::<()>(
                device.id(),
                &ids,
                || panic!("unissued"),
                |_| Err(Errno::BUSY.into())
            )
            .is_err()
    );
    assert_eq!(device.revision(), rev);
    let (id, ()) = device
        .grant(
            device.id(),
            &ids,
            || panic!("unexpected revocation"),
            |objects| {
                assert_eq!(
                    objects.iter().map(|id| id.get()).collect::<Vec<_>>(),
                    [11, 12, 13, 21, 22, 23]
                );
                Ok((control::LeaseId::new(7).unwrap(), ()))
            },
        )
        .unwrap();
    assert!(device.active(id));
    assert_eq!(device.offers().count(), 0);
    assert!(!device.accepts(device.id(), &ids));
    assert_ne!(device.revision(), rev);
}

#[test]
fn closed_lessee_is_cleared_before_reissue_and_late_destroy_cannot_revoke_reused_id() {
    let mut device = inventory();
    let first = device.offers().next().unwrap().id;
    let (tx, rx) = std::sync::mpsc::channel();
    let initial = issue(&mut device, &[first], move || tx.send(()).unwrap());
    let mut released = device
        .release(Some(initial), |_| Err(Errno::NOENT.into()))
        .unwrap()
        .unwrap();
    assert!(!device.active(initial));
    assert!(
        released
            .reconcile(|outputs| {
                // The compositor must queue finished before disabling a route.
                rx.try_recv().unwrap();
                let [output] = outputs else {
                    panic!("unexpected additional route")
                };
                assert_eq!(u32::from(output.connector()), 11);
                assert_eq!(output.route, offer(11, 12, 13).route);
                Ok(())
            })
            .unwrap()
    );
    device.publish(vec![offer(11, 12, 13)], false);
    assert!(!device.accepts(device.id(), &[first]));
    let next = device.offers().next().unwrap().id;
    let replacement = issue(&mut device, &[next], || panic!("retired replacement"));
    assert_ne!(initial, replacement);
    assert!(
        device
            .release(Some(initial), |_| panic!("stale revoke"))
            .unwrap()
            .is_none()
    );
    assert!(device.active(replacement));
}

#[test]
fn connector_replacement_invalidates_the_offer_even_when_ids_and_edid_match() {
    let original = offer(11, 12, 13);
    let mut replacement = offer(11, 12, 13);
    replacement.pin = Node::pin(std::fs::File::open("Cargo.toml").unwrap().into()).unwrap();
    assert!(!original.same(&replacement));
    assert!(!original.same_port(&replacement.offer.name, &replacement.pin));
    assert!(!original.same_port("DP-2", &original.pin));
}

#[test]
fn reprobing_edid_cannot_strand_the_lessees_last_frame() {
    use connector::State::{Connected, Disconnected};

    let mut output = offer(11, 12, 13);
    let read = |id| Ok(if id == 53 { vec![7; 128] } else { vec![6; 128] });
    output.edid = Some(read(51).unwrap());
    let next = Node::pin(std::fs::File::open(".").unwrap().into()).unwrap();
    assert!(
        output
            .same_scanout(&next, Connected, Some(52), read)
            .unwrap()
    );
    assert!(
        !output
            .same_scanout(&next, Connected, Some(53), read)
            .unwrap()
    );
    assert!(
        output
            .same_scanout(&output.master, Connected, Some(53), read)
            .unwrap()
    );
    assert!(
        output
            .same_scanout(&next, Disconnected, None, read)
            .unwrap()
    );
}

#[test]
fn lost_master_retains_only_the_old_nodes_uncleared_routes() {
    use rustix::fs::{Mode, open};

    let pin = |path: &str| {
        Node::pin(open(path, OFlags::PATH | OFlags::CLOEXEC, Mode::empty()).unwrap()).unwrap()
    };
    let node = pin(".");
    let reopened = pin(".");
    let other = pin("Cargo.toml");
    let retired = Retirements::default();
    let mut device = inventory();
    let first = device.offers().next().unwrap().id;
    let (tx, rx) = std::sync::mpsc::channel();
    let lease = issue(&mut device, &[first], move || tx.send(()).unwrap());
    assert!(device.release(None, |_| Err(Errno::ACCESS.into())).is_err());
    assert!(device.active(lease));
    assert!(rx.try_recv().is_err());
    retired.save(&node, device.retire().unwrap());
    rx.try_recv().unwrap();
    let port = from_u32(11).unwrap();
    let route = offer(11, 12, 13).route;
    assert!(!retired.take(&other).reserves(port, route));
    let mut pending = retired.take(&reopened);
    assert!(pending.reconcile(|_| Err(Errno::ACCESS.into())).is_err());
    assert!(!pending.reconcile(|_| Err(Errno::BUSY.into())).unwrap());
    assert!(pending.reserves(port, route));
    let peer = from_u32(21).unwrap();
    assert!(pending.reserves(peer, offer(21, 12, 23).route));
    assert!(!pending.reserves(peer, offer(21, 22, 23).route));
    assert!(
        pending
            .reconcile(|outputs| {
                let [output] = outputs else {
                    panic!("unexpected additional route")
                };
                assert_eq!((output.connector(), output.route), (port, route));
                Ok(())
            })
            .unwrap()
    );
    assert!(!pending.reserves(port, route));
    assert!(
        device
            .release(None, |_| panic!("reused kernel ID"))
            .unwrap()
            .is_none()
    );
}
