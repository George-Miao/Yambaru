use std::cell::Cell;
use std::future::poll_fn;
use std::io;
use std::os::unix::net;
use std::path::Path;
use std::pin::pin;
use std::time::Duration;

use compio::buf::BufResult;
use compio::io::AsyncReadExt;
use compio::net::UnixStream;
use compio::runtime::{CancelToken, Runtime};
use compio::time::timeout;
use futures_channel::oneshot;
use futures_util::future::join;

use super::{Inbox, Turn, private_dir};
use crate::desktop::{
    Key, Layout, MAX_BYTES, MAX_NAME, MAX_OUTPUTS, MAX_PLACEMENTS, MAX_TAGS, MAX_WORKSPACES,
    Output, Placement, Snapshot, State, Tab, View, Workspace,
};
use crate::protocol::{receive, send};
use crate::{Client, Command, Failure, Handle, Outcome, Reply, Request, Server};

fn exercise(check: impl AsyncFnOnce(&Path, Handle, oneshot::Sender<()>)) {
    Runtime::new().unwrap().block_on(async {
        let dir = private_dir();
        let path = dir.path().join("session");
        let server = Server::bind_at(&path).unwrap();
        let handle = server.handle();
        let (stop, shutdown) = oneshot::channel();
        let run = server.run(async { shutdown.await.unwrap() });
        let (result, ()) = timeout(
            Duration::from_secs(3),
            join(run, check(&path, handle, stop)),
        )
        .await
        .unwrap();
        result.unwrap();
    });
}

pub(super) fn inventory(generation: u32) -> State {
    let output = Key {
        slot: 0,
        generation: 1,
    };
    let workspace = Key {
        slot: 2,
        generation,
    };
    State {
        keyboard: Some(output),
        presenting: false,
        outputs: vec![Output {
            key: output,
            connector: "DP-1".into(),
            displayed: Some(View {
                workspace,
                layout: Layout::Scroll,
                overview: false,
            }),
            workspaces: vec![Workspace {
                key: workspace,
                layout: Layout::MasterStack,
                subscriptions: vec!["work".into()],
                placements: vec![Placement {
                    window: Key {
                        slot: 1,
                        generation: 1,
                    },
                    home: true,
                    tags: vec!["work".into()],
                    urgent: false,
                    minimized: false,
                    always_on_top: true,
                    sticky: false,
                    scratchpad: false,
                    summoned: false,
                    displayed: true,
                    controller: true,
                    focused: true,
                    tab: None,
                }],
            }],
        }],
    }
}

#[test]
fn older_placements_default_to_ordinary_window_policy() {
    let state = inventory(1);
    let placement = &state.outputs[0].workspaces[0].placements[0];
    let mut wire = serde_json::to_value(placement).unwrap();
    assert_eq!(wire["always_on_top"], true);
    assert!(wire.get("sticky").is_none());
    assert!(wire.get("scratchpad").is_none());
    assert!(wire.get("summoned").is_none());
    assert!(wire.get("tab").is_none());
    wire.as_object_mut().unwrap().remove("always_on_top");
    let decoded: Placement = serde_json::from_value(wire).unwrap();
    assert!(!decoded.always_on_top);
    assert!(!decoded.sticky);
    assert!(!decoded.scratchpad);
    assert!(!decoded.summoned);
    assert_eq!(decoded.tab, None);
}

async fn read(client: &mut Client) -> Snapshot {
    let Outcome::Desktop(snapshot) = client.next().await.unwrap().unwrap().result else {
        panic!("expected a complete desktop replacement");
    };
    snapshot
}

async fn rejected(path: &Path, request: Request, error: Failure) {
    let mut client = Client::send(path, request).await.unwrap();
    assert_eq!(
        client.next().await.unwrap(),
        Some(Reply::error(request.id, error))
    );
    assert!(client.next().await.unwrap().is_none());
}

