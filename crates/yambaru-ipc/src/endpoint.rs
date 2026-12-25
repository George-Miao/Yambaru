use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::{env, fs, io};

use compio::net::{UnixListener, UnixStream};
use rustix::fs::{Mode, fchmod};
use rustix::net::sockopt::socket_peercred;
use rustix::net::{self, AddressFamily, SocketAddrUnix, SocketFlags, SocketType, UCred};
use rustix::process::geteuid;

/// Resolve the per-session override, or the default socket in XDG_RUNTIME_DIR.
pub fn socket_path() -> io::Result<PathBuf> {
    let path =
        match env::var_os("YAMBARU_SOCKET") {
            Some(path) => PathBuf::from(path),
            None => PathBuf::from(env::var_os("XDG_RUNTIME_DIR").ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "XDG_RUNTIME_DIR not set")
            })?)
            .join("yambaru.sock"),
        };
    absolute(&path)?;
    Ok(path)
}

fn absolute(path: &Path) -> io::Result<()> {
    if !path.is_absolute() || path.file_name().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected an absolute IPC socket path",
        ));
    }
    Ok(())
}

pub(crate) fn peer(stream: &UnixStream) -> io::Result<UCred> {
    let cred = socket_peercred(stream)?;
    if cred.uid != geteuid() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "foreign IPC peer",
        ));
    }
    Ok(cred)
}

#[derive(Debug)]
pub(crate) struct Endpoint {
    // Check ownership while the bound socket still pins its inode.
    _lease: Lease,
    pub listener: UnixListener,
}

impl Endpoint {
    pub fn bind(path: &Path) -> io::Result<Self> {
        absolute(path)?;
        let parent = path.parent().expect("an absolute file path has a parent");
        let dir = fs::symlink_metadata(parent)?;
        if !dir.is_dir() || dir.uid() != geteuid().as_raw() || dir.mode() & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "IPC socket requires a private directory owned by the session user",
            ));
        }
        // Linux derives the pathname mode from the socket inode at bind.
        // Set it before publication without a process-wide umask change or
        // a later pathname chmod that could follow a replacement symlink.
        let socket = net::socket_with(
            AddressFamily::UNIX,
            SocketType::STREAM,
            SocketFlags::CLOEXEC,
            None,
        )?;
        fchmod(&socket, Mode::RUSR | Mode::WUSR)?;
        net::bind(&socket, &SocketAddrUnix::new(path)?)?;
        let node = fs::symlink_metadata(path)?;
        if !node.file_type().is_socket() {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "IPC socket was replaced",
            ));
        }
        let lease = Lease {
            path: path.to_owned(),
            dev: node.dev(),
            ino: node.ino(),
        };
        // bind(2) also applies the process umask to the directory entry.
        // Refuse to advertise an inaccessible endpoint. The lease removes
        // just this inode on the failure path.
        if node.mode() & 0o777 != 0o600 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "IPC socket requires mode 0600; check the session umask",
            ));
        }
        net::listen(&socket, 64)?;
        let listener = UnixListener::from_std(socket.into())?;
        Ok(Self {
            _lease: lease,
            listener,
        })
    }
}

#[derive(Debug)]
struct Lease {
    path: PathBuf,
    dev: u64,
    ino: u64,
}

impl Drop for Lease {
    fn drop(&mut self) {
        if let Ok(node) = fs::symlink_metadata(&self.path)
            && node.file_type().is_socket()
            && node.dev() == self.dev
            && node.ino() == self.ino
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}
