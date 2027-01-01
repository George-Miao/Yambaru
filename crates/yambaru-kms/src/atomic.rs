use std::io;
use std::os::fd::{AsRawFd, BorrowedFd};

use drm::control::{AtomicCommitFlags as Flags, Device, ResourceHandle, framebuffer, property};
use drm_ffi::drm_mode_atomic as Atomic;
use rustix::ioctl::{Opcode, Updater, ioctl, opcode};

use crate::SignalFailure;
use crate::card::Card;

/// drm-rs zeros user_data on atomic commits. Preserve a caller-owned cookie
/// for both complete signal transactions and ordinary one-plane flips.
pub(super) struct Arrays<'a> {
    objects: &'a [u32],
    counts: &'a [u32],
    properties: &'a [u32],
    values: &'a [u64],
}

impl Arrays<'_> {
    #[cfg(test)]
    pub fn assert_layout(
        &self,
        objects: &[u32],
        counts: &[u32],
        properties: &[u32],
        values: &[u64],
    ) {
        assert_eq!(self.objects, objects);
        assert_eq!(self.counts, counts);
        assert_eq!(self.properties, properties);
        assert_eq!(self.values, values);
    }

    pub fn submit(&self, card: &Card, flags: Flags, cookie: u64) -> io::Result<()> {
        const ATOMIC: Opcode = opcode::read_write::<Atomic>(b'd', 0xbc);
        let mut request = Atomic {
            flags: flags.bits(),
            count_objs: self.objects.len() as u32,
            objs_ptr: self.objects.as_ptr() as u64,
            count_props_ptr: self.counts.as_ptr() as u64,
            props_ptr: self.properties.as_ptr() as u64,
            prop_values_ptr: self.values.as_ptr() as u64,
            user_data: cookie,
            ..Default::default()
        };
        // SAFETY: DRM_IOCTL_MODE_ATOMIC takes drm_mode_atomic by reference.
        // The private constructors produce one count per object and one
        // property/value pair per count unit. All arrays live through the
        // ioctl; only the integer cookie, not a pointer, survives the copy.
        unsafe { ioctl(card, Updater::<ATOMIC, _>::new(&mut request))? };
        Ok(())
    }
}

const FLIP: Flags = Flags::NONBLOCK.union(Flags::PAGE_FLIP_EVENT);

#[derive(Clone, Copy)]
pub(super) struct Image<'a> {
    pub fb: framebuffer::Handle,
    pub fence: Option<(property::Handle, BorrowedFd<'a>)>,
}

impl Image<'_> {
    pub fn ready(fb: framebuffer::Handle) -> Self {
        Self { fb, fence: None }
    }
}

