use std::collections::VecDeque;
use std::time::{Duration, Instant};

use smithay::wayland::output::{
    OutputManagerState, OutputUserData, WlOutputData, XdgOutputUserData,
};
use wayland_protocols::xdg::xdg_output::zv1::server::zxdg_output_manager_v1::{
    self as manager, ZxdgOutputManagerV1,
};
use wayland_protocols::xdg::xdg_output::zv1::server::zxdg_output_v1::{self, ZxdgOutputV1};
use wayland_server::backend::GlobalId;
use wayland_server::protocol::wl_output::WlOutput;
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, delegate_dispatch, delegate_global_dispatch,
};

use super::State;

#[cfg(test)]
mod tests;

// wl_registry has no acknowledgement of global_remove. Follow wayland-server's
// two-stage removal guidance, bounding even a storm of connector replacements.
const GRACE: Duration = Duration::from_secs(5);
const LIMIT: usize = 256;

#[derive(Default)]
pub(in crate::session) struct Retired(VecDeque<(Instant, GlobalId)>);

impl Retired {
    pub(in crate::session) fn withdraw(
        &mut self,
        display: &DisplayHandle,
        global: GlobalId,
        now: Instant,
    ) {
        display.disable_global::<State>(global.clone());
        if self.0.len() == LIMIT {
            display.remove_global::<State>(self.0.pop_front().unwrap().1);
        }
        self.0.push_back((now + GRACE, global));
    }

    pub(in crate::session) fn deadline(&self) -> Option<Instant> {
        self.0.front().map(|(due, _)| *due)
    }

    pub(in crate::session) fn expire(&mut self, display: &DisplayHandle, now: Instant) {
        while self.deadline().is_some_and(|due| due <= now) {
            display.remove_global::<State>(self.0.pop_front().unwrap().1);
        }
    }

    pub(in crate::session) fn clear(&mut self, display: &DisplayHandle) {
        for (_, global) in self.0.drain(..) {
            display.remove_global::<State>(global);
        }
    }
}

// A client can keep a bound wl_output past the global's lifetime. Smithay
// 0.7 assumes its weak Output upgrades when creating an xdg-output. Check
// current instance ownership first, including during the late-bind window;
// even an identically named replacement is a different resource owner.
impl Dispatch<ZxdgOutputManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        manager: &ZxdgOutputManagerV1,
        request: manager::Request,
        data: &(),
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            manager::Request::GetXdgOutput { id, output }
                if !state.heads.iter().any(|head| head.output.owns(&output)) =>
            {
                init.init(id, ());
            }
            request => {
                OutputManagerState::request(state, client, manager, request, data, display, init)
            }
        }
    }
}

// A retired xdg-output has no geometry or subscriptions. Its sole request
// is destroy, whose resource lifetime is handled by wayland-server.
impl Dispatch<ZxdgOutputV1, ()> for State {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &ZxdgOutputV1,
        _: zxdg_output_v1::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

delegate_global_dispatch!(State: [WlOutput: WlOutputData] => OutputManagerState);
delegate_global_dispatch!(State: [ZxdgOutputManagerV1: ()] => OutputManagerState);
delegate_dispatch!(State: [WlOutput: OutputUserData] => OutputManagerState);
delegate_dispatch!(State: [ZxdgOutputV1: XdgOutputUserData] => OutputManagerState);
