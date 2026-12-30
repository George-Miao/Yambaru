use xcb::{Connection, x};

pub(super) fn offers(
    connection: &Connection,
    window: x::Window,
    property: x::Atom,
    uri: x::Atom,
) -> bool {
    read::<x::Atom>(connection, window, property, x::ATOM_ATOM, 256, false)
        .is_some_and(|reply| reply.value::<x::Atom>().contains(&uri))
}

pub(super) fn receive(
    connection: &Connection,
    window: x::Window,
    property: x::Atom,
    uri: x::Atom,
) -> Option<x::GetPropertyReply> {
    read::<u8>(connection, window, property, uri, 64 * 1024, true)
}

fn read<P: x::PropEl>(
    connection: &Connection,
    window: x::Window,
    property: x::Atom,
    expected: x::Atom,
    limit: u32,
    delete: bool,
) -> Option<x::GetPropertyReply> {
    let cookie = connection.send_request(&x::GetProperty {
        delete,
        window,
        property,
        r#type: expected,
        long_offset: 0,
        long_length: (limit * u32::from(P::FORMAT)).div_ceil(32),
    });
    let reply = connection.wait_for_reply(cookie).ok()?;
    // XCB's typed value accessor panics on a mismatched format.
    if !complete::<P>(
        expected,
        reply.r#type(),
        reply.format(),
        reply.bytes_after(),
    ) {
        return None;
    }
    (1..=limit as usize)
        .contains(&reply.value::<P>().len())
        .then_some(reply)
}

fn complete<P: x::PropEl>(
    expected: x::Atom,
    actual: x::Atom,
    format: u8,
    bytes_after: u32,
) -> bool {
    actual == expected && format == P::FORMAT && bytes_after == 0
}

#[cfg(test)]
mod tests {
    use xcb::x::{ATOM_ATOM, ATOM_STRING, Atom};

    use super::complete;

    #[test]
    fn rejects_partial_or_byte_encoded_targets() {
        assert!(complete::<Atom>(ATOM_ATOM, ATOM_ATOM, 32, 0));
        assert!(!complete::<Atom>(ATOM_ATOM, ATOM_ATOM, 32, 4));
        assert!(!complete::<Atom>(ATOM_ATOM, ATOM_ATOM, 8, 0));
    }

    #[test]
    fn requires_complete_bytes_of_the_requested_type() {
        assert!(complete::<u8>(ATOM_STRING, ATOM_STRING, 8, 0));
        assert!(!complete::<u8>(ATOM_STRING, ATOM_STRING, 8, 1));
        assert!(!complete::<u8>(ATOM_STRING, ATOM_STRING, 32, 0));
        assert!(!complete::<u8>(ATOM_STRING, ATOM_ATOM, 8, 0));
    }
}
