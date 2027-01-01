use std::ffi::OsStr;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::str::FromStr;
use std::{fmt, io};

use rustix::fs::{
    CWD, Dev, FileType, Mode, OFlags, ResolveFlags, Stat, fstat, major, makedev, minor, open,
    openat2,
};

use crate::card::{render_name, sysfs_device, timeline};

const PREFIX: &str = "/dev/dri/renderD";
const DRM_MAJOR: u32 = 226;

/// A canonical Linux DRM render path. Parsing does not require the GPU to be
/// present.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RenderNode(u32);

impl FromStr for RenderNode {
    type Err = io::Error;

    fn from_str(path: &str) -> io::Result<Self> {
        path.strip_prefix(PREFIX)
            .filter(|n| !n.starts_with('0') && n.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|n| n.parse::<u32>().ok())
            // Linux shares the extended minor pool (192+) with primary nodes.
            // An O_PATH pin survives dev_t reuse and cannot make opening one safe.
            .filter(|n| (128..=191).contains(n))
            .map(Self)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "expected /dev/dri/renderD followed by a decimal minor from 128 to 191",
                )
            })
    }
}

impl fmt::Display for RenderNode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{PREFIX}{}", self.0)
    }
}

impl RenderNode {
    /// Open an unprivileged render file without acquiring a seat or DRM master.
    pub fn open(self) -> io::Result<RenderFile> {
        let path = PathBuf::from(self.to_string());
        let pin = pin(&path)?;
        let stat = fstat(&pin)?;
        let dev = makedev(DRM_MAJOR, self.0);
        let identity = Identity::new(&path, dev, &stat, sysfs_device(dev)?)?;

        // Reopen only the inspected inode. Opening the pathname for I/O even
        // once before checking its type could acquire master on a primary.
        let fd = open(
            format!("/proc/self/fd/{}", pin.as_raw_fd()),
            OFlags::RDWR | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let file = RenderFile {
            fd: Rc::new(fd),
            path,
            identity,
        };
        file.verify()?;
        Ok(file)
    }
}

fn pin(path: &Path) -> io::Result<OwnedFd> {
    Ok(openat2(
        CWD,
        path,
        OFlags::PATH | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    )?)
}

#[derive(Debug)]
struct Identity {
    dev: Dev,
    fs: Dev,
    inode: u64,
    sysfs: PathBuf,
}

impl Identity {
    fn new(path: &Path, dev: Dev, stat: &Stat, sysfs: PathBuf) -> io::Result<Self> {
        let identity = Self {
            dev,
            fs: stat.st_dev,
            inode: stat.st_ino,
            sysfs,
        };
        if !identity.matches(stat)
            || !identity.sysfs.starts_with("/sys/devices")
            || identity.sysfs.parent().and_then(Path::file_name) != Some(OsStr::new("drm"))
            || !render_name(path, &identity.sysfs, dev)
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(identity)
    }

    fn matches(&self, stat: &Stat) -> bool {
        FileType::from_raw_mode(stat.st_mode) == FileType::CharacterDevice
            && stat.st_nlink == 1
            && stat.st_rdev == self.dev
            && stat.st_dev == self.fs
            && stat.st_ino == self.inode
    }

    fn verify(&self, fd: &Stat, path: &Stat, sysfs: &Path) -> io::Result<()> {
        if !self.matches(fd) || !self.matches(path) || self.sysfs != sysfs {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(())
    }
}

/// An opened render node held across Vulkan device enumeration.
#[derive(Debug)]
pub struct RenderFile {
    fd: Rc<OwnedFd>,
    path: PathBuf,
    identity: Identity,
}

impl AsFd for RenderFile {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

impl RenderFile {
    /// The verified DRM major and minor for matching the Vulkan render device.
    pub fn device(&self) -> (u32, u32) {
        (major(self.identity.dev), minor(self.identity.dev))
    }

    /// Reject removal, renaming or replacement while enumerating Vulkan
    /// devices.
    pub fn verify(&self) -> io::Result<()> {
        self.identity.verify(
            &fstat(self)?,
            &fstat(pin(&self.path)?)?,
            &sysfs_device(self.identity.dev)?,
        )
    }

