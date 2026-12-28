use std::io;
use std::sync::Mutex;
use std::time::Instant;

use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, delegate_noop};
use wayland_protocols::xdg::activation::v1::client::{xdg_activation_token_v1, xdg_activation_v1};

use super::{ClientEvent, SYNC_TIMEOUT, Window, XdgClient};

impl XdgClient {
    /// Ask on this root's behalf. Keep the private token out of the public
    /// event log, but return all other events dispatched while waiting for it.
    pub fn activation_token(
        &mut self,
        serial: Option<u32>,
    ) -> io::Result<(String, &[ClientEvent])> {
        let seat = self
            .seat()
            .ok_or_else(|| io::Error::other("missing wl_seat"))?;
        let token = self
            .activation()?
            .get_activation_token(&self.queue.handle(), Mutex::new(None));
        if let Some(serial) = serial {
            token.set_serial(serial, seat);
        }
        token.set_surface(&self.surface);
        token.commit();
        let reply = token.data::<Mutex<Option<String>>>().unwrap();
        self.window.events.clear();
        self.window
            .dispatch(&mut self.queue, Instant::now() + SYNC_TIMEOUT, |_| {
                reply.lock().unwrap().is_some()
            })?;
        token.destroy();
        self.queue.flush().map_err(io::Error::other)?;
        Ok((reply.lock().unwrap().take().unwrap(), &self.window.events))
    }

    /// Request activation of this connection's own toplevel using a token
    /// obtained by a potentially different client.
    pub fn activate(&self, token: String) -> io::Result<()> {
        self.activation()?.activate(token, &self.surface);
        self.queue.flush().map_err(io::Error::other)
    }

    fn activation(&self) -> io::Result<&xdg_activation_v1::XdgActivationV1> {
        self.window
            .activation
            .as_ref()
            .ok_or_else(|| io::Error::other("missing xdg_activation_v1"))
    }
}

delegate_noop!(Window: xdg_activation_v1::XdgActivationV1);

impl Dispatch<xdg_activation_token_v1::XdgActivationTokenV1, Mutex<Option<String>>> for Window {
    fn event(
        _: &mut Self,
        _: &xdg_activation_token_v1::XdgActivationTokenV1,
        event: xdg_activation_token_v1::Event,
        reply: &Mutex<Option<String>>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_activation_token_v1::Event::Done { token } = event {
            assert!(
                reply.lock().unwrap().replace(token).is_none(),
                "duplicate activation reply"
            );
        }
    }
}
