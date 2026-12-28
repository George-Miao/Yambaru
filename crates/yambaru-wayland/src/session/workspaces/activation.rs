//! Only the opt-in workspace seat advertises xdg-activation. Smithay stores
//! issued tokens; at most one of them can carry this seat's current press.

use std::time::{Duration, Instant};

use smithay::delegate_xdg_activation;
use smithay::utils::Serial;
use smithay::wayland::xdg_activation::{
    XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
};
use wayland_server::backend::ObjectId;
use wayland_server::protocol::wl_surface::WlSurface;
use wayland_server::{DisplayHandle, Resource};
use yambaru_core::control::{Control, Lifetime};

use super::super::shell::top;
use super::State;

#[cfg(test)]
mod tests;

const MAX_AGE: Duration = Duration::from_secs(5);
const MAX_TOKENS: usize = 32;
const PER_CLIENT: usize = 4;

pub(super) struct Activation {
    protocol: XdgActivationState,
    authority: Option<Authority>,
}

// Loss of focus demotes a grant to attention. Losing its connection, mapped
// source or original placement instead retires the claim altogether.
struct Issuers<'a> {
    display: &'a DisplayHandle,
    control: &'a Control,
}

impl Issuers<'_> {
    fn live(&self, data: &XdgActivationTokenData) -> bool {
        let Some(id) = &data.client_id else {
            return false;
        };
        if let Some(source) = &data.surface {
            if !source.is_alive() {
                return false;
            }
        } else if self
            .display
            .backend_handle()
            .get_client_data(id.clone())
            .is_err()
        {
            // set_surface is optional. Such claims can only request attention.
            return false;
        }
        data.user_data
            .get::<Lifetime>()
            .is_none_or(|owner| self.control.lifetime(owner.target()).as_ref() == Some(owner))
    }
}

struct Authority {
    source: ObjectId,
    owner: Lifetime,
    press: Press,
}

struct Press {
    serial: Serial,
    delivered: Instant,
    issued: Option<XdgActivationToken>,
}

impl Press {
    fn issue(&mut self, token: XdgActivationToken, serial: Serial, now: Instant) -> bool {
        if self.issued.is_some() || self.serial != serial || now - self.delivered >= MAX_AGE {
            return false;
        }
        self.issued = Some(token);
        true
    }

    fn permits(&self, token: &XdgActivationToken, now: Instant) -> bool {
        self.issued.as_ref() == Some(token) && now - self.delivered < MAX_AGE
    }
}

impl Activation {
    pub(super) fn new(display: &DisplayHandle) -> Self {
        Self {
            protocol: XdgActivationState::new::<State>(display),
            authority: None,
        }
    }

    // Committing a null buffer can end a map without destroying wl_surface.
    // Forget the press too, even if this same object immediately remaps.
    pub(super) fn revoke(&mut self, source: &WlSurface) {
        if self
            .authority
            .as_ref()
            .is_some_and(|auth| auth.source == source.id())
        {
            self.authority = None;
        }
        self.protocol
            .retain_tokens(|_, data| data.surface.as_ref() != Some(source));
    }

    // Denied claims are still useful for attention. Never let them displace
    // an authorized transfer, or prevent a later genuine press being used.
    fn admit(
        &mut self,
        data: &XdgActivationTokenData,
        authorized: bool,
        issuers: &Issuers<'_>,
    ) -> bool {
        let mut total = 0;
        let mut issuer = 0;
        self.protocol.retain_tokens(|_, pending| {
            if data.timestamp - pending.timestamp >= MAX_AGE || !issuers.live(pending) {
                return false;
            }
            total += 1;
            issuer += usize::from(pending.client_id == data.client_id);
            true
        });
        if issuer < PER_CLIENT && total < MAX_TOKENS {
            return true;
        }
        if !authorized {
            return false;
        }
        // Only a new press can reach this point, so every older token is
        // attention-only. Reclaim one slot from the saturated budget.
        let oldest = self
            .protocol
            .tokens()
            .filter(|(_, entry)| issuer < PER_CLIENT || entry.client_id == data.client_id)
            .min_by_key(|(_, entry)| entry.timestamp)
            .expect("full activation budget")
            .0
            .clone();
        self.protocol.remove_token(&oldest)
    }