#[test]
fn lag_replaces_the_whole_model_and_redaction_supersedes_pending_publications() {
    exercise(async |path, handle, stop| {
        let watch = Request::new(1, Command::WatchDesktop);
        rejected(path, watch, Failure::Unavailable).await;
        handle.publish_desktop(inventory(1));
        let epoch = handle.snapshot().epoch;
        handle.binding();
        rejected(
            path,
            Request {
                expected_revision: Some(1),
                ..watch
            },
            Failure::StaleRevision,
        )
        .await;

        let mut query = Client::send(path, Request::new(2, Command::Desktop))
            .await
            .unwrap();
        let first = read(&mut query).await;
        assert_eq!(first.epoch, epoch);
        assert_eq!(*first.state, inventory(1));
        assert!(query.next().await.unwrap().is_none());
        let mut events = Client::send(
            path,
            Request {
                epoch: Some(epoch),
                expected_revision: Some(first.revision),
                ..watch
            },
        )
        .await
        .unwrap();
        assert_eq!(read(&mut events).await, first);

        // No yield to the writer. A policy action and identical inventories
        // must not advance this independent cursor or enqueue events.
        handle.binding();
        for generation in 1..=100 {
            handle.publish_desktop(inventory(generation));
            handle.publish_desktop(inventory(generation));
        }
        let reset = read(&mut events).await;
        assert_eq!(reset.revision, first.revision + 99);
        assert_eq!(*reset.state, inventory(100));
        let mut changed = inventory(100);
        changed.presenting = true;
        handle.publish_desktop(changed.clone());
        let pause = read(&mut events).await;
        assert_eq!(pause.revision, reset.revision + 1);
        assert_eq!(*pause.state, changed);
        changed.outputs[0].workspaces[0].placements[0].urgent = true;
        handle.publish_desktop(changed.clone());
        let next = read(&mut events).await;
        assert_eq!(next.revision, pause.revision + 1);
        assert_eq!(*next.state, changed);
        changed.outputs[0].workspaces[0].placements[0].sticky = true;
        handle.publish_desktop(changed.clone());
        let sticky = read(&mut events).await;
        assert_eq!(sticky.revision, next.revision + 1);
        assert_eq!(*sticky.state, changed);
        assert_eq!(handle.snapshot().counter, 2);

        handle.publish_desktop(inventory(101));
        handle.publish_desktop(State::default());
        let locked = read(&mut events).await;
        assert_eq!(*locked.state, State::default());
        let mut late = Client::send(path, watch).await.unwrap();
        assert_eq!(read(&mut late).await, locked);
        stop.send(()).unwrap();
        assert!(events.next().await.unwrap().is_none());
        assert!(late.next().await.unwrap().is_none());
        handle.publish_desktop(inventory(102));
        assert!(handle.desktop().is_none());
    });
}

#[test]
fn confirmed_tab_changes_replace_the_desktop_even_when_focus_stays_put() {
    exercise(async |path, handle, stop| {
        let mut state = inventory(1);
        handle.publish_desktop(state.clone());
        let mut events = Client::send(path, Request::new(1, Command::WatchDesktop))
            .await
            .unwrap();
        let mut revision = read(&mut events).await.revision;
        for tab in [
            Some(Tab {
                position: 2,
                count: 2,
            }),
            Some(Tab {
                position: 2,
                count: 3,
            }),
            None,
        ] {
            state.outputs[0].workspaces[0].placements[0].tab = tab;
            handle.publish_desktop(state.clone());
            let next = read(&mut events).await;
            revision += 1;
            assert_eq!(next.revision, revision);
            assert_eq!(*next.state, state);
        }
        stop.send(()).unwrap();
    });
}

#[test]
fn strip_changes_keep_the_confirmed_tab_until_the_replacement_is_displayed() {
    exercise(async |path, handle, stop| {
        let mut state = inventory(1);
        let space = &mut state.outputs[0].workspaces[0];
        space.layout = Layout::Scroll;
        let tab = Some(Tab {
            position: 1,
            count: 2,
        });
        space.placements[0].tab = tab;
        handle.publish_desktop(state.clone());
        let mut events = Client::send(path, Request::new(1, Command::WatchDesktop))
            .await
            .unwrap();
        let mut revision = read(&mut events).await.revision;
        for (policy, displayed, active) in [
            (Layout::Vertical, Layout::Scroll, tab),
            (Layout::Vertical, Layout::Vertical, tab),
            (Layout::Split, Layout::Vertical, tab),
            (Layout::Split, Layout::Split, None),
            (Layout::Vertical, Layout::Split, None),
            (Layout::Vertical, Layout::Vertical, tab),
            (Layout::Grid, Layout::Vertical, tab),
            (Layout::Grid, Layout::Grid, None),
            (Layout::Deck, Layout::Grid, None),
            (Layout::Deck, Layout::Deck, tab),
            (Layout::MasterStack, Layout::Deck, tab),
            (Layout::MasterStack, Layout::MasterStack, None),
        ] {
            let output = &mut state.outputs[0];
            output.workspaces[0].layout = policy;
            output.displayed.as_mut().unwrap().layout = displayed;
            output.workspaces[0].placements[0].tab = active;
            handle.publish_desktop(state.clone());
            let next = read(&mut events).await;
            revision += 1;
            assert_eq!(next.revision, revision);
            assert_eq!(*next.state, state);
        }
        stop.send(()).unwrap();
    });
}

