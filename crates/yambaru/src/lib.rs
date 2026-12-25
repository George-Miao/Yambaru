//! One local Compio runtime owns each compositor session.

mod driver;
mod session;

pub use driver::{Driver, next};
pub use session::run;
pub use yambaru_wayland::Target as Backend;

#[cfg(feature = "test-input")]
pub use session::run_test;
#[cfg(feature = "test-input")]
pub use yambaru_wayland::TestInput;