    /// Share the verified owner with explicit sync when timelines are
    /// supported.
    pub fn timeline(&self) -> io::Result<Option<Rc<OwnedFd>>> {
        let supported = timeline(self).unwrap_or(false);
        self.verify()?;
        Ok(supported.then(|| self.fd.clone()))
    }
}

#[cfg(test)]
mod tests {
    use rustix::fs::{MemfdFlags, memfd_create};

    use super::*;

    #[test]
    fn only_reserved_render_minors_can_be_opened() {
        for n in [128, 129, 191] {
            let path = format!("/dev/dri/renderD{n}");
            let node: RenderNode = path.parse().unwrap();
            assert_eq!(node, RenderNode(n));
            assert_eq!(node.to_string(), path);
        }
        for path in [
            "/dev/dri/card128",
            "renderD128",
            "/dev/dri/./renderD128",
            "/dev/dri//renderD128",
            "/dev/dri/renderD",
            "/dev/dri/renderD127",
            "/dev/dri/renderD192",
            "/dev/dri/renderD1048575",
            "/dev/dri/renderD0128",
            "/dev/dri/renderD+128",
            "/dev/dri/renderD128 ",
            "/dev/dri/renderD128/",
            "/dev/dri/renderD1048576",
            "/dev/dri/renderD4294967424",
        ] {
            assert!(path.parse::<RenderNode>().is_err(), "{path}");
        }
    }

    #[test]
    fn pin_does_not_follow_a_symlink() {
        let fd = memfd_create(c"render", MemfdFlags::CLOEXEC).unwrap();
        let alias = format!("/proc/self/fd/{}", fd.as_raw_fd());
        let error = pin(Path::new(&alias)).unwrap_err();
        assert_eq!(
            rustix::io::Errno::from_io_error(&error),
            Some(rustix::io::Errno::LOOP)
        );
    }

    const PATH: &str = "/dev/dri/renderD137";
    const SYSFS: &str = "/sys/devices/gpu/drm/renderD137";

    fn render_stat() -> Stat {
        let mut stat = fstat(memfd_create(c"render", MemfdFlags::CLOEXEC).unwrap()).unwrap();
        stat.st_mode = FileType::CharacterDevice.as_raw_mode();
        stat.st_nlink = 1;
        stat.st_rdev = makedev(226, 137);
        stat
    }

    fn identity(stat: &Stat, sysfs: &str) -> io::Result<Identity> {
        Identity::new(Path::new(PATH), makedev(226, 137), stat, sysfs.into())
    }

    #[test]
    fn a_render_filename_cannot_admit_another_device() {
        let mut stat = render_stat();
        for wrong in [
            "/sys/devices/gpu/drm/card137",
            "/sys/devices/gpu/drm/renderD138",
            "/sys/devices/gpu/other/renderD137",
        ] {
            assert!(identity(&stat, wrong).is_err());
        }
        for dev in [makedev(227, 137), makedev(226, 138)] {
            stat.st_rdev = dev;
            assert!(identity(&stat, SYSFS).is_err());
        }
        stat.st_rdev = makedev(226, 137);
        stat.st_mode = FileType::RegularFile.as_raw_mode();
        assert!(identity(&stat, SYSFS).is_err());
    }

    #[test]
    fn revalidation_rejects_reuse_of_a_minor_or_path() {
        let fd = render_stat();
        let identity = identity(&fd, SYSFS).unwrap();
        let sysfs = Path::new(SYSFS);
        identity.verify(&fd, &fd, sysfs).unwrap();
        let other = Path::new("/sys/devices/other/drm/renderD137");
        assert!(identity.verify(&fd, &fd, other).is_err());
        let mut changed = render_stat();
        changed.st_dev = fd.st_dev;
        changed.st_ino = fd.st_ino ^ 1;
        assert!(identity.verify(&fd, &changed, sysfs).is_err());
        changed.st_ino = fd.st_ino;
        changed.st_dev ^= 1;
        assert!(identity.verify(&changed, &fd, sysfs).is_err());
        changed.st_dev = fd.st_dev;
        changed.st_nlink = 0;
        assert!(identity.verify(&changed, &fd, sysfs).is_err());
    }
}
