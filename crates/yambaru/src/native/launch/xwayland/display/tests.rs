use std::fs::{self, Permissions};
use std::io::ErrorKind;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::net::UnixStream;

use rustix::fs::fcntl_getfl;
use rustix::io::{FdFlags, fcntl_getfd};
use tempfile::tempdir;

use super::*;

// The filesystem and abstract addresses both contain the unique temporary
// root. Never consult session variables or the system's socket directory.
fn setup(base: &Path) -> io::Result<(PathBuf, PathBuf)> {
    fs::set_permissions(base, Permissions::from_mode(0o700))?;
    let tmp = base.join("tmp");
    let runtime = base.join("run");
    for (path, mode) in [
        (&tmp, 0o1777),
        (&tmp.join(".X11-unix"), 0o1777),
        (&runtime, 0o700),
    ] {
        fs::create_dir(path)?;
        fs::set_permissions(path, Permissions::from_mode(mode))?;
    }
    Ok((tmp, runtime))
}

fn open(tmp: &Path, runtime: &Path) -> io::Result<Display> {
    reserve(tmp, runtime, geteuid().as_raw(), b"fixture")
}

pub(in super::super) fn fixture(base: &Path) -> io::Result<Display> {
    let (tmp, runtime) = setup(base)?;
    open(&tmp, &runtime)
}

#[test]
fn private_local_record_and_endpoints_expire_even_with_a_client_environment() {
    let root = tempdir().unwrap();
    let (tmp, runtime) = setup(root.path()).unwrap();
    let display = open(&tmp, &runtime).unwrap();
    let path = tmp.join(".X11-unix/X0");
    let lock = tmp.join(".X0-lock");
    assert!(fs::read_to_string(&lock).unwrap() == format!("{:>10}\n", process::id()));
    let public = path.symlink_metadata().unwrap();
    assert_eq!(public.mode() & 0o777, 0o600);
    let [abstract_socket, filesystem] = display.listeners();
    assert!(
        abstract_socket.local_addr().unwrap().as_abstract_name()
            == Some(path.as_os_str().as_bytes())
    );
    let bound = filesystem.local_addr().unwrap();
    let node = bound.as_pathname().unwrap().symlink_metadata().unwrap();
    assert_eq!((public.dev(), public.ino()), (node.dev(), node.ino()));
    for (listener, address) in [
        (filesystem, SocketAddr::from_pathname(&path).unwrap()),
        (abstract_socket, abstract_socket.local_addr().unwrap()),
    ] {
        assert!(fcntl_getfd(listener).unwrap().contains(FdFlags::CLOEXEC));
        assert!(!fcntl_getfl(listener).unwrap().contains(OFlags::NONBLOCK));
        let _client = UnixStream::connect_addr(&address).unwrap();
        let _peer = listener.accept().unwrap();
    }

    let metadata = display.authority().symlink_metadata().unwrap();
    assert!(metadata.is_file());
    assert_eq!(metadata.mode() & 0o777, 0o600);
    assert!(display.authority().parent() == Some(runtime.as_path()));
    let record = fs::read(display.authority()).unwrap();
    let header = b"\x01\x00\x00\x07fixture\x00\x010\x00\x12MIT-MAGIC-COOKIE-1\x00\x10";
    assert!(record.starts_with(header) && record.len() == header.len() + 16);

    let clients = display.clients();
    let mut command = Command::new("unused");
    for key in ["DISPLAY", "XAUTHORITY", "XAUTHLOCALHOSTNAME", "XLOCAL"] {
        command.env(key, "stale");
    }
    command.env("WAYLAND_DISPLAY", "native");
    clients.apply(&mut command);
    for (key, value) in [
        ("DISPLAY", Some(display.name().as_ref())),
        ("XAUTHORITY", Some(display.authority().as_os_str())),
        ("XAUTHLOCALHOSTNAME", None),
        ("XLOCAL", None),
        ("WAYLAND_DISPLAY", Some("native".as_ref())),
    ] {
        assert!(
            command
                .get_envs()
                .any(|(name, setting)| name == key && setting == value)
        );
    }
    let old = display.authority().to_owned();
    drop(display);
    for node in [&path, &lock, &old] {
        assert_eq!(
            node.symlink_metadata().unwrap_err().kind(),
            ErrorKind::NotFound
        );
    }
    let replacement = open(&tmp, &runtime).unwrap();
    assert!(replacement.name() == ":0" && replacement.authority() != old);
    assert!(fs::read(replacement.authority()).unwrap() != record);
    drop(clients);
}

