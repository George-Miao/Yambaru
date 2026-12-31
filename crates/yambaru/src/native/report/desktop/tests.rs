use std::env;
use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use compio::time::sleep_until;
use yambaru_core::Subscription;
use yambaru_ipc::Server;

use super::*;

#[test]
fn shared_label_budget_counts_multibyte_tags_and_subscriptions_together() {
    let mut labels = Labels { count: 2, bytes: 8 };
    labels.name("DP-1").unwrap();
    assert_eq!(
        labels.changed(["α"].into_iter(), Some(&["α".into()])),
        Some(false)
    );
    assert_eq!(
        labels.changed(["β"].into_iter(), Some(&["α".into()])),
        Some(true)
    );
    assert_eq!(labels.changed(["x"].into_iter(), None), None);

    let mut labels = Labels { count: 2, bytes: 3 };
    assert_eq!(labels.changed(["α", "β"].into_iter(), None), None);
    let mut labels = Labels {
        count: 1,
        bytes: 10,
    };
    assert_eq!(labels.changed(["a", "b"].into_iter(), None), None);
}

#[test]
#[ignore = "requires an isolated headless workspace session"]
fn published_inventory() {
    // Keep the real Wayland listener out of the test runner's environment.
    if env::var_os("YAMBARU_PUBLISH_TEST").is_none() {
        let dir = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let status = Command::new(env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "native::report::desktop::tests::published_inventory",
                "--nocapture",
            ])
            .env("YAMBARU_PUBLISH_TEST", "1")
            .env("XDG_RUNTIME_DIR", dir.path())
            .env_remove("YAMBARU_SOCKET")
            .status()
            .unwrap();
        assert!(status.success());
        assert!(dir.path().join("complete").exists());
        return;
    }
    yambaru::Driver::Polling.runtime().unwrap().block_on(async {
        let server = Server::bind().unwrap();
        let handle = server.handle();
        let mut session = Session::bind_workspaces("desk", || {}).unwrap();
        session.dispatch().unwrap();
        update(&handle, Some(&session));
        let first = handle.desktop().unwrap();
        assert_eq!(first.outputs.len(), 2);
        let output = session.workspace_output(1).unwrap();
        let workspace = session
            .workspace_scene()
            .unwrap()
            .desktop()
            .active(output)
            .unwrap();
        let i = first
            .outputs
            .iter()
            .position(|o| o.key == output_key(output))
            .unwrap();
        let shown = first.outputs[i].displayed.unwrap();
        assert_eq!(shown.workspace, workspace_key(workspace));
        assert_eq!(
            Inventory::new(&session).unwrap().changed(Some(&first)),
            Some(false)
        );

        // A requested layout change and a saved subscription are policy,
        // not fresh evidence of what has reached the second head.
        session.workspace_layout(workspace, Mode::Master).unwrap();
        session
            .workspace_subscribe(workspace, "editor", Subscription::Saved)
            .unwrap();
        update(&handle, Some(&session));
        let pending = handle.desktop().unwrap();
        let space = &pending.outputs[i].workspaces[0];
        assert_eq!(space.layout, Layout::MasterStack);
        assert_eq!(space.subscriptions, ["editor"]);
        assert_eq!(pending.outputs[i].displayed, Some(shown));
        assert_ne!(space.layout, shown.layout);

        // Changing only the policy layout must publish a new inventory
        // without promoting the pending view.
        session.workspace_layout(workspace, Mode::Monocle).unwrap();
        update(&handle, Some(&session));
        let pending = handle.desktop().unwrap();
        assert_eq!(pending.outputs[i].workspaces[0].layout, Layout::Monocle);
        assert_eq!(pending.outputs[i].displayed, Some(shown));

        session.workspace_layout(workspace, Mode::Deck).unwrap();
        update(&handle, Some(&session));
        let pending = handle.desktop().unwrap();
        assert_eq!(pending.outputs[i].workspaces[0].layout, Layout::Deck);
        assert_eq!(pending.outputs[i].displayed, Some(shown));

        session.workspace_layout(workspace, Mode::Split).unwrap();
        update(&handle, Some(&session));
        let pending = handle.desktop().unwrap();
        assert_eq!(pending.outputs[i].workspaces[0].layout, Layout::Split);
        assert_eq!(pending.outputs[i].displayed, Some(shown));

        let long = "x".repeat(desktop::MAX_NAME + 1);
        session
            .workspace_subscribe(workspace, &long, Subscription::Temporary)
            .unwrap();
        update(&handle, Some(&session));
        assert!(handle.desktop().is_none(), "stale state survived overflow");
        session.workspace_unsubscribe(workspace, &long).unwrap();
        update(&handle, Some(&session));
        assert_eq!(handle.desktop().as_deref(), Some(pending.as_ref()));
        update(&handle, None);
        assert_eq!(handle.desktop().as_deref(), Some(&State::default()));
        update(&handle, Some(&session));
        assert_eq!(handle.desktop().as_deref(), Some(pending.as_ref()));

        // A second dispatch in the same refresh interval need not paint.
        sleep_until(session.deadline().expect("pending layout frame")).await;
        session.dispatch().unwrap();
        update(&handle, Some(&session));
        let accepted = handle.desktop().unwrap();
        assert_eq!(
            accepted.outputs[i].displayed,
            Some(View {
                layout: Layout::Split,
                ..shown
            })
        );
    });
    let runtime = std::path::PathBuf::from(env::var_os("XDG_RUNTIME_DIR").unwrap());
    std::fs::write(runtime.join("complete"), []).unwrap();
}
