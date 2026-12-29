use std::os::unix::net;
use std::path::Path;
use std::pin::pin;
use std::time::Duration;

use compio::io::AsyncReadExt;
use compio::net::UnixStream;
use compio::runtime::Runtime;
use compio::time::timeout;
use futures_util::future::join;
use futures_util::poll;
use serde_json::{Value, json};

use super::desktop::inventory;
use super::{Inbox, blocked, exercise, private_dir, query};
use crate::desktop::{Key, State};
use crate::protocol::{receive, send};
use crate::server::inbox::Answer;
use crate::{
    Client, Color, Command, Failure, Handle, Outcome, Pick, PickKind, Reply, Request, Server,
    Source, Stats,
};

const OUTPUT: Key = Key {
    slot: 0,
    generation: 1,
};
const WORKSPACE: Key = Key {
    slot: 2,
    generation: 7,
};
const WINDOW: Key = Key {
    slot: 1,
    generation: 1,
};

const PICKS: [Command; 2] = [Command::PickWindow, Command::PickColor];
const RGB: [u8; 3] = [0, 137, 255];

fn confirm(pick: Pick) {
    match pick.kind() {
        PickKind::Window => pick.window(OUTPUT, WORKSPACE, WINDOW),
        PickKind::Color => pick.color(OUTPUT, WORKSPACE, WINDOW, RGB),
    }
}

async fn start(path: &Path, handle: &Handle, command: Command) -> (Client, Pick) {
    let mut idle = pin!(handle.next_pick());
    assert!(poll!(idle.as_mut()).is_pending());
    let request = Request {
        epoch: Some(handle.snapshot().epoch),
        ..Request::new(3, command)
    };
    let client = Client::send(path, request).await.unwrap();
    let pick = idle.await;
    assert!(pick.pending());
    (client, pick)
}

async fn busy(path: &Path) {
    for command in PICKS {
        assert_eq!(
            query(path, Request::new(3, command)).await,
            Reply::error(3, Failure::Busy)
        );
    }
}

async fn single_reply(mut peer: UnixStream) -> Value {
    let size = peer.read_u32().await.unwrap() as usize;
    let (_, bytes) = peer.read_exact(Vec::with_capacity(size)).await.unwrap();
    assert!(receive(&peer).await.unwrap().is_none());
    serde_json::from_slice(&bytes).unwrap()
}

async fn rejected(mut client: Client, error: Failure) {
    assert_eq!(client.next().await.unwrap(), Some(Reply::error(3, error)));
    assert!(client.next().await.unwrap().is_none());
}

#[test]
fn only_a_matching_request_can_claim_the_picker_and_receive_one_owner() {
    exercise(async |path, handle, stop| {
        handle.publish_desktop(inventory(7));
        let request = Request::new(3, Command::PickWindow);
        let before = handle.snapshot();
        assert_eq!(
            query(path, request).await,
            Reply::error(3, Failure::Unavailable)
        );
        let mut idle = pin!(handle.next_pick());
        assert!(poll!(idle.as_mut()).is_pending());
        for (request, error) in [
            (
                Request {
                    epoch: Some(!before.epoch),
                    ..request
                },
                Failure::StaleEpoch,
            ),
            (
                Request {
                    expected_revision: Some(before.revision + 1),
                    ..request
                },
                Failure::StaleRevision,
            ),
        ] {
            assert_eq!(query(path, request).await, Reply::error(3, error));
        }
        let peer = UnixStream::connect(path).await.unwrap();
        send(
            &peer,
            &json!({"version":1, "id":3, "command":"pick-window"}),
        )
        .await
        .unwrap();
        let pick = idle.await;
        assert_eq!(pick.kind(), PickKind::Window);
        busy(path).await;
        let mut updated = inventory(7);
        let placement = &mut updated.outputs[0].workspaces[0].placements[0];
        placement.focused = false;
        placement.urgent = true;
        handle.publish_desktop(updated);
        assert!(pick.pending());
        pick.window(OUTPUT, WORKSPACE, WINDOW);
        assert_eq!(
            single_reply(peer).await,
            json!({
                "version": 1, "id": 3, "type": "picked-window", "epoch": before.epoch,
                "output": OUTPUT, "workspace": WORKSPACE, "window": WINDOW,
            })
        );

        let (mut client, pick) = start(path, &handle, Command::PickWindow).await;
        pick.window(OUTPUT, WORKSPACE, WINDOW);
        assert_eq!(
            client.next().await.unwrap(),
            Some(Reply::new(
                3,
                Outcome::PickedWindow {
                    epoch: before.epoch,
                    output: OUTPUT,
                    workspace: WORKSPACE,
                    window: WINDOW,
                }
            ))
        );
        assert!(client.next().await.unwrap().is_none());
        assert_eq!(handle.snapshot(), before);
        stop.send(()).unwrap();
    });
}