#[test]
fn collisions_skip_stale_and_live_names_without_touching_them() {
    let root = tempdir().unwrap();
    let (tmp, runtime) = setup(root.path()).unwrap();
    let sockets = tmp.join(".X11-unix");
    fs::write(tmp.join(".X0-lock"), "stale").unwrap();
    symlink(".X0-lock", tmp.join(".X1-lock")).unwrap();
    let _other = UnixListener::bind(sockets.join("X2")).unwrap();
    let address =
        SocketAddr::from_abstract_name(sockets.join("X3").as_os_str().as_bytes()).unwrap();
    let _abstract = UnixListener::bind_addr(&address).unwrap();
    symlink("../.X0-lock", sockets.join("X4")).unwrap();
    drop(UnixListener::bind(sockets.join("X5")).unwrap());
    let first = open(&tmp, &runtime).unwrap();
    let second = open(&tmp, &runtime).unwrap();
    assert!(first.name() == ":6" && second.name() == ":7");
    drop((first, second));
    assert!(fs::read(tmp.join(".X0-lock")).unwrap() == b"stale");
    assert!(tmp.join(".X1-lock").is_symlink());
    assert!(
        sockets.join("X2").exists()
            && sockets.join("X4").is_symlink()
            && sockets.join("X5").exists()
    );
    assert_eq!(tmp.read_dir().unwrap().count(), 3);
    for i in 2..DISPLAYS {
        File::create_new(tmp.join(format!(".X{i}-lock"))).unwrap();
    }
    assert!(matches!(open(&tmp, &runtime), Err(e) if e.kind() == ErrorKind::AddrInUse));
}

#[test]
fn replacing_the_directory_before_bind_leaves_neither_socket_behind() {
    let root = tempdir().unwrap();
    let (tmp, runtime) = setup(root.path()).unwrap();
    let base = tmp.join(".X11-unix");
    let held = directory(&base, geteuid().as_raw(), 0o1777).unwrap();
    let moved = tmp.join("original");
    fs::rename(&base, &moved).unwrap();
    fs::create_dir(&base).unwrap();
    fs::set_permissions(&base, Permissions::from_mode(0o1777)).unwrap();
    let sentinel = base.join("other");
    fs::write(&sentinel, "preserve").unwrap();

    assert!(listen(&base, &held, 0).is_err());
    for (label, dir) in [("replacement", &base), ("original", &moved)] {
        assert!(
            matches!(dir.join("X0").symlink_metadata(), Err(e) if e.kind() == ErrorKind::NotFound),
            "failed bind left a socket in the {label} directory"
        );
    }
    assert!(fs::read(sentinel).unwrap() == b"preserve");
    assert!(runtime.read_dir().unwrap().next().is_none());
    let address = SocketAddr::from_abstract_name(base.join("X0").as_os_str().as_bytes()).unwrap();
    let _rebound = UnixListener::bind_addr(&address).unwrap();
}

#[test]
fn shutdown_preserves_replacements_and_uses_the_original_directory() {
    let root = tempdir().unwrap();
    let (tmp, runtime) = setup(root.path()).unwrap();
    let display = open(&tmp, &runtime).unwrap();
    let path = tmp.join(".X11-unix/X0");
    fs::remove_file(&path).unwrap();
    let _other = UnixListener::bind(&path).unwrap();
    let lock = tmp.join(".X0-lock");
    fs::rename(&lock, tmp.join("original")).unwrap();
    symlink("original", &lock).unwrap();
    let original = root.path().join("original");
    fs::rename(&runtime, &original).unwrap();
    fs::create_dir(&runtime).unwrap();
    let authority = display.authority().to_owned();
    fs::write(&authority, "other").unwrap();
    drop(display);
    assert!(lock.is_symlink() && path.exists());
    assert!(fs::read(&authority).unwrap() == b"other");
    assert!(original.read_dir().unwrap().next().is_none());
}

#[test]
fn refuses_missing_or_untrusted_directories_without_repairing_them() {
    let root = tempdir().unwrap();
    let (tmp, runtime) = setup(root.path()).unwrap();
    let sockets = tmp.join(".X11-unix");
    let foreign = geteuid().as_raw().wrapping_add(1);
    assert!(reserve(&tmp, &runtime, foreign, b"fixture").is_err());
    assert!(directory(&runtime, foreign, 0o700).is_err());
    assert!(open(&tmp, Path::new("relative")).is_err());
    for (path, insecure, original) in [
        (&tmp, 0o777, 0o1777),
        (&sockets, 0o777, 0o1777),
        (&runtime, 0o755, 0o700),
    ] {
        fs::set_permissions(path, Permissions::from_mode(insecure)).unwrap();
        assert!(matches!(open(&tmp, &runtime), Err(e) if e.kind() == ErrorKind::PermissionDenied));
        fs::set_permissions(path, Permissions::from_mode(original)).unwrap();
    }
    let alias = root.path().join("alias");
    symlink(root.path(), &alias).unwrap();
    assert!(open(&tmp, &alias.join("run")).is_err());
    fs::rename(&sockets, tmp.join("moved")).unwrap();
    assert!(matches!(open(&tmp, &runtime), Err(e) if e.kind() == ErrorKind::NotFound));
    symlink("moved", &sockets).unwrap();
    assert!(open(&tmp, &runtime).is_err());
    assert!(sockets.is_symlink());
    assert!(runtime.read_dir().unwrap().next().is_none());
}

#[test]
fn failed_local_record_rolls_back_both_listeners_and_files() {
    let root = tempdir().unwrap();
    let (tmp, runtime) = setup(root.path()).unwrap();
    let oversized = vec![b'x'; usize::from(u16::MAX) + 1];
    assert!(
        matches!(reserve(&tmp, &runtime, geteuid().as_raw(), &oversized), Err(e) if e.kind() == ErrorKind::InvalidInput)
    );
    assert!(runtime.read_dir().unwrap().next().is_none());
    assert!(open(&tmp, &runtime).unwrap().name() == ":0");
}
