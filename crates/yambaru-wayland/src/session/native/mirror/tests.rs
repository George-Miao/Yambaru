use std::os::unix::fs::FileExt;

use wayland_server::ListeningSocket;

use super::{Flip, Mirror, Proof, Source};
use crate::session::{GraphicsConfig, OutputConfig, Session, Target, tests as desktop};

#[test]
fn ambiguous_connector_revokes_even_a_copy_flipping_after_the_duplicate_unplugs() {
    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("copies")).unwrap();
    let mut session = Session::new(
        listener,
        Target::Virtual {
            width: 128,
            height: 96,
        },
        || {},
    )
    .unwrap();
    let state = &mut session.state;
    let source = state.heads[0].output.name();
    let mode = state.heads[0].output.current_mode().unwrap();
    let config = OutputConfig {
        mirror_of: Some(source.clone()),
        ..Default::default()
    };
    let sink = state
        .map_scanout(1, "vkms", "Projector", mode, &config)
        .unwrap();
    state.add_mirror(1, sink.clone(), source.clone(), Vec::new());
    state.sync_mirrors();
    assert!(state.space.output_geometry(&sink).is_none());
    assert_eq!(state.space.outputs().count(), 1);
    let old = Source {
        id: 0,
        frame: 2,
        epoch: state.mirror_epoch(0),
    };
    assert_ne!(old.epoch, 0);
    let pending = Flip {
        frame: 8,
        lock: state.lock_frame(1),
        requested: Some(old),
        copied: true,
    };
    let mut mirror = Mirror {
        pending: Some(pending),
        ..Default::default()
    };
    state
        .map_scanout(2, "vkms", &source, mode, &OutputConfig::default())
        .unwrap();
    state.sync_mirrors();
    assert_eq!(state.mirrors.source(1), None);
    assert_eq!(state.mirror_epoch(0), 0);
    assert_eq!(state.mirror_epoch(2), 0);
    state.remove_output(2);
    state.sync_mirrors();
    assert_eq!(state.mirrors.source(1), Some(0));
    assert!(!mirror.confirm(state, 1, 8, true));
    let fresh = Source {
        epoch: state.mirror_epoch(0),
        frame: 3,
        ..old
    };
    // Rejecting a receipt does not undo the physical flip. The controller
    // must latch black before waiting for another asynchronous copy.
    let black = mirror.next(state, 1, Some(fresh), true, 9).unwrap();
    assert!(black.requested.is_none());
    mirror.pending = Some(black);
    assert!(mirror.confirm(state, 1, 9, true));
    let next = mirror.next(state, 1, Some(fresh), false, 10).unwrap();
    assert!(next.requested == Some(fresh));
    mirror.pending = Some(Flip {
        copied: true,
        ..next
    });
    assert!(mirror.confirm(state, 1, 10, true));
    assert!(
        mirror
            .shown
            .unwrap()
            .requested
            .unwrap()
            .current(Some(Source { frame: 4, ..fresh }))
    );
}

#[test]
fn changing_one_mirror_filter_does_not_blank_a_sibling_copy() {
    paired(|session| {
        let file = tempfile::tempfile().unwrap();
        file.write_all_at(&[93; 16384], 0).unwrap();
        let (conn, events, client, surface) = desktop::attach(session, &file);
        session.present_workspaces().unwrap();
        let state = &mut session.state;
        let mut projector = Mirror::default();
        let mut monitor = Mirror::default();
        let first = queue(state, &mut projector, 1);
        let other = queue(state, &mut monitor, 2);
        assert!(monitor.confirm(state, 2, 1, true));
        // The source advances while the slower monitor still shows frame 1.
        let next = tempfile::tempfile().unwrap();
        next.write_all_at(&[164; 16384], 0).unwrap();
        client.attach_buffer(&events.handle(), &surface, &next);
        conn.flush().unwrap();
        session.dispatch().unwrap();
        session.present_workspaces().unwrap();
        let state = &mut session.state;
        let mut config = GraphicsConfig::default();
        for name in ["Screen-1", "Screen-2"] {
            let sink = config.outputs.entry(name.into()).or_default();
            sink.mirror_of = Some(state.heads[0].output.name());
            sink.mirror_private_apps.push("Vault".into());
        }
        config
            .outputs
            .get_mut("Screen-1")
            .unwrap()
            .mirror_private_apps
            .push("Chat".into());
        state.reload_mirror_privacy(&config);
        assert!(!projector.confirm(state, 1, 1, true));
        assert!(!state.mirror_current(1, 0, first.epoch));
        assert!(state.mirror_current(2, 0, other.epoch));
        assert!(monitor.next(state, 2, Some(other), false, 2).is_none());
        let latest = Source { frame: 2, ..other };
        assert!(
            monitor
                .next(state, 2, Some(latest), false, 2)
                .unwrap()
                .requested
                == Some(latest)
        );
        assert!(state.software_mirror(1, &mut Proof::default()).is_none());
        let sibling = |state: &super::State| {
            let mut proof = Proof::default();
            let pixels = state.software_mirror(2, &mut proof).unwrap().1;
            assert_eq!(
                pixels.as_chunks::<4>().0[40 * 128 + 56],
                [164, 164, 164, 255]
            );
        };
        sibling(state);
        let output = &mut session.outputs[0];
        state
            .draw_head(0, &mut session.renderer, &output.head, &mut output.image)
            .unwrap();
        state.submit_workspace(0);
        sibling(state);
        assert!(state.confirm_scene(0, None));
        sibling(state);
        state.remove_mirror(1);
        sibling(state);
    });
}

