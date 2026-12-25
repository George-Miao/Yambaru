//! WLCS 1.8 integration for the headless Wayland session.

mod server;
mod session;

use wlcs::ffi_display_server_api::WlcsServerIntegration;
use wlcs::ffi_wrappers::wlcs_server;

// SAFETY: This cdylib is the sole provider of the WLCS entry point. The binding
// constructs the C ABI callbacks and owns the server and device allocations.
#[unsafe(no_mangle)]
static wlcs_server_integration: WlcsServerIntegration = wlcs_server::<server::Server>();
