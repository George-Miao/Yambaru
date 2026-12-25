//! Session-local Vulkan rendering of untagged, premultiplied sRGB content to
//! linear BT.2020 RGBA16F. A [`Frame`] records GPU completion, not presentation.

mod device;
mod dmabuf;
mod frame;
mod image;
pub mod lease;
mod pipeline;
mod readback;
mod record;
mod scene;

pub use device::DrmNode;
pub use dmabuf::{CopyJob, Pixels};
pub use frame::{Frame, Renderer, Timings};
pub use image::Texture;
pub use scene::{Draw, Error, Format, Layout, Plan, Target, Transform};
