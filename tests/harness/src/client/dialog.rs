use std::collections::BTreeMap;
use std::io;

use wayland_client::protocol::wl_surface;
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols::xdg::dialog::v1::client::{xdg_dialog_v1, xdg_wm_dialog_v1};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel};

use super::{Buffer, Surface, Window, XdgClient};

#[derive(Debug, Default)]
pub(super) struct Dialogs {
    pub(super) manager: Option<xdg_wm_dialog_v1::XdgWmDialogV1>,
    windows: BTreeMap<u64, Dialog>,
}

#[derive(Debug)]
struct Dialog {
    surface: wl_surface::WlSurface,
    xdg: xdg_surface::XdgSurface,
    role: xdg_toplevel::XdgToplevel,
    hint: xdg_dialog_v1::XdgDialogV1,
    pending: Option<Buffer>,
}

impl Dialogs {
    pub(super) fn destroy(&mut self) {
        while let Some((_, dialog)) = self.windows.pop_last() {
            dialog.hint.destroy();
            dialog.role.destroy();
            dialog.xdg.destroy();
            dialog.surface.destroy();
        }
    }
}

impl XdgClient {
    /// The first buffer ID also identifies this dialog's surface in seat
    /// events. A `None` parent attaches it to the original root.
    pub fn show_dialog(
        &mut self,
        parent: Option<u64>,
        modal: bool,
        size: (i32, i32),
        color: [u8; 3],
    ) -> io::Result<u64> {
        let manager = self
            .window
            .dialogs
            .manager
            .clone()
            .ok_or_else(|| io::Error::other("missing xdg_wm_dialog_v1"))?;
        let parent = match parent {
            Some(id) => self.dialog(id)?.role.clone(),
            None => self.toplevel.clone(),
        };
        // An unattached buffer cannot receive wl_buffer.release.
        let buffer = self.solid(size.0, size.1, color)?;
        let id = buffer.id;
        let qh = self.queue.handle();
        let surface = self.compositor.create_surface(&qh, Surface::Dialog(id));
        let xdg = self.wm.get_xdg_surface(&surface, &qh, id);
        let role = xdg.get_toplevel(&qh, id);
        role.set_parent(Some(&parent));
        let hint = manager.get_xdg_dialog(&role, &qh, ());
        if modal {
            hint.set_modal();
        }
        surface.commit();
        self.window.dialogs.windows.insert(
            id,
            Dialog {
                surface,
                xdg,
                role,
                hint,
                pending: Some(buffer),
            },
        );
        self.queue.flush().map_err(io::Error::other)?;
        Ok(id)
    }

    /// Borrow a secondary role to set its own app ID or change its parent.
    pub fn dialog_toplevel(&self, id: u64) -> io::Result<&xdg_toplevel::XdgToplevel> {
        Ok(&self.dialog(id)?.role)
    }

    pub fn set_modal(&self, id: u64) -> io::Result<()> {
        self.dialog(id)?.hint.set_modal();
        self.queue.flush().map_err(io::Error::other)
    }

    pub fn unset_modal(&self, id: u64) -> io::Result<()> {
        self.dialog(id)?.hint.unset_modal();
        self.queue.flush().map_err(io::Error::other)
    }

    /// Keep the XDG role live so removing the parent from the scene is
    /// distinguishable from destroying the connection or the entire family.
    pub fn unmap_dialog(&self, id: u64) -> io::Result<()> {
        let surface = &self.dialog(id)?.surface;
        surface.attach(None, 0, 0);
        surface.commit();
        self.queue.flush().map_err(io::Error::other)
    }

    fn dialog(&self, id: u64) -> io::Result<&Dialog> {
        self.window
            .dialogs
            .windows
            .get(&id)
            .ok_or_else(|| io::Error::other("unknown dialog"))
    }
}

delegate_noop!(Window: xdg_wm_dialog_v1::XdgWmDialogV1);
delegate_noop!(Window: xdg_dialog_v1::XdgDialogV1);

impl Dispatch<xdg_toplevel::XdgToplevel, u64> for Window {
    fn event(
        _: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        id: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        assert!(
            !matches!(event, xdg_toplevel::Event::Close),
            "unexpected close of dialog {id}"
        );
    }
}

impl Dispatch<xdg_surface::XdgSurface, u64> for Window {
    fn event(
        window: &mut Self,
        xdg: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        id: &u64,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event
            && let Some(dialog) = window.dialogs.windows.get_mut(id)
        {
            xdg.ack_configure(serial);
            if let Some(buffer) = dialog.pending.take() {
                buffer.commit(&dialog.surface, qh);
            }
        }
    }
}
