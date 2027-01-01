use std::os::unix::fs::FileExt;

use smithay::output::{Output, PhysicalProperties, Subpixel};
use yambaru_color::style::Role;
use yambaru_core::Subscription;
use yambaru_core::control::Transfer;

use super::{Session, desktop, exercise};
use crate::keyboard::Action;
use crate::session::cast::paint::BACKGROUND;
use crate::session::mirror::Proof;
use crate::{GraphicsConfig, SceneProfile, Style, TestInput, Timing, WorkspaceMode};

fn bind(session: &mut Session, source: usize, id: usize, private: Vec<String>) {
    let sink = Output::new(
        format!("Sink-{id}"),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "Yambaru".into(),
            model: "Virtual".into(),
        },
    );
    let head = &session.outputs[source].head;
    sink.change_current_state(head.current_mode(), None, None, None);
    session.state.add_mirror(id, sink, head.name(), private);
}

fn submit(session: &mut Session) {
    let output = &mut session.outputs[0];
    session
        .state
        .draw_head(0, &mut session.renderer, &output.head, &mut output.image)
        .unwrap();
    session.state.submit_workspace(0);
}

fn mirror(session: &Session, sink: usize) -> Option<([u32; 2], &[u8])> {
    session.state.software_mirror(sink, &mut Proof::default())
}

fn pixel(session: &Session, sink: usize, x: usize, y: usize) -> [u8; 4] {
    let (size, bytes) = mirror(session, sink).unwrap();
    assert_eq!(size, [128, 96]);
    assert_eq!(bytes.len(), 128 * 96 * 4);
    bytes.as_chunks::<4>().0[y * 128 + x]
}

#[test]
fn the_same_flip_can_feed_a_share_and_two_different_mirror_policies() {
    for styled in [false, true] {
        exercise(|session, mut portal| {
            portal.close(session);
            portal.start(session, 0, true);
            let file = tempfile::tempfile().unwrap();
            file.write_all_at(&[94; 16384], 0).unwrap();
            let (conn, _queue, client, surface) = desktop::attach(session, &file);
            client
                .toplevel
                .as_ref()
                .unwrap()
                .set_app_id("Slides".into());
            surface.commit();
            conn.flush().unwrap();
            session.server.dispatch(&mut session.state).unwrap();
            if styled {
                session
                    .set_workspace_scene(SceneProfile {
                        timing: Timing::REDUCED,
                        style: Style {
                            inactive_dim: 0,
                            ..Default::default()
                        },
                    })
                    .unwrap();
            }
            session.state.update_workspaces().unwrap();
            session.present_workspaces().unwrap();
            bind(session, 0, 1, vec!["Slides".into()]);
            bind(session, 0, 2, vec!["slides".into()]);
            session.state.sync_mirrors();
            portal.capture(session);
            session.dispatch_cast().unwrap();
            session.input(TestInput::Motion(56., 40., 1));
            submit(session);
            assert!(mirror(session, 1).is_none());
            assert!(mirror(session, 2).is_none());
            assert!(session.state.confirm_scene(0, None));
            session.dispatch_cast().unwrap();
            assert!(portal.read(session));
            assert_eq!(portal.pixel(56, 40), [255; 4]);
            // Sample on the client, outside the cursor's 13-pixel cross.
            assert_eq!(portal.pixel(40, 40), [94, 94, 94, 255], "styled={styled}");
            assert_eq!(pixel(session, 1, 56, 40), BACKGROUND.to_ne_bytes());
            assert_eq!(pixel(session, 2, 56, 40), [94, 94, 94, 255]);
            // The share indicator is display-only, including its border.
            assert_eq!(pixel(session, 2, 0, 0), BACKGROUND.to_ne_bytes());

            session
                .configure_graphics(GraphicsConfig {
                    private_apps: vec!["Slides".into()],
                    ..Default::default()
                })
                .unwrap();
            assert!(mirror(session, 2).is_none());
            session.present_workspaces().unwrap();
            assert_eq!(pixel(session, 2, 56, 40), BACKGROUND.to_ne_bytes());
        });
    }
}

