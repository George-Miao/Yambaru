use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use wayland_client::protocol::{wl_output, wl_registry};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, delegate_noop};
use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_manager_v1::ZxdgOutputManagerV1;
use wayland_protocols::xdg::xdg_output::zv1::client::zxdg_output_v1::{self, ZxdgOutputV1};
use wayland_server::ListeningSocket;

use super::LIMIT;
use crate::session::{Session, Target, TestInput};

#[derive(Default)]
struct Client {
    manager: Option<ZxdgOutputManagerV1>,
    outputs: Vec<(u32, wl_output::WlOutput)>,
    removed: Vec<u32>,
    sizes: Vec<(u32, i32, i32)>,
}

delegate_noop!(Client: ignore ZxdgOutputManagerV1);
delegate_noop!(Client: ignore wl_output::WlOutput);

impl Dispatch<wl_registry::WlRegistry, ()> for Client {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name, interface, ..
            } => match interface.as_str() {
                "wl_output" => state.outputs.push((name, registry.bind(name, 4, qh, ()))),
                "zxdg_output_manager_v1" => state.manager = Some(registry.bind(name, 3, qh, ())),
                _ => (),
            },
            wl_registry::Event::GlobalRemove { name } => state.removed.push(name),
            _ => (),
        }
    }
}

impl Dispatch<ZxdgOutputV1, u32> for Client {
    fn event(
        state: &mut Self,
        _: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        name: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_output_v1::Event::LogicalSize { width, height } = event {
            state.sizes.push((*name, width, height));
        }
    }
}

fn receive(queue: &mut EventQueue<Client>, client: &mut Client) {
    queue.prepare_read().unwrap().read().unwrap();
    queue.dispatch_pending(client).unwrap();
}

#[test]
fn a_delayed_bind_survives_replug_but_never_resolves_to_the_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("outputs")).unwrap();
    let mut session = Session::new(
        listener,
        Target::Virtual {
            width: 64,
            height: 48,
        },
        || {},
    )
    .unwrap();
    let (local, remote) = UnixStream::pair().unwrap();
    session.connect_test(1, local).unwrap();
    let connection = Connection::from_socket(remote).unwrap();
    let mut queue = connection.new_event_queue();
    let qh = queue.handle();
    let mut client = Client::default();
    connection.display().get_registry(&qh, ());
    connection.flush().unwrap();
    session.dispatch().unwrap();

    // Both original announcement and withdrawal are still in the socket.
    // The original registry handler binds on delivery, before seeing removal.
    let old = session.state.heads[0].global.clone();
    session.input(TestInput::RemoveOutput(0));
    let replacement = session.state.virtual_output(0, 0, 1., 96, 80).unwrap();
    session.outputs.push(replacement);
    session.dispatch().unwrap();
    receive(&mut queue, &mut client);
    let [(first, stale), (second, current)]: [_; 2] =
        std::mem::take(&mut client.outputs).try_into().unwrap();
    assert_ne!(first, second);
    assert_eq!(client.removed, [first]);
    let manager = client.manager.take().unwrap();
    let retired = manager.get_xdg_output(&stale, &qh, first);
    let live = manager.get_xdg_output(&current, &qh, second);
    connection.display().get_registry(&qh, ());
    connection.flush().unwrap();
    session.dispatch().unwrap();
    receive(&mut queue, &mut client);
    assert_eq!(client.sizes, [(second, 96, 80)]);
    assert!(matches!(&client.outputs[..], [(name, _)] if *name == second));
    retired.destroy();
    live.destroy();

    // A bound wl_output remains a valid protocol object even after its
    // backing global has expired. This must not reach Smithay's weak unwrap.
    let state = &mut session.state;
    let backend = state.display.backend_handle();
    assert!(backend.global_info(old.clone()).unwrap().disabled);
    let due = state.retired.deadline().unwrap();
    state.retired.expire(&state.display, due);
    assert!(backend.global_info(old).is_err());
    client.sizes.clear();
    let retired = manager.get_xdg_output(&stale, &qh, first);
    let live = manager.get_xdg_output(&current, &qh, second);
    connection.flush().unwrap();
    session.dispatch().unwrap();
    receive(&mut queue, &mut client);
    assert_eq!(client.sizes, [(second, 96, 80)]);
    retired.destroy();
    live.destroy();
    stale.release();
    current.release();
    manager.destroy();
    connection.flush().unwrap();
    session.dispatch().unwrap();
}

#[test]
fn rapid_churn_reclaims_the_oldest_name_and_preserves_individual_expiries() {
    let dir = tempfile::tempdir().unwrap();
    let listener = ListeningSocket::bind_absolute(dir.path().join("retire")).unwrap();
    let mut session = Session::create(listener, "seat0", || {}).unwrap();
    let state = &mut session.state;
    let backend = state.display.backend_handle();
    let start = Instant::now();
    let mut globals = Vec::new();
    for i in 0..=LIMIT {
        let output = state.output(0, (0, 0).into(), 1., (64, 48));
        let head = state.heads.pop().unwrap();
        state.space.unmap_output(&output);
        globals.push(head.global.clone());
        state.retired.withdraw(
            &state.display,
            head.global,
            start + Duration::from_millis(i as u64),
        );
    }
    assert!(backend.global_info(globals[0].clone()).is_err());
    let first = start + Duration::from_millis(5001);
    assert_eq!(state.retired.deadline(), Some(first));
    state
        .retired
        .expire(&state.display, first - Duration::from_nanos(1));
    assert!(backend.global_info(globals[1].clone()).unwrap().disabled);
    state.retired.expire(&state.display, first);
    assert!(backend.global_info(globals[1].clone()).is_err());
    assert!(backend.global_info(globals[2].clone()).unwrap().disabled);
    assert_eq!(
        state.retired.deadline(),
        Some(first + Duration::from_millis(1))
    );
    state.retired.clear(&state.display);
    assert!(
        globals
            .into_iter()
            .all(|id| backend.global_info(id).is_err())
    );
    assert_eq!(state.retired.deadline(), None);
}
