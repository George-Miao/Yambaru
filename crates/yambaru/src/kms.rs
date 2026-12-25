use std::{
    io,
    os::fd::{AsFd, BorrowedFd},
};

use drm::{
    ClientCapability, Device, DriverCapability,
    control::{Device as ControlDevice, ResourceHandle},
};

use crate::{capability, pending};

// Even a read-only open of a primary node may acquire DRM master. Only
// inspect a descriptor the caller has already opened for this probe.
struct Card<'a>(BorrowedFd<'a>);

impl AsFd for Card<'_> {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0
    }
}

impl Device for Card<'_> {}
impl ControlDevice for Card<'_> {}

pub(super) fn inspect(fd: BorrowedFd<'_>) -> io::Result<()> {
    let card = Card(fd);
    println!("kms.driver={:?}", card.get_driver()?.name());
    // DRM_CAP_PRIME is a bitmask; an export-only device is not an importer.
    const DRM_PRIME_CAP_IMPORT: u64 = 1;
    for (query, mask, name, fallback) in [
        (
            DriverCapability::Prime,
            DRM_PRIME_CAP_IMPORT,
            "kms.prime_import",
            "copy",
        ),
        (DriverCapability::SyncObj, 1, "kms.syncobj", "implicit-sync"),
        (
            DriverCapability::TimelineSyncObj,
            1,
            "kms.timeline_syncobj",
            "binary-sync",
        ),
    ] {
        match card.get_driver_capability(query) {
            Ok(bits) => capability(name, bits & mask != 0, fallback),
            Err(error) => pending(name, error),
        }
    }
    // This flag only exposes atomic properties on our fd. Never request
    // master, force a connector probe, or submit a modeset.
    match card.set_client_capability(ClientCapability::Atomic, true) {
        Ok(()) => println!("kms.atomic=supported shim=none"),
        Err(error) if matches!(error.raw_os_error(), Some(libc::EINVAL | libc::EOPNOTSUPP)) => {
            capability("kms.atomic", false, "no-atomic-presentation");
            return Ok(());
        }
        Err(error) => return Err(error),
    }
    let resources = card.resource_handles()?;
    card.properties(
        "connector",
        resources.connectors(),
        ["Colorspace", "HDR_OUTPUT_METADATA", "max bpc"],
        "SDR",
    );
    card.properties(
        "crtc",
        resources.crtcs(),
        ["OUT_FENCE_PTR"],
        "wait-for-flip",
    );
    card.properties(
        "plane",
        &card.plane_handles()?,
        ["IN_FENCE_FD"],
        "wait-before-commit",
    );
    Ok(())
}

impl Card<'_> {
    fn properties<T: ResourceHandle + Into<u32>, const N: usize>(
        &self,
        kind: &str,
        handles: &[T],
        names: [&str; N],
        fallback: &str,
    ) {
        if handles.is_empty() {
            pending(format_args!("kms.{kind}"), "no objects");
        }
        for &handle in handles {
            let id: u32 = handle.into();
            match self.query(handle, names) {
                Ok(found) => {
                    for (name, supported) in names.into_iter().zip(found) {
                        capability(format_args!("kms.{kind}.{id}.{name}"), supported, fallback);
                    }
                }
                Err(error) => pending(format_args!("kms.{kind}.{id}"), error),
            }
        }
    }

    fn query<const N: usize>(
        &self,
        handle: impl ResourceHandle,
        names: [&str; N],
    ) -> io::Result<[bool; N]> {
        let mut found = [false; N];
        for (&id, _) in self.get_properties(handle)?.iter() {
            let property = self.get_property(id)?;
            for (i, name) in names.iter().enumerate() {
                found[i] |= property.name().to_bytes() == name.as_bytes();
            }
        }
        Ok(found)
    }
}
