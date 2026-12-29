//! One publication point after protocol, output, seat and lock arbitration.
//! Rendering has its own lifetime; a granted session alone is not a request.

use std::io;

use crate::session::Session;

impl Session {
    pub(in crate::session) fn dispatch_cast(&mut self) -> io::Result<()> {
        self.sync_picker();
        self.sync_screenshot();
        if let Some(gpu) = &mut self.gpu {
            gpu.dispatch_cast(&mut self.state)
        } else {
            self.state.paint_cast();
            Ok(())
        }
    }
}