#[test]
fn pending_and_visible_copies_keep_their_own_permission_until_retired() {
    paired(|session| {
        let file = tempfile::tempfile().unwrap();
        file.write_all_at(&[93; 16384], 0).unwrap();
        let (conn, _queue, client, _surface) = desktop::attach(session, &file);
        session.present_workspaces().unwrap();
        let placement = session.state.focused_target().unwrap().placement;
        let mut slow = Mirror::default();
        let mut fast = Mirror::default();
        let queued = queue(&mut session.state, &mut slow, 1);
        let front = queue(&mut session.state, &mut fast, 2);
        assert!(fast.confirm(&mut session.state, 2, 1, true));

        // The app is no longer among either set of source layers when it
        // changes identity. A following public name cannot redeem the copy.
        session.workspace_hide(placement).unwrap();
        session.state.update_workspaces().unwrap();
        session.present_workspaces().unwrap();
        assert!(session.state.layers.is_empty());
        let top = client.toplevel.as_ref().unwrap();
        top.set_app_id("Vault".into());
        top.set_app_id("Public".into());
        conn.flush().unwrap();
        session.server.dispatch(&mut session.state).unwrap();
        session.workspace_unhide(placement).unwrap();
        session.state.update_workspaces().unwrap();
        session.present_workspaces().unwrap();
        let state = &mut session.state;
        assert_ne!(queued.epoch, state.mirrors.permission(1));
        assert_ne!(front.epoch, state.mirrors.permission(2));
        assert!(!slow.confirm(state, 1, 1, true));
        for (id, mirror) in [(1, slow), (2, fast)] {
            let fresh = Source {
                id: 0,
                frame: 4,
                epoch: state.mirrors.permission(id),
            };
            let next = mirror.next(state, id, Some(fresh), false, 2).unwrap();
            assert!(next.requested.is_none(), "stale content on sink {id}");
        }
    });
}

#[test]
fn leaving_overview_before_a_late_flip_cannot_restore_the_old_copy() {
    paired(|session| {
        let file = tempfile::tempfile().unwrap();
        file.write_all_at(&[93; 16384], 0).unwrap();
        let _client = desktop::attach(session, &file);
        session.present_workspaces().unwrap();
        let mut slow = Mirror::default();
        let mut fast = Mirror::default();
        queue(&mut session.state, &mut slow, 1);
        let front = queue(&mut session.state, &mut fast, 2);
        assert!(fast.confirm(&mut session.state, 2, 1, true));
        session
            .state
            .shortcut(crate::keyboard::Action::Overview, None);
        session.present_workspaces().unwrap();
        assert_eq!(
            session.workspace_status(0).unwrap().mode,
            crate::WorkspaceMode::Overview
        );
        assert!(!session.state.mirror_current(2, 0, front.epoch));
        session.state.cancel_navigation();
        session.present_workspaces().unwrap();
        assert!(!slow.confirm(&mut session.state, 1, 1, true));
        let fresh = Source {
            id: 0,
            frame: 3,
            epoch: session.state.mirrors.permission(1),
        };
        assert!(
            slow.next(&session.state, 1, Some(fresh), false, 2)
                .unwrap()
                .requested
                .is_none()
        );
    });
}

