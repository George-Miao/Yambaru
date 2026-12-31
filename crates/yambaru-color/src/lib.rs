//! Full-range RGB into premultiplied, linear D65 BT.2020 (one unit = 100
//! cd/m²). Surface descriptions and destination policy are independent: only
//! sRGB inputs scale with the destination's diffuse white.

mod calibration;
mod source;
pub mod style;
mod target;
mod temperature;

pub use calibration::{Calibration, InvalidProfile};
pub use source::{Alpha, Color, Encoding, Intent};
pub use target::{InvalidTarget, Kind, Target};
pub use temperature::Temperature;

/// Binding-free WGSL for use alongside the compositor's entry points.
///
/// - `color_decode(pixel, selector, white)` takes normalized RGBA,
///   [`Color::selector`] and [`Target::white`] in cd/m² as `f32`. Multiply the
///   whole result by opacity and blend with ONE and ONE_MINUS_SRC_ALPHA in the
///   working image.
/// - `color_pq(rgb)` encodes nonnegative absolute working RGB without mapping.
/// - `color_resolve(rgb, kind, peak, pixel, seed, gains)` resolves the working
///   image over black. Pass [`Target::kind`] as `u32`, [`Target::peak`],
///   `vec2u` coordinates, a stable `u32` seed and [`Target::gains`] as `vec3f`.
///   Write directly to an opaque UNORM attachment, not sRGB.
pub const WGSL: &str = include_str!("color.wgsl");