    fn consume(&mut self, token: &XdgActivationToken, issued: Instant, now: Instant) -> bool {
        self.protocol.remove_token(token) && now - issued < MAX_AGE
    }
}

impl State {
    pub(in crate::session) fn activation_press(&mut self, source: &WlSurface, serial: Serial) {
        let authority = self.activation_source(source).map(|owner| Authority {
            source: source.id(),
            owner,
            press: Press {
                serial,
                delivered: Instant::now(),
                issued: None,
            },
        });
        if let Some(lab) = &mut self.workspaces {
            lab.activation.authority = authority;
        }
    }

    pub(in crate::session) fn invalidate_activation(&mut self) {
        if let Some(lab) = &mut self.workspaces {
            lab.activation.authority = None;
        }
    }

    fn activation(&mut self) -> &mut Activation {
        &mut self
            .workspaces
            .as_mut()
            .expect("workspace global")
            .activation
    }

    fn issuing_press(&mut self, data: &XdgActivationTokenData) -> Option<(&mut Press, Serial)> {
        let (serial, seat) = data.serial.as_ref()?;
        let source = data.surface.as_ref()?;
        if self.locked()
            || self.layer_focused()
            || !self.keyboard_active
            || self.keyboard.current_focus().as_ref() != Some(source)
            || !seat.is_alive()
            || !self.seat.owns(seat)
            || !seat.id().same_client_as(&source.id())
        {
            return None;
        }
        let owner = self.activation_source(source)?;
        let authority = self.activation().authority.as_mut()?;
        (authority.source == source.id() && authority.owner == owner)
            .then_some((&mut authority.press, *serial))
    }
}

impl XdgActivationHandler for State {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.activation().protocol
    }

    fn token_created(&mut self, token: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        if let Some(source) = &data.surface {
            if source.client().as_ref().map(|c| c.id()) != data.client_id {
                return false;
            }
            let Some(window) = self
                .space
                .elements()
                .find(|w| top(w).wl_surface() == source)
            else {
                return false;
            };
            let lab = self.workspaces.as_ref().unwrap();
            let control = lab.scene.control();
            if let Some(owner) = lab
                .family(window)
                .and_then(|id| control.owner(id))
                .and_then(|target| control.lifetime(target))
            {
                data.user_data.insert_if_missing(|| owner);
            }
        }
        let authorized = self
            .issuing_press(&data)
            .is_some_and(|(press, serial)| press.issue(token, serial, data.timestamp));
        let lab = self.workspaces.as_mut().unwrap();
        let issuers = Issuers {
            display: &self.display,
            control: lab.scene.control(),
        };
        lab.activation.admit(&data, authorized, &issuers)
    }

    fn request_activation(
        &mut self,
        token: XdgActivationToken,
        data: XdgActivationTokenData,
        surface: WlSurface,
    ) {
        // Consume before any denial, focus change or grab check. The target
        // may belong to another client; it is the issuer that must still own
        // the confirmed keyboard placement.
        let now = Instant::now();
        let lab = self.workspaces.as_mut().unwrap();
        let issuers = Issuers {
            display: &self.display,
            control: lab.scene.control(),
        };
        if !lab.activation.consume(&token, data.timestamp, now)
            || !issuers.live(&data)
            || self.locked()
            || self.layer_focused()
        {
            return;
        }
        let authorized = self
            .issuing_press(&data)
            .is_some_and(|(press, _)| press.permits(&token, now));
        if authorized {
            self.invalidate_activation();
        }
        self.activation_request(&surface, authorized);
    }
}

delegate_xdg_activation!(State);
