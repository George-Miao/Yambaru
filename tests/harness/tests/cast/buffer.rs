use std::fs::File;
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::fs::FileExt;

use rustix::fs::{MemfdFlags, memfd_create};
use wayland_client::QueueHandle;
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_shm::{Format, WlShm};

use super::events::Events;

const GUARD: usize = 16;
const SEED: u8 = 0xa5;
pub(super) const NOTICE: [u8; 3] = [SEED; 3];

// Guard both ends of the pool and the padding after *each* row. Keep the
// independent fd even after wl_buffer destruction and peer revocation.
pub(super) struct Buffer {
    pub(super) proxy: WlBuffer,
    file: File,
    image: Image,
}

pub(super) struct Image {
    bytes: Vec<u8>,
    width: usize,
    stride: usize,
}

impl Buffer {
    pub(super) fn new(
        shm: &WlShm,
        qh: &QueueHandle<Events>,
        [width, height]: [i32; 2],
        pad: i32,
        format: Format,
    ) -> Self {
        let stride = width * 4 + pad;
        let bytes = vec![SEED; 2 * GUARD + (stride * height) as usize];
        let mut file = File::from(memfd_create("cast", MemfdFlags::CLOEXEC).unwrap());
        file.write_all(&bytes).unwrap();
        let pool = shm.create_pool(file.as_fd(), bytes.len() as i32, qh, ());
        let proxy = pool.create_buffer(GUARD as i32, width, height, stride, format, qh, ());
        pool.destroy();
        Self {
            proxy,
            file,
            image: Image {
                bytes,
                width: width as usize,
                stride: stride as usize,
            },
        }
    }

    pub(super) fn unchanged(&mut self) {
        self.file.read_exact_at(&mut self.image.bytes, 0).unwrap();
        assert!(
            self.image.bytes.iter().all(|&b| b == SEED),
            "unexpected SHM write"
        );
    }

    pub(super) fn read(mut self) -> Image {
        self.inspect();
        self.image
    }

    // Re-read the same pool across revocation without copying its contents.
    pub(super) fn inspect(&mut self) -> &Image {
        self.file.read_exact_at(&mut self.image.bytes, 0).unwrap();
        let image = &self.image;
        let clean = |bytes: &[u8]| bytes.iter().all(|&b| b == SEED);
        assert!(clean(&image.bytes[..GUARD]));
        assert!(clean(&image.bytes[image.bytes.len() - GUARD..]));
        for row in image.rows() {
            assert!(clean(&row[image.width * 4..]), "overwrote row padding");
        }
        image
    }
}

impl Image {
    fn rows(&self) -> impl Iterator<Item = &[u8]> {
        self.bytes[GUARD..self.bytes.len() - GUARD].chunks_exact(self.stride)
    }

    pub(super) fn pixel(&self, x: usize, y: usize) -> [u8; 3] {
        assert!(x < self.width);
        let row = self.rows().nth(y).unwrap();
        let word = u32::from_ne_bytes(row[x * 4..x * 4 + 4].try_into().unwrap());
        let [_, r, g, b] = word.to_be_bytes();
        [r, g, b]
    }

    pub(super) fn black(&self) {
        for row in self.rows() {
            let (pixels, _) = row[..self.width * 4].as_chunks::<4>();
            assert!(
                pixels.iter().all(|&p| p == 0xff000000_u32.to_ne_bytes()),
                "pending frame not wiped to opaque black"
            );
        }
    }

    pub(super) fn same_as(&self, other: &Self) {
        assert!(
            self.bytes == other.bytes,
            "protected content affected the stream"
        );
    }
}
