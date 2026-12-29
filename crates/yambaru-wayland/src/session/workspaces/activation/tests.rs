use std::os::unix::net::UnixStream;
use std::sync::Arc;

use wayland_server::Display;
use wayland_server::backend::DisconnectReason;
use yambaru_core::control::{ColorKey, Content, Target, View};
use yambaru_core::geometry::{Point, Rect, Scale, Size};
use yambaru_core::{Desktop, Placement, SavedOutput, Subscription};

use super::*;
use crate::session::server;

#[test]
fn a_late_token_does_not_renew_a_press_or_authorize_a_second_claim() {
    let delivered = Instant::now();
    let mut press = Press {
        serial: Serial::from(7),
        delivered,
        issued: None,
    };
    let display = Display::<State>::new().unwrap();
    let mut activation = Activation::new(&display.handle());
    let (token, _) = activation.protocol.create_external_token(None);
    let token = token.clone();
    let (other, _) = activation.protocol.create_external_token(None);
    let late = delivered + MAX_AGE - Duration::from_nanos(1);
    assert!(!press.issue(other.clone(), Serial::from(8), delivered));
    assert!(press.issue(token.clone(), press.serial, late));
    assert!(!press.issue(other.clone(), press.serial, late));
    assert!(!press.permits(other, late));
    assert!(press.permits(&token, late));
    assert!(!press.permits(&token, delivered + MAX_AGE));
    let mut unused = Press {
        issued: None,
        ..press
    };
    assert!(!unused.issue(other.clone(), unused.serial, delivered + MAX_AGE));
    assert!(activation.consume(&token, late, delivered + MAX_AGE));
    assert!(!activation.consume(&token, late, delivered + MAX_AGE));
}

#[test]
fn rejoining_the_same_placement_cannot_revive_a_claim() {
    let mut desktop = Desktop::new(5);
    let home = desktop.connect(SavedOutput::new("home", None)).unwrap();
    let window = desktop.open(desktop.active(home).unwrap()).unwrap();
    let output = desktop.connect(SavedOutput::new("other", None)).unwrap();
    let workspace = desktop.active(output).unwrap();
    desktop
        .subscribe(workspace, "shared", Subscription::Saved)
        .unwrap();
    desktop.share(window, "shared").unwrap();
    let mut control = Control::default();
    let target = Target {
        placement: Placement { window, workspace },
        output,
    };
    let slot = Rect {
        origin: Point { x: 0, y: 0 },
        size: Size::new(640, 480).unwrap(),
    };
    let view = View {
        target,
        content: Content::Mapped,
        tab: None,
        slot,
        clip: slot,
        scale: Scale::new(120).unwrap(),
        color: ColorKey(1),
    };
    control.reconcile(&desktop, [view]);
    let display = Display::<State>::new().unwrap();
    let mut handle = display.handle();
    let (client, _peer) = UnixStream::pair().unwrap();
    let issuer = handle
        .insert_client(client, Arc::new(server::Client::default()))
        .unwrap();
    let data = XdgActivationTokenData {
        client_id: Some(issuer.id()),
        ..XdgActivationTokenData::default()
    };
    data.user_data
        .insert_if_missing(|| control.lifetime(target).unwrap());
    let live = |control: &Control| {
        Issuers {
            display: &handle,
            control,
        }
        .live(&data)
    };
    assert!(live(&control));
    desktop.unshare(window, "shared").unwrap();
    desktop.share(window, "shared").unwrap();
    control.reconcile(&desktop, [view]);
    assert_eq!(control.owner(window), Some(target));
    assert!(!live(&control));
}

#[test]
fn bounded_attention_claims_do_not_starve_delivered_input() {
    let display = Display::<State>::new().unwrap();
    let mut handle = display.handle();
    let mut activation = Activation::new(&handle);
    let issuers = Issuers {
        display: &display.handle(),
        control: &Control::default(),
    };
    let mut peers = Vec::new();
    let start = Instant::now();
    let mut claim = || {
        let (client, peer) = UnixStream::pair().unwrap();
        peers.push(peer);
        let issuer = handle
            .insert_client(client, Arc::new(server::Client::default()))
            .unwrap();
        XdgActivationTokenData {
            client_id: Some(issuer.id()),
            timestamp: start,
            ..XdgActivationTokenData::default()
        }
    };
    for _ in 0..MAX_TOKENS / PER_CLIENT {
        let data = claim();
        for _ in 0..PER_CLIENT {
            assert!(activation.admit(&data, false, &issuers));
            activation.protocol.create_external_token(data.clone());
        }
        assert!(!activation.admit(&data, false, &issuers));
    }
    let mut next = claim();
    assert!(!activation.admit(&next, false, &issuers));
    assert!(activation.admit(&next, true, &issuers));
    let token = activation
        .protocol
        .create_external_token(next.clone())
        .0
        .clone();
    assert_eq!(activation.protocol.tokens().count(), MAX_TOKENS);
    assert!(!activation.admit(&next, false, &issuers));
    assert!(activation.protocol.data_for_token(&token).is_some());

    // A surface-less denial is live only as long as its connection. A
    // disconnected issuer cannot cause urgency or keep another client out.
    let departed = activation
        .protocol
        .tokens()
        .find(|(_, data)| data.client_id != next.client_id)
        .unwrap()
        .1
        .clone();
    assert!(issuers.live(&departed));
    handle.backend_handle().kill_client(
        departed.client_id.clone().unwrap(),
        DisconnectReason::ConnectionClosed,
    );
    assert!(!issuers.live(&departed));
    assert!(activation.admit(&next, false, &issuers));
    assert!(
        activation
            .protocol
            .tokens()
            .all(|(_, data)| data.client_id != departed.client_id)
    );
    assert!(activation.protocol.data_for_token(&token).is_some());

    next.timestamp = start + MAX_AGE;
    assert!(!activation.consume(&token, start, next.timestamp));
    assert!(activation.protocol.data_for_token(&token).is_none());
    assert!(activation.admit(&next, false, &issuers));
    assert_eq!(activation.protocol.tokens().count(), 0);
}
