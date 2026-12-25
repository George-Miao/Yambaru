use std::fs::Permissions;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use compio::runtime::Runtime;
use compio::time::timeout;
use futures_channel::oneshot;
use serde_json::Value;
use yambaru_ipc::Server;

#[test]
fn cli_reports_remote_results_and_flushes_live_subscription_lines() {
    let dir = tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
        .unwrap();
    let socket = dir.path().join("yambaru.sock");
    let (ready, bound) = mpsc::channel();
    let (stop, shutdown) = oneshot::channel();
    let path = socket.clone();
    let server = std::thread::spawn(move || {
        Runtime::new().unwrap().block_on(async move {
            let server = Server::bind_at(path).unwrap();
            let handle = server.handle();
            ready.send(()).unwrap();
            let run = server.run(async {
                let _ = shutdown.await;
            });
            timeout(Duration::from_secs(5), run).await.unwrap().unwrap();
            handle.stats()
        })
    });
    bound.recv().unwrap();

    let yam = |args: &[&str], success| -> Value {
        let output = Command::new(env!("CARGO_BIN_EXE_yam"))
            .args(args)
            .env_remove("YAMBARU_SOCKET")
            .env("XDG_RUNTIME_DIR", dir.path())
            .output()
            .unwrap();
        assert_eq!(output.status.success(), success, "{output:?}");
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let version = yam(&["version"], true);
    assert_eq!(version["type"], "version");
    assert_eq!(version["version"], 1);
    let mut subscriber = Command::new(env!("CARGO_BIN_EXE_yam"))
        .arg("subscribe")
        .env_remove("XDG_RUNTIME_DIR")
        .env("YAMBARU_SOCKET", &socket)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(subscriber.stdout.take().unwrap()).lines();
    let mut next = || -> Value { serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap() };
    let initial = next();
    assert_eq!(initial["type"], "snapshot");
    assert_eq!(initial["revision"], 0);
    let applied = yam(&["test-action", "--expected-revision", "0"], true);
    let event = next();
    assert_eq!(applied["type"], "applied");
    assert_eq!(event["type"], "delta");
    assert_eq!(event["counter"], 1);
    assert_eq!(event["revision"], applied["revision"]);
    assert_eq!(event["source"], applied["source"]);
    let stale = yam(&["test-action", "--expected-revision", "0"], false);
    assert_eq!(stale["error"], "stale-revision");
    let snapshot = yam(&["snapshot"], true);
    assert_eq!(snapshot["epoch"], initial["epoch"]);
    assert_eq!(snapshot["revision"], 1);
    stop.send(()).unwrap();
    let stats = server.join().unwrap();
    assert!(subscriber.wait().unwrap().success());
    assert!(lines.next().is_none());
    assert_eq!((stats.admitted, stats.settled, stats.active), (5, 5, 0));
}
