#[cfg(test)]
mod tests;

use std::env;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::{SocketAddr, UnixListener};
use std::path::{Component, Path, PathBuf};
use std::process::{self, Command};
use std::sync::Arc;

use rustix::fs::{AtFlags, FileType, Mode, OFlags, fchmod, fstat, openat, statat, unlinkat};
use rustix::net::{self, AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
use rustix::process::geteuid;
use rustix::rand::{GetRandomFlags, getrandom};
use rustix::system::uname;
#[cfg(test)]
pub(super) use tests::fixture;

const DISPLAYS: u16 = 64;

// Remove the filesystem socket while its listener still pins the inode. Keep
// the lock until both listeners and the authority have been retired.
pub(super) struct Display {
    names: Arc<Names>,
    _socket: Lease,
    listeners: [UnixListener; 2],
    _authority: Record,
    _lock: Record,
}

struct Names {
    display: String,
    authority: PathBuf,
}

// A launch worker needs the two names, never a listener or a display lease.
#[derive(Clone)]
pub(in crate::native::launch) struct ClientEnv(Arc<Names>);

impl ClientEnv {
    pub(in crate::native::launch) fn apply(&self, command: &mut Command) {
        command
            .env("DISPLAY", &self.0.display)
            .env("XAUTHORITY", &self.0.authority)
            .env_remove("XAUTHLOCALHOSTNAME")
            .env_remove("XLOCAL");
    }
}

impl Display {
    pub(super) fn reserve() -> io::Result<Self> {
        let runtime = env::var("XDG_RUNTIME_DIR")
            .map_err(|_| io::Error::other("X11 requires a UTF-8 XDG_RUNTIME_DIR"))?;
        reserve(
            Path::new("/tmp"),
            Path::new(&runtime),
            0,
            uname().nodename().to_bytes(),
        )
    }

    pub(super) fn clients(&self) -> ClientEnv {
        ClientEnv(self.names.clone())
    }

    pub(super) fn name(&self) -> &str {
        &self.names.display
    }

    pub(super) fn authority(&self) -> &Path {
        &self.names.authority
    }

    pub(super) fn listeners(&self) -> &[UnixListener; 2] {
        &self.listeners
    }
}

fn reserve(tmp: &Path, runtime: &Path, system: u32, host: &[u8]) -> io::Result<Display> {
    let private = directory(runtime, geteuid().as_raw(), 0o700)?;
    let locks = directory(tmp, system, 0o1777)?;
    let base = tmp.join(".X11-unix");
    let sockets = directory(&base, system, 0o1777).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            io::Error::new(
                error.kind(),
                "X11 requires the system /tmp/.X11-unix directory",
            )
        } else {
            error
        }
    })?;
    for number in 0..DISPLAYS {
        // Even a stale lock or socket belongs to someone else. Never inspect a
        // PID, connect to an existing listener or reclaim its name.
        let mut lock = match Record::create(&locks, format!(".X{number}-lock")) {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            result => result?,
        };
        writeln!(lock.file, "{:>10}", process::id())?;
        fchmod(&lock.file, Mode::RUSR | Mode::RGRP | Mode::ROTH)?;
        // Keep the same drop order on a subsequent authority failure.
        let (listeners, socket) = match listen(&base, &sockets, number) {
            Err(error) if error.kind() == io::ErrorKind::AddrInUse => continue,
            result => result?,
        };
        let number = number.to_string();
        let authority = authority(&private, host, &number)?;
        return Ok(Display {
            names: Arc::new(Names {
                display: format!(":{number}"),
                authority: runtime.join(&authority.lease.name),
            }),
            _socket: socket,
            listeners,
            _authority: authority,
            _lock: lock,
        });
    }
    Err(io::Error::new(
        io::ErrorKind::AddrInUse,
        "no free local X11 display",
    ))
}

// The names are handed to other processes by path. Reject symlinks and
// ancestors where another user could substitute a directory along the way.
fn directory(path: &Path, owner: u32, mode: u32) -> io::Result<File> {
    let mut components = path.components();
    if components.next() != Some(Component::RootDir) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut dir = File::open("/")?;
    for component in components {
        let Component::Normal(name) = component else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        dir = File::from(openat(
            &dir,
            name,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?);
        let meta = dir.metadata()?;
        if (meta.uid() != 0 && meta.uid() != geteuid().as_raw())
            || (meta.mode() & 0o022 != 0 && meta.mode() & 0o1000 == 0)
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
    }
    let meta = dir.metadata()?;
    if meta.uid() != owner || meta.mode() & 0o7777 != mode {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unsafe X11 directory owner or mode",
        ));
    }
    Ok(dir)
}