#[test]
fn a_shared_window_needs_a_new_owner_frame_even_under_a_solid_display_ring() {
    for styled in [false, true] {
        exercise(|session, _original| {
            let file = tempfile::tempfile().unwrap();
            file.write_all_at(&[61; 16384], 0).unwrap();
            let _resident = desktop::attach(session, &file);
            if styled {
                // No client pixels survive this ring on the display or
                // portal. Every client pixel still needs proof on the mirror.
                session
                    .set_workspace_scene(SceneProfile {
                        timing: Timing::REDUCED,
                        style: Style {
                            radius: 0,
                            ring: 128,
                            ..Default::default()
                        },
                    })
                    .unwrap();
            }
            let right = session.state.virtual_output(1, 128, 1., 128, 96).unwrap();
            session
                .state
                .connect_workspace(1, &right.head, &right.head.name())
                .unwrap();
            session.outputs.push(right);
            session.state.update_workspaces().unwrap();
            session.present_workspaces().unwrap();
            // Hotplug revokes the original portal and its chooser. Authorize
            // a new monitor stream only after both outputs have presented.
            let mut portal = super::Portal::new(session);
            portal.start(session, 0, false);
            let left = session.workspace_output(0).unwrap();
            let right = session.workspace_output(1).unwrap();
            let scene = session.workspace_scene().unwrap();
            let home = scene.views(left).next().unwrap().target;
            let workspace = scene.desktop().active(right).unwrap();
            session
                .workspace_subscribe(workspace, "shared", Subscription::Saved)
                .unwrap();
            session
                .workspace_share(home.placement.window, "shared")
                .unwrap();
            bind(session, 0, 2, Vec::new());
            bind(session, 1, 3, Vec::new());
            session.state.sync_mirrors();
            session.state.update_workspaces().unwrap();
            session.present_workspaces().unwrap();
            let copy = session
                .workspace_scene()
                .unwrap()
                .views(right)
                .next()
                .unwrap()
                .target;
            let client = [61, 61, 61, 255];
            assert_eq!(pixel(session, 2, 56, 40), client);
            assert_eq!(pixel(session, 3, 56, 40), BACKGROUND.to_ne_bytes());

            // Transfer while the old owner has both a shown and a pending
            // frame. Neither receipt may outlive the transfer.
            submit(session);
            assert_eq!(session.workspace_focus(copy).unwrap(), Transfer::Applied);
            assert!(mirror(session, 2).is_none());
            assert!(session.state.confirm_scene(0, None));
            assert!(mirror(session, 2).is_none());
            assert_eq!(pixel(session, 3, 56, 40), BACKGROUND.to_ne_bytes());

            portal.capture(session);
            session.dispatch_cast().unwrap();
            session.state.update_workspaces().unwrap();
            session.present_workspaces().unwrap();
            session.dispatch_cast().unwrap();
            assert!(portal.read(session));
            let [r, g, b] = Role::Preview.rgb();
            assert_eq!(
                portal.pixel(56, 40),
                if styled { [b, g, r, 255] } else { client }
            );
            assert_eq!(
                session.workspace_status(0).unwrap().mode,
                WorkspaceMode::Idle
            );
            assert_eq!(pixel(session, 2, 56, 40), BACKGROUND.to_ne_bytes());
            assert_eq!(pixel(session, 3, 56, 40), client);

            session.state.clear_mirror_paint(Some(0));
            assert!(mirror(session, 2).is_none());
            assert_eq!(pixel(session, 3, 56, 40), client);
        });
    }
}

#[test]
fn only_a_confirmed_canonical_frame_in_this_interval_can_supply_a_copy() {
    exercise(|session, _portal| {
        let file = tempfile::tempfile().unwrap();
        file.write_all_at(&[61; 16384], 0).unwrap();
        let _resident = desktop::attach(session, &file);
        bind(session, 0, 1, Vec::new());
        session.state.sync_mirrors();
        session.present_workspaces().unwrap();
        assert_eq!(pixel(session, 1, 56, 40), [61, 61, 61, 255]);
        submit(session);
        // A second render may already have started when dispatch offers
        // the first confirmed frame to the sink.
        assert_eq!(pixel(session, 1, 56, 40), [61, 61, 61, 255]);
        session.state.discard_scene(0);
        assert!(mirror(session, 1).is_none());

        submit(session);
        session.state.invalidate_mirrors();
        assert!(session.state.confirm_scene(0, None));
        assert!(mirror(session, 1).is_none());
        session.present_workspaces().unwrap();
        assert_eq!(pixel(session, 1, 56, 40), [61, 61, 61, 255]);

        session.state.shortcut(Action::Overview, None);
        session.present_workspaces().unwrap();
        assert_eq!(
            session.workspace_status(0).unwrap().mode,
            WorkspaceMode::Overview
        );
        assert!(mirror(session, 1).is_none());
        session.state.cancel_navigation();
        session.present_workspaces().unwrap();
        assert_eq!(pixel(session, 1, 56, 40), [61, 61, 61, 255]);
        assert!(session.state.request_lock());
        assert!(mirror(session, 1).is_none());
    });
}
