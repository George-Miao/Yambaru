//! Profile-authorized action pairs, never a feed of desktop input. The
//! launcher passes a new private packet socket for each BindShortcuts call.

use std::os::fd::OwnedFd;
use std::str;

use rustix::io::Errno;
use rustix::net::{AddressFamily, RecvFlags, SendFlags, SocketType, recv, send, sockopt};
use wayland_server::Resource;
use wayland_server::protocol::wl_surface::WlSurface;

use super::State;
use crate::session::shell::{mapped, top};
use crate::session::{Session, app, server};

// A byte indexes the broker's immutable request. The high bit marks a
// press. Only the selected indices and their actual captions go back.
const SLOTS: usize = 32;
const PRESS: u8 = 0x80;

#[derive(Default)]
pub(super) struct Global {
    epoch: u64,
    grant: Option<Grant>,
}

struct Grant {
    owner: WlSurface,
    app_id: Box<str>,
    actions: Vec<Action>,
    socket: OwnedFd,
}

struct Action {
    name: Box<str>,
    slot: u8,
    held: Option<u32>,
}

impl Session {
    /// A delayed offer cannot cross a stop, a profile reload or seat loss.
    pub fn global_shortcuts_epoch(&self) -> u64 {
        self.state.shortcut_stamp()
    }

    /// Only for descriptors delivered by the supervised shortcut backend.
    /// Closing without an answer denies this request, not the previous one.
    pub fn offer_global_shortcuts(&mut self, socket: OwnedFd) {
        if let Some(grant) = self.state.admit_shortcuts(socket) {
            self.state.keys.global.grant = Some(grant);
        }
    }

    pub fn revoke_global_shortcuts(&mut self) {
        self.state.revoke_global_shortcuts();
    }
}

impl State {
    // The low bit suspends the broker even while the login is covered.
    // Offers from this interval cannot be admitted after focus is restored.
    fn shortcut_stamp(&self) -> u64 {
        (self.keys.global.epoch << 1) | u64::from(!self.keyboard_active || self.locked())
    }

    fn admit_shortcuts(&self, socket: OwnedFd) -> Option<Grant> {
        if !self.desktop_keys_open()
            || self
                .keys
                .global
                .grant
                .as_ref()
                .is_some_and(Grant::connected)
            || sockopt::socket_domain(&socket).ok()? != AddressFamily::UNIX
            || sockopt::socket_type(&socket).ok()? != SocketType::SEQPACKET
        {
            return None;
        }
        // The broker queues one packet before passing the descriptor:
        // native-endian epoch and PID, then NUL-terminated app and action IDs.
        let mut packet = [0; 12 + 256 + SLOTS * 65];
        let (_, size) = recv(&socket, &mut packet, RecvFlags::TRUNC | RecvFlags::DONTWAIT).ok()?;
        let bytes = packet.get(..size)?;
        let (epoch, bytes) = bytes.split_first_chunk::<8>()?;
        let (pid, bytes) = bytes.split_first_chunk::<4>()?;
        let mut fields = bytes.strip_suffix(&[0])?.split(|byte| *byte == 0);
        let app_id = str::from_utf8(fields.next()?).ok()?;
        if u64::from_ne_bytes(*epoch) != self.shortcut_stamp() || !(1..=255).contains(&app_id.len())
        {
            return None;
        }
        // A desktop app ID is a selector, not proof of the caller's identity.
        // Require an ordinary, presented root from that live bus process.
        self.window_source()?;
        let window = top(self.focused()?);
        let root = window.wl_surface();
        let client = root.client()?;
        if window.parent().is_some()
            || !server::is_ordinary(&client)
            || client.get_credentials(&self.display).ok()?.pid != i32::from_ne_bytes(*pid)
            || !app::matches(root, app_id)
        {
            return None;
        }
        let mut actions: Vec<Action> = Vec::new();
        let mut reply = Vec::new();
        for (index, field) in fields.enumerate() {
            if index >= SLOTS || !(1..=64).contains(&field.len()) {
                return None;
            }
            let name = str::from_utf8(field).ok()?;
            let Some(trigger) = self.keys.policy.global_trigger(app_id, name) else {
                continue;
            };
            if trigger.len() > 512 || actions.iter().any(|a| &*a.name == name) {
                return None;
            }
            let slot = index as u8;
            reply.push(slot);
            reply.extend_from_slice(trigger.as_bytes());
            reply.push(0);
            actions.push(Action {
                name: name.into(),
                slot,
                held: None,
            });
        }
        if actions.is_empty() || !deliver(&socket, &reply) {
            return None;
        }
        Some(Grant {
            owner: root.clone(),
            app_id: app_id.into(),
            actions,
            socket,
        })
    }

    pub(in crate::session) fn revoke_global_shortcuts(&mut self) {
        self.keys.global.epoch += 1;
        // EOF makes the broker balance exactly the presses it delivered.
        self.keys.global.grant = None;
    }

    pub(in crate::session) fn retire_shortcut_owner(&mut self, root: &WlSurface) {
        if self
            .keys
            .global
            .grant
            .as_ref()
            .is_some_and(|g| g.owner == *root)
        {
            self.keys.global.grant = None;
        }
    }

    pub(in crate::session) fn shortcut_identity_changed(&mut self, root: &WlSurface) {
        if self
            .keys
            .global
            .grant
            .as_ref()
            .is_some_and(|g| g.owner == *root && !app::matches(root, &g.app_id))
        {
            self.keys.global.grant = None;
        }
    }

    pub(in crate::session) fn global_press(&mut self, app_id: &str, name: &str, code: u32) {
        let Some(grant) = &mut self.keys.global.grant else {
            return;
        };
        if &*grant.app_id != app_id {
            return;
        }
        let Some(action) = grant.actions.iter_mut().find(|a| &*a.name == name) else {
            return;
        };
        if action.held.is_some() {
            return;
        }
        if grant.owner.is_alive()
            && mapped(&grant.owner)
            && app::matches(&grant.owner, app_id)
            && deliver(&grant.socket, &[action.slot | PRESS])
        {
            action.held = Some(code);
        } else {
            self.keys.global.grant = None;
        }
    }
}

impl Global {
    // The policy accepts only the first physical owner of each code. A
    // release, cancelled source or inhibition ends exactly that owner's pair.
    pub(super) fn release(&mut self, code: Option<u32>) {
        let Some(grant) = &mut self.grant else { return };
        for action in &mut grant.actions {
            if action.held.is_some() && (code.is_none() || code == action.held) {
                if !deliver(&grant.socket, &[action.slot]) {
                    self.grant = None;
                    return;
                }
                action.held = None;
            }
        }
    }
}

impl Grant {
    fn connected(&self) -> bool {
        // After its offer the broker only reads. EOF or any unexpected
        // packet makes this socket ineligible to block a fresh admission.
        matches!(
            recv(
                &self.socket,
                &mut [0],
                RecvFlags::PEEK | RecvFlags::DONTWAIT
            ),
            Err(Errno::AGAIN)
        )
    }
}

fn deliver(socket: &OwnedFd, packet: &[u8]) -> bool {
    matches!(send(socket, packet, SendFlags::NOSIGNAL | SendFlags::DONTWAIT), Ok(n) if n == packet.len())
}
