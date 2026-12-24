use std::error::Error;

use wayland_client::protocol::wl_registry::{Event, WlRegistry};
use wayland_client::{Connection, Dispatch, QueueHandle};

use crate::capability;

const PROTOCOLS: [(&str, &str); 4] = [
    ("wp_color_manager_v1", "nested-SDR"),
    (
        "wp_color_representation_manager_v1",
        "nested-default-representation",
    ),
    ("zwp_linux_dmabuf_v1", "nested-SHM"),
    ("wp_linux_drm_syncobj_manager_v1", "nested-implicit-sync"),
];

#[derive(Default)]
struct Registry([Option<u32>; PROTOCOLS.len()]);

impl Dispatch<WlRegistry, ()> for Registry {
    fn event(
        state: &mut Self,
        _: &WlRegistry,
        event: Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let Event::Global {
            interface, version, ..
        } = event
            && let Some(index) = PROTOCOLS.iter().position(|&(name, _)| name == interface)
        {
            state.0[index] = Some(version);
        }
    }
}

pub(super) fn probe() -> Result<(), Box<dyn Error>> {
    let connection = Connection::connect_to_env()?;
    let mut queue = connection.new_event_queue();
    let _registry = connection.display().get_registry(&queue.handle(), ());
    let mut globals = Registry::default();
    queue.roundtrip(&mut globals)?;
    for ((name, fallback), version) in PROTOCOLS.into_iter().zip(globals.0) {
        match version {
            Some(version) => println!("wayland.host.{name}=advertised version={version}"),
            None => capability(format_args!("wayland.host.{name}"), false, fallback),
        }
    }
    Ok(())
}