#[test]
fn only_the_displayed_deck_limits_tab_markers_to_one_stack() {
    exercise(async |path, handle, stop| {
        let request = Request::new(1, Command::Desktop);
        let mut state = inventory(1);
        let space = &mut state.outputs[0].workspaces[0];
        space.layout = Layout::Deck;
        for position in 1..=2 {
            let mut tile = space.placements[0].clone();
            tile.window.slot += position;
            tile.always_on_top = false;
            tile.focused = false;
            tile.tab = Some(Tab { position, count: 2 });
            space.placements.push(tile);
        }
        for displayed in [Layout::Scroll, Layout::Vertical] {
            state.outputs[0].displayed.as_mut().unwrap().layout = displayed;
            handle.publish_desktop(state.clone());
            let mut client = Client::send(path, request).await.unwrap();
            assert_eq!(*read(&mut client).await.state, state);
        }
        state.outputs[0].workspaces[0].layout = Layout::Scroll;
        state.outputs[0].displayed.as_mut().unwrap().layout = Layout::Deck;
        handle.publish_desktop(state);
        rejected(path, request, Failure::Exhausted).await;
        stop.send(()).unwrap();
    });
}

#[test]
fn invalid_or_hidden_tabs_revoke_the_desktop() {
    exercise(async |path, handle, stop| {
        let request = Request::new(1, Command::Desktop);
        for (layout, policy) in [
            (Layout::Grid, Layout::Scroll),
            (Layout::MasterStack, Layout::Scroll),
            (Layout::Monocle, Layout::Scroll),
            (Layout::Split, Layout::Scroll),
            (Layout::Grid, Layout::Vertical),
            (Layout::MasterStack, Layout::Deck),
        ] {
            handle.publish_desktop(inventory(1));
            let mut state = inventory(1);
            let output = &mut state.outputs[0];
            output.displayed.as_mut().unwrap().layout = layout;
            output.workspaces[0].layout = policy;
            output.workspaces[0].placements[0].tab = Some(Tab {
                position: 1,
                count: 2,
            });
            handle.publish_desktop(state);
            rejected(path, request, Failure::Exhausted).await;
        }
        for (position, count, displayed) in [
            (0, 2, true),
            (3, 2, true),
            (1, 1, true),
            (1, MAX_PLACEMENTS as u32 + 1, true),
            (1, 2, false),
        ] {
            handle.publish_desktop(inventory(1));
            let mut state = inventory(1);
            let placement = &mut state.outputs[0].workspaces[0].placements[0];
            placement.tab = Some(Tab { position, count });
            placement.displayed = displayed;
            placement.controller = displayed;
            placement.focused = displayed;
            handle.publish_desktop(state);
            rejected(path, request, Failure::Exhausted).await;
        }
        stop.send(()).unwrap();
    });
}

#[test]
fn full_desktop_with_tab_positions_and_escaped_labels_fits_one_frame() {
    exercise(async |path, handle, stop| {
        let key = |index: usize| Key {
            slot: u32::MAX - index as u32,
            generation: u32::MAX,
        };
        let mut state = State {
            keyboard: Some(key(0)),
            presenting: true,
            outputs: (0..MAX_OUTPUTS)
                .map(|i| Output {
                    key: key(i),
                    connector: "\0".into(),
                    displayed: Some(View {
                        workspace: key(i),
                        layout: if i == 0 {
                            Layout::Vertical
                        } else {
                            Layout::MasterStack
                        },
                        overview: false,
                    }),
                    workspaces: Vec::new(),
                })
                .collect(),
        };
        for i in 0..MAX_WORKSPACES {
            state.outputs[i % MAX_OUTPUTS].workspaces.push(Workspace {
                key: key(i),
                layout: Layout::MasterStack,
                subscriptions: Vec::new(),
                placements: Vec::new(),
            });
        }
        // NUL takes six JSON bytes. Spend every label byte left by connectors.
        let bytes = MAX_BYTES - MAX_OUTPUTS;
        let space = &mut state.outputs[0].workspaces[0];
        space.subscriptions = (0..MAX_TAGS)
            .map(|i| "\0".repeat(bytes / MAX_TAGS + usize::from(i < bytes % MAX_TAGS)))
            .collect();
        let count = MAX_PLACEMENTS as u32;
        space.placements = (0..MAX_PLACEMENTS)
            .map(|i| Placement {
                window: key(i),
                home: false,
                tags: Vec::new(),
                urgent: false,
                minimized: true,
                always_on_top: true,
                sticky: true,
                scratchpad: true,
                summoned: true,
                displayed: true,
                controller: false,
                focused: false,
                tab: Some(Tab {
                    position: count,
                    count,
                }),
            })
            .collect();
        handle.publish_desktop(state);
        let mut client = Client::send(path, Request::new(u64::MAX, Command::Desktop))
            .await
            .unwrap();
        let reply = read(&mut client).await;
        assert_eq!(Some(reply.state.as_ref()), handle.desktop().as_deref());
        stop.send(()).unwrap();
    });
}