#[test]
fn color_uses_the_same_picker_but_shares_only_the_confirmed_srgb_sample() {
    exercise(async |path, handle, stop| {
        handle.publish_desktop(inventory(7));
        let before = handle.snapshot();
        let mut idle = pin!(handle.next_pick());
        assert!(poll!(idle.as_mut()).is_pending());
        let peer = UnixStream::connect(path).await.unwrap();
        send(&peer, &json!({"version":1, "id":1, "command":"pick-color"}))
            .await
            .unwrap();
        let pick = idle.await;
        assert_eq!(pick.kind(), PickKind::Color);
        busy(path).await;
        pick.color(OUTPUT, WORKSPACE, WINDOW, RGB);
        assert_eq!(
            single_reply(peer).await,
            json!({
                "version": 1, "id": 1, "type": "picked-color", "epoch": before.epoch,
                "space": "srgb", "rgb": [0, 137, 255],
            })
        );

        let (mut client, pick) = start(path, &handle, Command::PickColor).await;
        pick.color(OUTPUT, WORKSPACE, WINDOW, RGB);
        assert_eq!(
            client.next().await.unwrap(),
            Some(Reply::new(
                3,
                Outcome::PickedColor {
                    epoch: before.epoch,
                    color: Color::Srgb(RGB),
                }
            ))
        );
        assert!(client.next().await.unwrap().is_none());
        assert_eq!(handle.snapshot(), before);
        stop.send(()).unwrap();
    });
}

#[test]
fn a_confirmation_of_the_wrong_kind_discloses_neither_result() {
    exercise(async |path, handle, stop| {
        handle.publish_desktop(inventory(7));
        let (client, pick) = start(path, &handle, Command::PickColor).await;
        pick.window(OUTPUT, WORKSPACE, WINDOW);
        rejected(client, Failure::Cancelled).await;
        let (client, pick) = start(path, &handle, Command::PickWindow).await;
        pick.color(OUTPUT, WORKSPACE, WINDOW, RGB);
        rejected(client, Failure::Cancelled).await;
        stop.send(()).unwrap();
    });
}

#[test]
fn abandoned_and_revoked_picks_release_the_worker_and_settle_once() {
    for command in PICKS {
        let stats = exercise(async |path, handle, stop| {
            handle.publish_desktop(inventory(7));
            let (client, pick) = start(path, &handle, command).await;
            pick.unavailable();
            rejected(client, Failure::Unavailable).await;
            let (client, pick) = start(path, &handle, command).await;
            drop(pick);
            rejected(client, Failure::Cancelled).await;

            let (client, mut pick) = start(path, &handle, command).await;
            assert!(poll!(pin!(pick.cancelled())).is_pending());
            join(pick.cancelled(), async { drop(client) }).await;
            assert!(!pick.pending());
            drop(pick);

            let (client, mut pick) = start(path, &handle, command).await;
            join(pick.cancelled(), async { handle.revoke_native() }).await;
            assert!(!pick.pending());
            confirm(pick);
            rejected(client, Failure::Cancelled).await;

            let (client, mut pick) = start(path, &handle, command).await;
            stop.send(()).unwrap();
            pick.cancelled().await;
            assert!(!pick.pending());
            rejected(client, Failure::Cancelled).await;
        });
        assert_eq!(
            stats,
            Stats {
                admitted: 5,
                settled: 5,
                cancelled: 4,
                active: 0
            }
        );
    }
}

#[test]
fn a_stale_or_visible_non_owner_cannot_be_shared() {
    exercise(async |path, handle, stop| {
        for command in PICKS {
            let (client, pick) = start(path, &handle, command).await;
            confirm(pick);
            rejected(client, Failure::Cancelled).await;
        }

        let mut copy = inventory(7);
        let placement = &mut copy.outputs[0].workspaces[0].placements[0];
        placement.focused = false;
        placement.controller = false;
        for state in [copy, inventory(8)] {
            handle.publish_desktop(state);
            for command in PICKS {
                let (client, pick) = start(path, &handle, command).await;
                confirm(pick);
                rejected(client, Failure::Cancelled).await;
            }
        }
        handle.reject_desktop();
        let mut idle = pin!(handle.next_pick());
        assert!(poll!(idle.as_mut()).is_pending());
        for command in PICKS {
            assert_eq!(
                query(path, Request::new(3, command)).await,
                Reply::error(3, Failure::Unavailable)
            );
        }
        assert!(poll!(idle.as_mut()).is_pending());
        stop.send(()).unwrap();
    });
}

fn bounded(check: impl Future<Output = ()>) {
    Runtime::new().unwrap().block_on(async {
        timeout(Duration::from_secs(2), check).await.unwrap();
    });
}

