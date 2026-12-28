use std::io;

use wayland_client::protocol::{wl_subcompositor, wl_subsurface, wl_surface};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols::xdg::shell::client::{xdg_popup, xdg_positioner, xdg_surface};

use super::{Buffer, ClientEvent, Surface, Window, XdgClient};

#[derive(Debug)]
struct Child {
    role: wl_subsurface::WlSubsurface,
    surface: wl_surface::WlSurface,
}

#[derive(Debug, Default)]
pub(super) struct Children {
    pub(super) subcompositor: Option<wl_subcompositor::WlSubcompositor>,
    siblings: Option<[Child; 2]>,
    popup: Option<Popup>,
}

#[derive(Debug)]
struct Popup {
    role: xdg_popup::XdgPopup,
    xdg: xdg_surface::XdgSurface,
    surface: wl_surface::WlSurface,
    pending: Option<Buffer>,
}

impl Children {
    pub(super) fn destroy(&mut self) {
        self.dismiss();
        if let Some(siblings) = self.siblings.take() {
            for child in siblings {
                child.role.destroy();
                child.surface.destroy();
            }
        }
    }

    fn dismiss(&mut self) {
        if let Some(popup) = self.popup.take() {
            popup.role.destroy();
            popup.xdg.destroy();
            popup.surface.destroy();
        }
    }
}

impl XdgClient {
    /// Queue two overlapping synchronized children (B below A) and an
    /// independent popup. Only the siblings must wait for the next parent
    /// commit.
    pub fn show_children(&mut self) -> io::Result<(u64, u64, u64)> {
        self.children(None)
    }

    /// Use a real input serial to make the new popup modal before its initial
    /// commit. Its synchronized siblings still wait for a parent commit.
    pub fn show_grabbed_children(&mut self, serial: u32) -> io::Result<(u64, u64, u64)> {
        self.children(Some(serial))
    }

    fn children(&mut self, grab: Option<u32>) -> io::Result<(u64, u64, u64)> {
        if self.buffer_id == 0 || self.window.children.siblings.is_some() {
            return Err(io::Error::other(
                "expected a mapped parent without children",
            ));
        }
        let grab = match grab {
            Some(serial) => {
                let seat = self
                    .window
                    .seat
                    .proxy
                    .clone()
                    .ok_or_else(|| io::Error::other("missing wl_seat"))?;
                Some((seat, serial))
            }
            None => None,
        };
        let first = self.buffer(50, 50)?;
        let second = self.buffer(50, 50)?;
        let popup = self.buffer(32, 24)?;
        let ids = (first.id, second.id, popup.id);
        let qh = self.queue.handle();
        let children = &mut self.window.children;
        let Some(subcompositor) = &children.subcompositor else {
            return Err(io::Error::other("missing wl_subcompositor"));
        };
        let child = |kind, buffer: Buffer| {
            let surface = self.compositor.create_surface(&qh, kind);
            let role = subcompositor.get_subsurface(&surface, &self.surface, &qh, ());
            buffer.commit(&surface, &qh);
            Child { role, surface }
        };
        let a = child(Surface::ChildA, first);
        let b = child(Surface::ChildB, second);
        b.role.place_below(&a.surface);
        children.siblings = Some([a, b]);

        let surface = self.compositor.create_surface(&qh, Surface::Popup);
        let xdg = self.wm.get_xdg_surface(&surface, &qh, PopupRole);
        let positioner = self.wm.create_positioner(&qh, ());
        positioner.set_size(popup.width, popup.height);
        positioner.set_anchor_rect(80, 80, 2, 2);
        let role = xdg.get_popup(Some(&self.xdg), &positioner, &qh, ());
        positioner.destroy();
        if let Some((seat, serial)) = grab {
            role.grab(&seat, serial);
        }
        surface.commit();
        children.popup = Some(Popup {
            role,
            xdg,
            surface,
            pending: Some(popup),
        });
        self.queue.flush().map_err(io::Error::other)?;
        Ok(ids)
    }

    /// Apply a sibling restack with the parent commit.
    pub fn raise_child(&self, surface: Surface) -> io::Result<()> {
        let Some([a, b]) = &self.window.children.siblings else {
            return Err(io::Error::other("children not mapped"));
        };
        match surface {
            Surface::ChildA => a.role.place_above(&b.surface),
            Surface::ChildB => b.role.place_above(&a.surface),
            _ => return Err(io::ErrorKind::InvalidInput.into()),
        }
        self.surface.commit();
        self.queue.flush().map_err(io::Error::other)
    }

    pub fn dismiss_popup(&mut self) -> io::Result<()> {
        self.window.children.dismiss();
        self.queue.flush().map_err(io::Error::other)
    }
}

struct PopupRole;

delegate_noop!(Window: wl_subsurface::WlSubsurface);
delegate_noop!(Window: xdg_positioner::XdgPositioner);

impl Dispatch<xdg_surface::XdgSurface, PopupRole> for Window {
    fn event(
        window: &mut Self,
        xdg: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &PopupRole,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event
            && let Some(popup) = &mut window.children.popup
        {
            xdg.ack_configure(serial);
            if let Some(buffer) = popup.pending.take() {
                buffer.commit(&popup.surface, qh);
            }
        }
    }
}

impl Dispatch<xdg_popup::XdgPopup, ()> for Window {
    fn event(
        window: &mut Self,
        _: &xdg_popup::XdgPopup,
        event: xdg_popup::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_popup::Event::Configure {
            x,
            y,
            width,
            height,
        } = event
        {
            window.events.push(ClientEvent::PopupConfigured {
                x,
                y,
                width,
                height,
            });
        }
    }
}
