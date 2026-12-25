use std::{
    fs::{self, Permissions},
    io::ErrorKind,
    os::unix::{
        fs::{MetadataExt, PermissionsExt, symlink},
        net::UnixListener,
    },
};

use compio::runtime::Runtime;
use yambaru_ipc::Server;

#[test]
fn binding_never_claims_an_existing_or_replaced_name() {
    Runtime::new().unwrap().block_on(async {
        let dir = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir()
            .unwrap();
        let path = dir.path().join("session");
        fs::write(&path, "reserved").unwrap();
        assert_eq!(
            Server::bind_at(&path).unwrap_err().kind(),
            ErrorKind::AddrInUse
        );
        assert_eq!(fs::read(&path).unwrap(), b"reserved");
        fs::remove_file(&path).unwrap();

        let owned = Server::bind_at(&path).unwrap();
        let original = fs::metadata(&path).unwrap();
        assert_eq!(original.mode() & 0o777, 0o600);
        assert_eq!(
            Server::bind_at(&path).unwrap_err().kind(),
            ErrorKind::AddrInUse
        );
        assert_eq!(fs::metadata(&path).unwrap().ino(), original.ino());
        fs::remove_file(&path).unwrap();
        let replacement = UnixListener::bind(&path).unwrap();
        let inode = fs::metadata(&path).unwrap().ino();
        drop(owned);
        assert_eq!(fs::metadata(&path).unwrap().ino(), inode);
        drop(replacement);
        assert_eq!(
            Server::bind_at(&path).unwrap_err().kind(),
            ErrorKind::AddrInUse
        );
        assert_eq!(fs::metadata(&path).unwrap().ino(), inode);
    });
}

#[test]
fn binding_requires_private_absolute_directory_and_leaves_symlinks_alone() {
    Runtime::new().unwrap().block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session");
        assert_eq!(
            Server::bind_at("relative.sock").unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
        fs::set_permissions(dir.path(), Permissions::from_mode(0o750)).unwrap();
        assert_eq!(
            Server::bind_at(&path).unwrap_err().kind(),
            ErrorKind::PermissionDenied
        );
        assert!(!path.exists());
        fs::set_permissions(dir.path(), Permissions::from_mode(0o700)).unwrap();
        let other = dir.path().join("other");
        let server = Server::bind_at(&path).unwrap();
        fs::rename(&path, &other).unwrap();
        symlink(&other, &path).unwrap();
        drop(server);
        assert_eq!(fs::read_link(path).unwrap(), other);
    });
}