#[test]
fn scratchpad_policy_changes_advance_revisions_before_presentation() {
    exercise(async |path, handle, stop| {
        let mut state = inventory(1);
        let placement = &mut state.outputs[0].workspaces[0].placements[0];
        placement.displayed = false;
        placement.controller = false;
        placement.focused = false;
        handle.publish_desktop(state.clone());
        let mut events = Client::send(path, Request::new(1, Command::WatchDesktop))
            .await
            .unwrap();
        let mut revision = read(&mut events).await.revision;
        for (scratchpad, summoned) in [(true, false), (true, true), (true, false), (false, false)] {
            let placement = &mut state.outputs[0].workspaces[0].placements[0];
            placement.scratchpad = scratchpad;
            placement.summoned = summoned;
            handle.publish_desktop(state.clone());
            let next = read(&mut events).await;
            revision += 1;
            assert_eq!(next.revision, revision);
            assert_eq!(*next.state, state);
        }
        stop.send(()).unwrap();
    });
}

#[test]
fn revoking_an_initial_desktop_reply_closes_its_incomplete_frame() {
    partial_frame(Command::Desktop, Handle::reject_desktop);
}

#[test]
fn revoking_a_watch_update_survives_immediate_restoration() {
    partial_frame(Command::WatchDesktop, |handle| {
        handle.publish_desktop(State::default());
        handle.publish_desktop(inventory(3));
    });
}

fn partial_frame(command: Command, revoke: impl FnOnce(&Handle)) {
    Runtime::new().unwrap().block_on(async {
        let dir = private_dir();
        let server = Server::bind_at(dir.path().join("session")).unwrap();
        let handle = server.handle();
        let (peer, socket) = net::UnixStream::pair().unwrap();
        rustix::net::sockopt::set_socket_send_buffer_size(&socket, 4096).unwrap();
        let stream = UnixStream::from_std(socket).unwrap();
        let mut peer = UnixStream::from_std(peer).unwrap();
        let inbox = Inbox::new(&handle, 1);
        let turn = Turn(Cell::new(1));
        let stop = CancelToken::new();
        let mut job = pin!(server.serve(stream, &inbox, &stop, &turn));
        let drive = poll_fn(|cx| {
            let result = job.as_mut().poll(cx);
            inbox.dispatch(1, None, None);
            result
        });
        let check = async {
            let request = Request::new(1, command);
            let mut large = inventory(2);
            large.outputs[0].workspaces[0].subscriptions = vec!["x".repeat(250); 240];
            if command == Command::WatchDesktop {
                handle.publish_desktop(inventory(1));
                send(&peer, &request).await.unwrap();
                let first = receive(&peer).await.unwrap().unwrap();
                assert!(matches!(first.result, Outcome::Desktop(snapshot) if *snapshot.state == inventory(1)));
                handle.publish_desktop(large);
            } else {
                handle.publish_desktop(large);
                send(&peer, &request).await.unwrap();
            }
            // The header proves that the writer started. The complete body
            // cannot fit while we withhold reads, even with SO_SNDBUF doubled.
            let size = peer.read_u32().await.unwrap() as usize;
            assert!(size > 60_000);
            revoke(&handle);
            let BufResult(result, bytes) = peer.read_exact(Vec::with_capacity(size)).await;
            assert!(bytes.len() < size, "completed a revoked desktop frame");
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        };
        timeout(Duration::from_secs(2), async {
            let (result, ()) = join(drive, check).await;
            assert!(result.is_err());
        }).await.unwrap();
    });
}