#[test]
fn a_public_restack_keeps_both_shown_and_queued_copies() {
    paired(|session| {
        let a = tempfile::tempfile().unwrap();
        a.write_all_at(&[93; 16384], 0).unwrap();
        let b = tempfile::tempfile().unwrap();
        b.write_all_at(&[181; 16384], 0).unwrap();
        let (conn, events, client, root) = desktop::attach(session, &a);
        let qh = events.handle();
        let child = client.compositor.as_ref().unwrap().create_surface(&qh, ());
        let role = client
            .subcompositor
            .as_ref()
            .unwrap()
            .get_subsurface(&child, &root, &qh, ());
        role.set_position(64, 0);
        client.attach_buffer(&qh, &child, &b);
        client
            .xdg
            .as_ref()
            .unwrap()
            .set_window_geometry(0, 0, 128, 64);
        root.commit();
        conn.flush().unwrap();
        session.dispatch().unwrap();
        session.present_workspaces().unwrap();
        let pixels = session
            .state
            .software_mirror(1, &mut Proof::default())
            .unwrap()
            .1;
        let pixels = pixels.as_chunks::<4>().0;
        // One tiled column is 64 logical pixels wide. The shared 128x64
        // geometry fits with two adjacent 32px-wide samples.
        assert_eq!(pixels[48 * 128 + 16], [93, 93, 93, 255]);
        assert_eq!(pixels[48 * 128 + 48], [181, 181, 181, 255]);
        let before = session.state.layers[0].surface.clone();
        let mut fast = Mirror::default();
        let mut slow = Mirror::default();
        let shown = queue(&mut session.state, &mut fast, 1);
        queue(&mut session.state, &mut slow, 2);
        assert!(fast.confirm(&mut session.state, 1, 1, true));

        role.place_below(&root);
        root.commit();
        conn.flush().unwrap();
        session.dispatch().unwrap();
        session.present_workspaces().unwrap();
        assert_ne!(before, session.state.layers[0].surface);
        assert!(session.state.mirror_current(1, 0, shown.epoch));
        assert!(slow.confirm(&mut session.state, 2, 1, true));
    });
}

#[test]
fn declining_before_or_after_drawing_keeps_the_confirmed_software_copy() {
    paired(|session| {
        let a = tempfile::tempfile().unwrap();
        a.write_all_at(&[93; 16384], 0).unwrap();
        let (conn, events, client, surface) = desktop::attach(session, &a);
        session.present_workspaces().unwrap();
        let read = |state: &super::State| {
            let mut proof = Proof::default();
            state
                .software_mirror(1, &mut proof)
                .unwrap()
                .1
                .as_chunks::<4>()
                .0[40 * 128 + 56]
        };
        let state = &mut session.state;
        assert_eq!(read(state), [93, 93, 93, 255]);
        assert!(!state.submitted(0, 1, 2, Ok(false)).unwrap());
        assert_eq!(read(state), [93, 93, 93, 255]);
        let b = tempfile::tempfile().unwrap();
        b.write_all_at(&[182; 16384], 0).unwrap();
        client.attach_buffer(&events.handle(), &surface, &b);
        conn.flush().unwrap();
        session.server.dispatch(state).unwrap();
        state.update_workspaces().unwrap();
        let output = &mut session.outputs[0];
        for accepted in [false, true] {
            state
                .draw_head(0, &mut session.renderer, &output.head, &mut output.image)
                .unwrap();
            assert_eq!(state.submitted(0, 1, 2, Ok(accepted)).unwrap(), accepted);
            assert_eq!(read(state), [93, 93, 93, 255]);
        }
        assert!(state.confirm_scene(0, None));
        assert_eq!(read(state), [182, 182, 182, 255]);
    });
}

#[cfg(feature = "test-input")]
#[test]
fn entering_lock_retires_idle_sink_intervals_before_the_first_cover_flip() {
    use std::time::Duration;

    use super::super::rate::{sample_fps, snapshot};

    paired(|session| {
        let sink = session.state.mirrors.outputs().next().unwrap().1.clone();
        sample_fps(&sink, Duration::ZERO);
        sample_fps(&sink, Duration::from_millis(16));
        assert_eq!(snapshot(&sink).1.unwrap().flip_intervals_us(), &[16_000]);
        assert!(session.request_lock());
        assert_eq!(snapshot(&sink), (None, None));
    });
}

fn paired(test: impl FnOnce(&mut Session)) {
    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("two-projectors")).unwrap();
    let mut session = Session::new(
        listener,
        Target::Virtual {
            width: 128,
            height: 96,
        },
        || {},
    )
    .unwrap();
    let state = &mut session.state;
    state.enable_desktop().unwrap();
    let output = &session.outputs[0].head;
    let name = output.name();
    state.connect_workspace(0, output, &name).unwrap();
    let config = OutputConfig {
        mirror_of: Some(name.clone()),
        ..Default::default()
    };
    for id in [1, 2] {
        let sink = state
            .map_scanout(
                id,
                "vkms",
                &format!("Screen-{id}"),
                output.current_mode().unwrap(),
                &config,
            )
            .unwrap();
        state.add_mirror(id, sink, name.clone(), vec!["Vault".into()]);
    }
    state.sync_mirrors();
    session.dispatch().unwrap();
    test(&mut session);
}

fn queue(state: &mut super::State, mirror: &mut Mirror, sink: usize) -> Source {
    let source = Source {
        id: 0,
        frame: 1,
        epoch: state.mirrors.permission(sink),
    };
    let mut proof = Proof::default();
    let (_, pixels) = state.software_mirror(sink, &mut proof).unwrap();
    assert_eq!(pixels.as_chunks::<4>().0[48 * 128 + 16], [93, 93, 93, 255]);
    *state.mirrors.pending(sink) = proof;
    let next = mirror.next(state, sink, Some(source), false, 1).unwrap();
    mirror.pending = Some(Flip {
        copied: true,
        ..next
    });
    source
}