pub(super) fn flip(
    plane: u32,
    fb: property::Handle,
    image: Image<'_>,
    vrr: Option<(u32, property::Handle, bool)>,
    cookie: u64,
    mut submit: impl FnMut(&Arrays<'_>, Flags, u64) -> io::Result<()>,
) -> Result<(), (SignalFailure, io::Error)> {
    let value = u64::from(u32::from(image.fb));
    let count = 1 + u32::from(image.fence.is_some());
    let (fence, fd) = image
        .fence
        .map(|(id, fd)| (u32::from(id), fd.as_raw_fd() as u64))
        .unwrap_or_default();
    if let Some((crtc, property, enabled)) = vrr {
        let arrays = Arrays {
            objects: &[crtc, plane],
            counts: &[1, count],
            properties: &[property.into(), fb.into(), fence][..1 + count as usize],
            values: &[enabled.into(), value, fd][..1 + count as usize],
        };
        return checked(Some(cookie), |flags, key| submit(&arrays, flags, key));
    }
    let arrays = Arrays {
        objects: &[plane],
        counts: &[count],
        properties: &[fb.into(), fence][..count as usize],
        values: &[value, fd][..count as usize],
    };
    submit(&arrays, FLIP, cookie).map_err(|e| (SignalFailure::Commit, e))
}

/// One contiguous group per object. The property layout is immutable after
/// discovery; framebuffer, metadata and connector values change together.
#[derive(Default)]
pub(super) struct Request {
    objects: Vec<u32>,
    counts: Vec<u32>,
    properties: Vec<u32>,
    values: Vec<u64>,
}

impl Request {
    pub fn add(&mut self, object: u32, property: property::Handle, value: u64) -> usize {
        if self.objects.last() != Some(&object) {
            debug_assert!(!self.objects.contains(&object));
            self.objects.push(object);
            self.counts.push(0);
        }
        *self.counts.last_mut().unwrap() += 1;
        self.properties.push(property.into());
        self.values.push(value);
        self.values.len() - 1
    }

    pub fn set(&mut self, index: usize, value: u64) {
        self.values[index] = value;
    }

    pub fn value(&self, index: usize) -> u64 {
        self.values[index]
    }

    // Retire inherited overlays only on the initial modeset. Their planes
    // may be in use by other outputs on a later transition.
    pub fn keep_primary(&mut self) {
        self.objects.truncate(3);
        self.counts.truncate(3);
        let len = self.counts.iter().sum::<u32>() as usize;
        self.properties.truncate(len);
        self.values.truncate(len);
    }

    pub fn commit(
        &self,
        cookie: Option<u64>,
        mut submit: impl FnMut(&Arrays<'_>, Flags, u64) -> io::Result<()>,
    ) -> Result<(), (SignalFailure, io::Error)> {
        let arrays = Arrays {
            objects: &self.objects,
            counts: &self.counts,
            properties: &self.properties,
            values: &self.values,
        };
        checked(cookie, |flags, cookie| submit(&arrays, flags, cookie))
    }

    // keep_primary leaves the primary plane last. IN_FENCE_FD is a write-only
    // input for this commit, not a property to verify or carry into a retry.
    pub fn present(
        &mut self,
        image: Image<'_>,
        cookie: u64,
        submit: impl FnMut(&Arrays<'_>, Flags, u64) -> io::Result<()>,
    ) -> Result<(), (SignalFailure, io::Error)> {
        let Some((property, fd)) = image.fence else {
            return self.commit(Some(cookie), submit);
        };
        let plane = *self.objects.last().expect("primary plane");
        self.add(plane, property, fd.as_raw_fd() as u64);
        let result = self.commit(Some(cookie), submit);
        *self.counts.last_mut().unwrap() -= 1;
        self.properties.pop();
        self.values.pop();
        result
    }

    pub fn contains<H: ResourceHandle>(&self, object: H) -> bool {
        self.objects.contains(&object.into())
    }

    pub fn verify<H: ResourceHandle>(&self, card: &Card, object: H) -> io::Result<()> {
        let actual = card.get_properties(object)?;
        let (properties, values) = actual.as_props_and_values();
        self.compare(object.into(), properties, values)
    }

    pub fn compare(
        &self,
        id: u32,
        properties: &[property::Handle],
        values: &[u64],
    ) -> io::Result<()> {
        self.compare_except(id, properties, values, None)
    }

    pub fn compare_except(
        &self,
        id: u32,
        properties: &[property::Handle],
        values: &[u64],
        separate: Option<property::Handle>,
    ) -> io::Result<()> {
        let index = self.objects.iter().position(|&item| item == id).unwrap();
        let start = self.counts[..index].iter().sum::<u32>() as usize;
        for i in start..start + self.counts[index] as usize {
            if separate.map(u32::from) == Some(self.properties[i]) {
                continue;
            }
            if !properties.iter().zip(values).any(|(&prop, &value)| {
                u32::from(prop) == self.properties[i] && value == self.values[i]
            }) {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        Ok(())
    }
}

fn checked(
    cookie: Option<u64>,
    mut submit: impl FnMut(Flags, u64) -> io::Result<()>,
) -> Result<(), (SignalFailure, io::Error)> {
    submit(Flags::TEST_ONLY | Flags::ALLOW_MODESET, 0).map_err(|e| (SignalFailure::Test, e))?;
    let flags = if cookie.is_some() {
        FLIP
    } else {
        Flags::empty()
    };
    submit(Flags::ALLOW_MODESET | flags, cookie.unwrap_or(0))
        .map_err(|e| (SignalFailure::Commit, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readback_pairs_each_object_with_its_own_properties_in_any_order() {
        let prop = |n| drm::control::from_u32::<property::Handle>(n).unwrap();
        let mut request = Request::default();
        request.add(11, prop(1), 12);
        request.add(11, prop(2), 9);
        request.add(11, prop(3), 41);
        request.add(12, prop(4), 1);
        request.add(13, prop(1), 12);
        request.add(13, prop(5), 30);
        request.add(14, prop(1), 0);
        request.add(14, prop(5), 0);
        request.keep_primary();
        assert_eq!(request.objects, [11, 12, 13]);
        assert_eq!(request.counts, [3, 1, 2]);
        assert_eq!(request.values, [12, 9, 41, 1, 12, 30]);
        request
            .compare(11, &[prop(3), prop(1), prop(2)], &[41, 12, 9])
            .unwrap();
        assert!(request.compare(11, &[prop(1), prop(2)], &[12, 9]).is_err());
        assert!(
            request
                .compare(11, &[prop(1), prop(2), prop(3)], &[12, 9, 0])
                .is_err()
        );
        assert!(request.compare(13, &[prop(1), prop(5)], &[12, 29]).is_err());
    }

    #[test]
    fn a_failed_test_never_reaches_hardware_and_commit_failure_keeps_its_errno() {
        for (failed_at, stage) in [(1, SignalFailure::Test), (2, SignalFailure::Commit)] {
            let mut attempts = Vec::new();
            let cookie = 1_u64 << 42;
            let (failure, error) = checked(Some(cookie), |flags, key| {
                attempts.push((flags, key));
                if attempts.len() == failed_at {
                    return Err(io::Error::from_raw_os_error(28));
                }
                Ok(())
            })
            .unwrap_err();
            assert_eq!((failure, error.raw_os_error()), (stage, Some(28)));
            assert_eq!(attempts.len(), failed_at);
            assert_eq!(attempts[0], (Flags::TEST_ONLY | Flags::ALLOW_MODESET, 0));
            if failed_at == 2 {
                assert_eq!(attempts[1], (Flags::ALLOW_MODESET | FLIP, cookie));
            }
        }
    }
}