#[test]
fn revoking_a_delivered_view_keeps_healthy_readers_current() {
    exercise(async |path, handle, stop| {
        handle.publish_desktop(inventory(1));
        let watch = Request::new(1, Command::WatchDesktop);
        let mut events = Client::send(path, watch).await.unwrap();
        assert_eq!(*read(&mut events).await.state, inventory(1));
        handle.publish_desktop(State::default());
        let redacted = read(&mut events).await;
        assert_eq!(*redacted.state, State::default());
        let mut late = Client::send(path, watch).await.unwrap();
        assert_eq!(read(&mut late).await, redacted);
        handle.publish_desktop(inventory(2));
        let restored = read(&mut events).await;
        assert_eq!(*restored.state, inventory(2));
        assert_eq!(read(&mut late).await, restored);
        stop.send(()).unwrap();
    });
}

#[test]
fn replacing_a_disconnected_session_requires_a_fresh_epoch() {
    Runtime::new().unwrap().block_on(async {
        let dir = private_dir();
        let path = dir.path().join("session");
        let watch = Request::new(1, Command::WatchDesktop);
        for epoch in [7, 8] {
            let handle = Handle::new(epoch, 1);
            let server = Server::bind_session(&path, handle.clone()).unwrap();
            handle.publish_desktop(inventory(epoch as u32));
            let (stop, shutdown) = oneshot::channel();
            let run = server.run(async { shutdown.await.unwrap() });
            let check = async {
                if epoch == 8 {
                    rejected(
                        &path,
                        Request {
                            epoch: Some(7),
                            ..watch
                        },
                        Failure::StaleEpoch,
                    )
                    .await;
                }
                let mut events = Client::send(&path, watch).await.unwrap();
                let state = read(&mut events).await;
                assert_eq!(state.epoch, epoch);
                assert_eq!(*state.state, inventory(epoch as u32));
                stop.send(()).unwrap();
                assert!(events.next().await.unwrap().is_none());
            };
            let (result, ()) = timeout(Duration::from_secs(3), join(run, check))
                .await
                .unwrap();
            result.unwrap();
        }
    });
}

#[test]
fn rejection_revokes_live_state_without_serializing_invalid_labels_or_stale_keys() {
    exercise(async |path, handle, stop| {
        let watch = Request::new(1, Command::WatchDesktop);
        handle.publish_desktop(inventory(1));
        let mut events = Client::send(path, watch).await.unwrap();
        let first = read(&mut events).await;
        let mut stale = inventory(2);
        stale.outputs[0]
            .displayed
            .as_mut()
            .unwrap()
            .workspace
            .generation = 1;
        handle.publish_desktop(stale);
        assert_eq!(
            events.next().await.unwrap(),
            Some(Reply::error(1, Failure::Exhausted))
        );
        assert!(events.next().await.unwrap().is_none());
        assert!(handle.desktop().is_none());

        let mut duplicate = inventory(2);
        let workspace = &mut duplicate.outputs[0].workspaces[0];
        workspace.placements.push(workspace.placements[0].clone());
        handle.publish_desktop(duplicate);
        rejected(path, watch, Failure::Exhausted).await;

        let mut stream = UnixStream::connect(path).await.unwrap();
        let request = Request::new(2, Command::Desktop);
        for tags in [
            vec!["x".repeat(MAX_NAME + 1)],
            vec!["x".repeat(MAX_NAME); MAX_BYTES / MAX_NAME + 1],
        ] {
            handle.publish_desktop(inventory(3));
            let mut large = inventory(4);
            large.outputs[0].workspaces[0].subscriptions = tags;
            handle.publish_desktop(large);
            send(&stream, &request).await.unwrap();
            let len = stream.read_u32().await.unwrap();
            let (_, bytes) = stream
                .read_exact(Vec::with_capacity(len as usize))
                .await
                .unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
                serde_json::to_value(Reply::error(2, Failure::Exhausted)).unwrap()
            );
        }
        handle.publish_desktop(inventory(5));
        let mut resumed = Client::send(path, watch).await.unwrap();
        let current = read(&mut resumed).await;
        assert!(current.revision > first.revision);
        assert_eq!(*current.state, inventory(5));
        handle.reject_desktop();
        assert_eq!(
            resumed.next().await.unwrap(),
            Some(Reply::error(1, Failure::Exhausted))
        );
        stop.send(()).unwrap();
    });
}
