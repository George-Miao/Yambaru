use std::io;
use std::path::Path;

use wayland_client::{Connection, Dispatch, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::xdg::decoration::zv1::client::zxdg_decoration_manager_v1::ZxdgDecorationManagerV1;
use wayland_protocols::xdg::decoration::zv1::client::zxdg_toplevel_decoration_v1::{
    self, Mode, ZxdgToplevelDecorationV1,
};

use super::{Window, XdgClient};

#[derive(Debug, Default)]
pub(super) struct Decoration {
    pub(super) manager: Option<ZxdgDecorationManagerV1>,
    pub(super) role: Option<ZxdgToplevelDecorationV1>,
    pending: Option<WEnum<Mode>>,
    configured: Option<(u32, WEnum<Mode>)>,
}

impl Decoration {
    pub(super) fn configure(&mut self, serial: u32) {
        if let Some(mode) = self.pending.take() {
            self.configured = Some((serial, mode));
        }
    }
}

impl XdgClient {
    /// Request a decoration preference before the initial surface commit.
    pub fn connect_decorated(socket: &Path, title: &str, mode: Mode) -> io::Result<Self> {
        let mut client = Self::create(socket, title)?;
        client.decorate()?.set_mode(mode);
        client.initial_commit()
    }

    /// Queue a v1 decoration request without flushing or committing the
    /// surface.
    pub fn decorate(&mut self) -> io::Result<&ZxdgToplevelDecorationV1> {
        let decoration = &mut self.window.decoration;
        assert!(decoration.role.is_none());
        let manager = decoration
            .manager
            .as_ref()
            .ok_or_else(|| io::Error::other("missing zxdg_decoration_manager_v1"))?;
        let role = manager.get_toplevel_decoration(&self.toplevel, &self.queue.handle(), ());
        Ok(decoration.role.insert(role))
    }

    pub fn destroy_decoration(&mut self) {
        let decoration = &mut self.window.decoration;
        if let Some(role) = decoration.role.take() {
            role.destroy();
            decoration.pending = None;
            decoration.configured = None;
        }
    }

    /// Queue the request so a client can commit the previous state in the same
    /// batch.
    pub fn unset_decoration_mode(&self) -> io::Result<()> {
        let role = self
            .window
            .decoration
            .role
            .as_ref()
            .ok_or_else(|| io::Error::other("missing decoration role"))?;
        role.unset_mode();
        Ok(())
    }

    /// Last decoration event paired with the surface configure that closed it.
    pub fn decoration_configure(&self) -> Option<(u32, WEnum<Mode>)> {
        self.window.decoration.configured
    }
}

delegate_noop!(Window: ZxdgDecorationManagerV1);

impl Dispatch<ZxdgToplevelDecorationV1, ()> for Window {
    fn event(
        window: &mut Self,
        role: &ZxdgToplevelDecorationV1,
        event: zxdg_toplevel_decoration_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if window.decoration.role.as_ref() == Some(role)
            && let zxdg_toplevel_decoration_v1::Event::Configure { mode } = event
        {
            window.decoration.pending = Some(mode);
        }
    }
}
