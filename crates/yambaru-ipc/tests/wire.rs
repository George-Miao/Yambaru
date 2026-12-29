use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use compio::driver::{DriverType, ProactorBuilder};
use compio::io::{AsyncReadExt, AsyncWriteExt};
use compio::net::UnixStream;
use compio::runtime::Runtime;
use compio::time::timeout;
use futures_channel::oneshot;
use futures_util::future::join;
use serde_json::Value;
use yambaru_ipc::Server;

fn frame(body: &[u8]) -> Vec<u8> {
    let mut frame = (body.len() as u32).to_be_bytes().to_vec();
    frame.extend_from_slice(body);
    frame
}

async fn reply(stream: &mut UnixStream) -> Value {
    let len = stream.read_u32().await.unwrap();
    assert!((1..=1 << 20).contains(&len));
    let (_, bytes) = stream
        .read_exact(Vec::with_capacity(len as usize))
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn malformed(path: &Path, body: Vec<u8>) {
    let mut stream = UnixStream::connect(path).await.unwrap();
    stream.write_all(body).await.unwrap();
    let err = stream.read_u8().await.unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::UnexpectedEof);
}

#[test]
fn fragmented_and_invalid_frames_do_not_stall_other_connections_or_mutate_state() {
    let mut proactor = ProactorBuilder::new();
    proactor.driver_type(DriverType::Poll);
    let runtime = Runtime::builder().with_proactor(proactor).build().unwrap();
    runtime.block_on(async {
        let dir = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let path = dir.path().join("ipc");
        let server = Server::bind_at(&path).unwrap();
        let handle = server.handle();
        let (stop, shutdown) = oneshot::channel();
        let run = server.run(async { shutdown.await.unwrap() });
        let check = async {
            let mut split = UnixStream::connect(&path).await.unwrap();
            let valid = frame(br#"{"version":1,"command":"test-action","id":17}"#);
            split.write_all(valid[..2].to_vec()).await.unwrap();
            // These invalid lengths must be rejected without waiting for a
            // body.
            for length in [0_u32, (1 << 20) + 1, u32::MAX] {
                malformed(&path, length.to_be_bytes().to_vec()).await;
            }
            split.write_all(valid[2..9].to_vec()).await.unwrap();
            for body in [
                b"{".as_slice(),
                br#"{"version":1,"id":1,"command":"test-action","principal":"binding"}"#,
                br#"{"version":1,"id":1,"command":"pick-color","x":0,"y":0}"#,
                br#"{"version":1,"id":1,"command":"pick-color","rgb":[1,2,3]}"#,
                br#"{"version":1,"id":1,"command":"test-action","id":2}"#,
                br#"{"version":1,"id":1,"command":"test-action"} {}"#,
            ] {
                malformed(&path, frame(body)).await;
            }
            let mut aborted = UnixStream::connect(&path).await.unwrap();
            aborted.write_all(valid[..10].to_vec()).await.unwrap();
            drop(aborted);
            let mut control = UnixStream::connect(&path).await.unwrap();
            let mut requests = frame(br#"{"version":2,"id":5,"command":"test-action"}"#);
            requests.extend(frame(
                br#"{"command":"next-action","new-field":[1,2],"id":19,"version":2}"#,
            ));
            let stale = serde_json::json!({
                "version": 1, "id": 6, "command": "test-action", "epoch": !handle.snapshot().epoch,
            });
            requests.extend(frame(stale.to_string().as_bytes()));
            requests.extend(frame(br#"{"version":1,"id":7,"command":"snapshot"}"#));
            control.write_all(requests).await.unwrap();
            assert_eq!(reply(&mut control).await["error"], "unsupported-version");
            let unknown = reply(&mut control).await;
            assert_eq!(unknown["id"], 19);
            assert_eq!(unknown["error"], "unsupported-version");
            assert_eq!(reply(&mut control).await["error"], "stale-epoch");
            assert_eq!(reply(&mut control).await["revision"], 0);

            split.write_all(valid[9..].to_vec()).await.unwrap();
            let applied = reply(&mut split).await;
            assert_eq!(applied["type"], "applied");
            assert_eq!(applied["id"], 17);
            assert_eq!(applied["counter"], 1);
            assert_eq!(applied["source"]["pid"], std::process::id());
            let mut exact = br#"{"version":1,"id":8,"command":"snapshot"}"#.to_vec();
            exact.resize(1 << 20, b' ');
            control.write_all(frame(&exact)).await.unwrap();
            assert_eq!(reply(&mut control).await["revision"], 1);
            stop.send(()).unwrap();
        };
        let (result, ()) = timeout(Duration::from_secs(3), join(run, check))
            .await
            .unwrap();
        result.unwrap();
        let stats = handle.stats();
        assert_eq!((stats.admitted, stats.settled, stats.active), (4, 4, 0));
    });
}
