//! Keep this test alone in its own process: umask affects the whole process.

use std::fs::Permissions;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;

use compio::runtime::Runtime;
use rustix::fs::Mode;
use rustix::process::umask;
use yambaru_ipc::Server;

#[test]
fn masked_owner_write_aborts_startup_and_releases_the_name() {
    Runtime::new().unwrap().block_on(async {
        let dir = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let path = dir.path().join("session");
        let previous = umask(Mode::from_bits_retain(0o277));
        let result = Server::bind_at(&path);
        umask(previous);
        assert_eq!(result.unwrap_err().kind(), ErrorKind::PermissionDenied);
        assert!(!path.exists());
        let server = Server::bind_at(&path).unwrap();
        let peer = std::os::unix::net::UnixStream::connect(&path).unwrap();
        assert_eq!(
            peer.peer_addr().unwrap().as_pathname(),
            Some(path.as_path())
        );
        drop(server);
    });
}