#[test]
fn restoration_never_resurrects_a_selection_at_any_handoff() {
    for command in PICKS {
        bounded(restoration(command));
    }
}

async fn restoration(command: Command) {
    enum Stage {
        Queued,
        Delivered,
        Confirmed,
        Writing,
    }

    let dir = private_dir();
    let server = Server::bind_at(dir.path().join("session")).unwrap();
    let handle = server.handle();
    handle.publish_desktop(inventory(7));
    let inbox = Inbox::new(&handle, 1);
    for stage in [
        Stage::Queued,
        Stage::Delivered,
        Stage::Confirmed,
        Stage::Writing,
    ] {
        let (peer, stream) = net::UnixStream::pair().unwrap();
        let stream = UnixStream::from_std(stream).unwrap();
        let peer = UnixStream::from_std(peer).unwrap();
        let mut idle = pin!(handle.next_pick());
        assert!(poll!(idle.as_mut()).is_pending());
        let request = Request::new(1, command);
        let mut answer = pin!(inbox.request(request, Source::Binding, Some(&stream)));
        assert!(poll!(answer.as_mut()).is_pending());
        if matches!(stage, Stage::Queued) {
            handle.revoke_native();
        }
        inbox.dispatch(1, None, None);
        if matches!(stage, Stage::Queued) {
            assert!(poll!(idle.as_mut()).is_pending());
        } else {
            if matches!(stage, Stage::Delivered) {
                handle.publish_desktop(State::default());
                handle.publish_desktop(inventory(7));
            }
            let pick = idle.await;
            assert_eq!(pick.pending(), !matches!(stage, Stage::Delivered));
            confirm(pick);
            if matches!(stage, Stage::Confirmed) {
                handle.revoke_native();
            }
        }
        let answer = answer.await;
        if matches!(stage, Stage::Writing) {
            handle.publish_desktop(inventory(8));
            handle.publish_desktop(inventory(7));
        }
        server.write_answer(&stream, 1, answer).await.unwrap();
        assert_eq!(
            receive(&peer).await.unwrap(),
            Some(Reply::error(1, Failure::Cancelled))
        );
    }
    assert_eq!(handle.stats().settled, 4);
}

async fn confirmed(
    handle: &Handle,
    inbox: &Inbox<'_>,
    stream: &UnixStream,
    command: Command,
) -> Answer {
    let mut idle = pin!(handle.next_pick());
    assert!(poll!(idle.as_mut()).is_pending());
    let request = Request::new(1, command);
    let mut answer = pin!(inbox.request(request, Source::Binding, Some(stream)));
    assert!(poll!(answer.as_mut()).is_pending());
    inbox.dispatch(1, None, None);
    confirm(idle.await);
    answer.await
}

#[test]
fn withdrawal_after_confirmation_but_before_the_writer_prevents_disclosure() {
    bounded(async {
        let dir = private_dir();
        let server = Server::bind_at(dir.path().join("session")).unwrap();
        let handle = server.handle();
        let inbox = Inbox::new(&handle, 1);
        handle.publish_desktop(inventory(7));
        for command in PICKS {
            let (peer, stream) = net::UnixStream::pair().unwrap();
            let stream = UnixStream::from_std(stream).unwrap();
            let peer = UnixStream::from_std(peer).unwrap();
            let answer = confirmed(&handle, &inbox, &stream, command).await;
            rustix::net::shutdown(&peer, rustix::net::Shutdown::Write).unwrap();
            assert!(server.write_answer(&stream, 1, answer).await.is_err());
            drop(stream);
            assert!(receive(&peer).await.unwrap().is_none());
        }
    });
}

#[test]
fn protection_synchronously_closes_a_blocked_selection_before_restoration() {
    bounded(async {
        for command in PICKS {
            let dir = private_dir();
            let server = Server::bind_at(dir.path().join("session")).unwrap();
            let handle = server.handle();
            let inbox = Inbox::new(&handle, 1);
            for revoke in [
                Handle::revoke_native as fn(&Handle),
                Handle::reject_desktop,
                Handle::close,
            ] {
                handle.publish_desktop(inventory(7));
                let (stream, mut peer, padding) = blocked();
                let answer = confirmed(&handle, &inbox, &stream, command).await;
                let mut writer = pin!(server.write_answer(&stream, 1, answer));
                assert!(poll!(writer.as_mut()).is_pending());
                revoke(&handle);
                handle.publish_desktop(inventory(7));
                peer.read_exact(Vec::<u8>::with_capacity(padding))
                    .await
                    .0
                    .unwrap();
                assert!(receive(&peer).await.unwrap().is_none());
                assert!(writer.await.is_err());
            }
        }
    });
}