fn listen(base: &Path, dir: &File, number: u16) -> io::Result<([UnixListener; 2], Lease)> {
    let name = format!("X{number}");
    let path = base.join(&name);
    let address = SocketAddr::from_abstract_name(path.as_os_str().as_bytes())?;
    let abstract_socket = UnixListener::bind_addr(&address)?;
    let socket = net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC,
        None,
    )?;
    // Linux applies this mode at bind time. Never chmod a public pathname
    // after publication or change the compositor's process-wide umask.
    fchmod(&socket, Mode::RUSR | Mode::WUSR)?;
    let dir = dir.try_clone()?;
    // Linux has no bindat. Publish through the same pinned directory used
    // for lookup and rollback, even if the public directory has moved.
    let target = format!("/proc/self/fd/{}/{name}", dir.as_raw_fd());
    net::bind(&socket, &SocketAddrUnix::new(target.as_str())?)?;
    let node = statat(&dir, name.as_str(), AtFlags::SYMLINK_NOFOLLOW)?;
    if FileType::from_raw_mode(node.st_mode) != FileType::Socket
        || node.st_uid != geteuid().as_raw()
    {
        return Err(io::Error::other("X11 socket was replaced"));
    }
    let lease = Lease {
        dir,
        name,
        dev: node.st_dev,
        ino: node.st_ino,
    };
    // Only advertise the canonical address if it still names our directory.
    // Any failure here now drops the lease in the original directory.
    let held = lease.dir.metadata()?;
    let public = base.symlink_metadata()?;
    if (held.dev(), held.ino()) != (public.dev(), public.ino()) {
        return Err(io::Error::other("X11 socket directory was replaced"));
    }
    if node.st_mode & 0o777 != 0o600 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "X11 socket requires mode 0600",
        ));
    }
    net::listen(&socket, 64)?;
    Ok(([abstract_socket, socket.into()], lease))
}

fn random() -> io::Result<[u8; 16]> {
    let mut bytes = [0; 16];
    if getrandom(&mut bytes[..], GetRandomFlags::empty())? != bytes.len() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(bytes)
}

fn authority(dir: &File, host: &[u8], number: &str) -> io::Result<Record> {
    if host.is_empty() {
        return Err(io::Error::other("X11 requires a local hostname"));
    }
    // The filename is visible in argv and must not derive from the cookie.
    let suffix = u128::from_be_bytes(random()?);
    let mut auth = Record::create(dir, format!(".yambaru-xauth-{suffix:032x}"))?;
    fchmod(&auth.file, Mode::RUSR | Mode::WUSR)?;
    // Xauthority: FamilyLocal followed by four counted, big-endian fields.
    auth.file.write_all(&256u16.to_be_bytes())?;
    for field in [host, number.as_bytes(), b"MIT-MAGIC-COOKIE-1", &random()?] {
        let len = u16::try_from(field.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
        auth.file.write_all(&len.to_be_bytes())?;
        auth.file.write_all(field)?;
    }
    Ok(auth)
}

struct Record {
    lease: Lease,
    file: File,
}

impl Record {
    fn create(dir: &File, name: String) -> io::Result<Self> {
        let dir = dir.try_clone()?;
        let file = File::from(openat(
            &dir,
            name.as_str(),
            OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::RUSR | Mode::WUSR,
        )?);
        let node = fstat(&file)?;
        Ok(Self {
            lease: Lease {
                dir,
                name,
                dev: node.st_dev,
                ino: node.st_ino,
            },
            file,
        })
    }
}

// Both record files and the bound socket stay open until after this check,
// so even unlink followed by inode reuse cannot transfer ownership.
struct Lease {
    dir: File,
    name: String,
    dev: u64,
    ino: u64,
}

impl Drop for Lease {
    fn drop(&mut self) {
        let name = self.name.as_str();
        if let Ok(node) = statat(&self.dir, name, AtFlags::SYMLINK_NOFOLLOW)
            && node.st_dev == self.dev
            && node.st_ino == self.ino
        {
            let _ = unlinkat(&self.dir, name, AtFlags::empty());
        }
    }
}
