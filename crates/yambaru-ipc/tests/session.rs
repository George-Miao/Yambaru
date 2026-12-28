use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use compio::runtime::Runtime;
use compio::time::timeout;
use futures_channel::oneshot;
use futures_util::future::join;
use yambaru_ipc::{Client, Command, Failure, Outcome, Request, Server, Source};

#[test]
fn binding_and_ipc_share_revision_and_publish_the_committed_receipt() {
    let runtime = Runtime::new().unwrap();
    runtime.block_on(async {
        let dir = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let path = dir.path().join("session");
        let server = Server::bind_at(&path).unwrap();
        let handle = server.handle();
        let (stop, shutdown) = oneshot::channel();
        let run = server.run(async { shutdown.await.unwrap() });
        let check = async {
            handle.binding();
            let mut events = Client::send(&path, Request::new(7, Command::Subscribe))
                .await
                .unwrap();
            let Outcome::Snapshot(initial) = events.next().await.unwrap().unwrap().result else {
                panic!("subscription must start with a snapshot");
            };
            assert_eq!((initial.revision, initial.counter), (1, 1));
            let mut action = Request::new(10, Command::TestAction);
            action.expected_revision = Some(1);
            let mut client = Client::send(&path, action).await.unwrap();
            let Outcome::Applied(receipt) = client.next().await.unwrap().unwrap().result else {
                panic!("matching revision must commit");
            };
            handle.binding();
            let mut stale = Client::send(&path, action).await.unwrap();
            assert_eq!(
                stale.next().await.unwrap().unwrap().result,
                Outcome::Error {
                    error: Failure::StaleRevision
                }
            );
            assert_eq!(receipt.state.revision, 2);
            assert_eq!(receipt.state.counter, 2);
            assert_eq!(
                receipt.source,
                Source::Ipc {
                    pid: std::process::id(),
                    request_id: 10
                }
            );
            let first = events.next().await.unwrap().unwrap();
            assert_eq!(first.id, 7);
            assert_eq!(first.result, Outcome::Delta(receipt));
            let Outcome::Delta(last) = events.next().await.unwrap().unwrap().result else {
                panic!("binding must publish a delta");
            };
            assert_eq!(last.source, Source::Binding);
            assert_eq!((last.state.revision, last.state.counter), (3, 3));
            assert_eq!(last.state, handle.snapshot());
            stop.send(()).unwrap();
        };
        let (result, ()) = timeout(Duration::from_secs(3), join(run, check))
            .await
            .unwrap();
        result.unwrap();
        let stats = handle.stats();
        assert_eq!((stats.admitted, stats.settled, stats.active), (3, 3, 0));
        assert!(!path.exists());
    });
}
