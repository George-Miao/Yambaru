use std::env;
use std::error::Error;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, poll};
use rustix::net::{self, AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
use wayland_client::protocol::wl_callback;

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
struct Registry {
    globals: [Vec<(u32, u32)>; PROTOCOLS.len()],
    done: bool,
}

impl Registry {
    fn update(&mut self, event: Event) {
        match event {
            Event::Global {
                name,
                interface,
                version,
            } => {
                if let Some(i) = PROTOCOLS
                    .iter()
                    .position(|&(protocol, _)| protocol == interface)
                {
                    self.globals[i].push((name, version));
                }
            }
            Event::GlobalRemove { name } => {
                for entries in &mut self.globals {
                    entries.retain(|&(id, _)| id != name);
                }
            }
            _ => (),
        }
    }

    fn version(&self, index: usize) -> Option<u32> {
        self.globals[index].iter().map(|&(_, v)| v).max()
    }
}

impl Dispatch<WlRegistry, ()> for Registry {
    fn event(
        state: &mut Self,
        _: &WlRegistry,
        event: Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.update(event);
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for Registry {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.done = true;
    }
}

fn connect() -> Result<Connection, Box<dyn Error>> {
    // An inherited connection takes precedence and needs no connect syscall.
    if env::var("WAYLAND_SOCKET").is_ok() {
        return Ok(Connection::connect_to_env()?);
    }

    let display = env::var_os("WAYLAND_DISPLAY").ok_or("no WAYLAND_DISPLAY")?;
    let mut path = PathBuf::from(display);
    if path.is_relative() {
        let runtime = env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .ok_or("no absolute XDG_RUNTIME_DIR")?;
        path = runtime.join(path);
    }

    // Linux AF_UNIX returns EAGAIN rather than waiting for the compositor
    // to accept a connection when the listen queue is full.
    let socket = net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )?;
    match net::connect(&socket, &SocketAddrUnix::new(path)?) {
        Err(rustix::io::Errno::AGAIN) => return Err("display connection queue full".into()),
        result => result?,
    }
    Ok(Connection::from_socket(socket.into())?)
}

pub(super) fn probe() -> Result<(), Box<dyn Error>> {
    let deadline = Instant::now() + Duration::from_secs(1);
    let connection = connect()?;
    let mut queue = connection.new_event_queue();
    let _registry = connection.display().get_registry(&queue.handle(), ());
    let _sync = connection.display().sync(&queue.handle(), ());
    let mut globals = Registry::default();
    queue.flush()?;
    loop {
        queue.dispatch_pending(&mut globals)?;
        if globals.done {
            break;
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Err("registry timeout".into());
        };
        let Some(read) = queue.prepare_read() else {
            continue;
        };
        let socket = PollFd::from_borrowed_fd(read.connection_fd(), PollFlags::IN);
        if poll(&mut [socket], Some(&remaining.try_into()?))? == 0 {
            return Err("registry timeout".into());
        }
        read.read()?;
    }
    for (i, (name, fallback)) in PROTOCOLS.into_iter().enumerate() {
        match globals.version(i) {
            Some(version) => println!("wayland.host.{name}=advertised version={version}"),
            None => capability(format_args!("wayland.host.{name}"), false, fallback),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn withdrawal_removes_only_the_named_global() {
        let mut registry = Registry::default();
        for (name, version) in [(12, 1), (13, 2)] {
            registry.update(Event::Global {
                name,
                interface: "wp_color_manager_v1".into(),
                version,
            });
        }
        let color = PROTOCOLS
            .iter()
            .position(|&(name, _)| name == "wp_color_manager_v1")
            .unwrap();
        assert_eq!(registry.version(color), Some(2));
        registry.update(Event::GlobalRemove { name: 13 });
        assert_eq!(registry.version(color), Some(1));
        registry.update(Event::GlobalRemove { name: 12 });
        assert_eq!(registry.version(color), None);
    }
}
