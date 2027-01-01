//! Session-local Vulkan composition in linear BT.2020 RGBA16F with independent
//! SDR and HDR10 resolves. A [`Frame`] records GPU completion, not
//! presentation.

mod device;
mod dmabuf;
pub mod effects;
mod frame;
mod image;
pub mod lease;
mod page;
mod passes;
mod pipeline;
mod readback;
mod record;
mod scene;
mod window;

pub use device::DrmNode;
pub use dmabuf::{ClientPlane, CopyJob, Pixels, Scanout, Transfer};
pub use frame::{Frame, History, Renderer, Timings};
pub use image::{DisplayCalibration, Texture, Upload};
pub use scene::{Draw, Error, Format, Layout, Plan, Target, Transform};
pub use window::{Damage, Window, WindowScene};
