//! Opt-in tests using separate clients on the private workspace display.

use std::path::Path;
use std::process::Command;

use common::{Client, DISPLAY, isolated};
use server::{Server, attach, head, pixel};
use wayland_client::{Proxy, WEnum};
use wayland_protocols::xdg::decoration::zv1::client::zxdg_toplevel_decoration_v1::{Error, Mode};
use yambaru_core::layout::Mode as Layout;
use yambaru_harness::{ClientEvent as Event, XdgClient};

#[path = "../support/common.rs"]
mod common;
mod constraints;
mod corners;
mod help;
mod modes;
mod placement;
mod recent;
mod selection;
#[path = "../support/server.rs"]
mod server;

fn run(name: &str, test: fn(&Path, &Server)) {
    isolated(
        name,
        |_, exe| Command::new(exe),
        |runtime| server::run(runtime, |server| test(runtime, server)),
    );
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn focused_selections() {
    run("focused_selections", selection::exchange);
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn client_side_decoration() {
    run("client_side_decoration", decoration);
}

fn bare(runtime: &Path) -> Client {
    let mut app = Client::configured(runtime, "Bare", 320, 480);
    assert!(app.client.ack_configure());
    app.sync();
    app
}

fn expect_buffer_error(mut app: Client, id: u32) {
    assert!(
        app.client.roundtrip().is_err(),
        "accepted a buffer without the live decoration's first configure"
    );
    let error = app
        .client
        .connection()
        .protocol_error()
        .expect("expected protocol error, not disconnect");
    assert_eq!(error.object_interface, "zxdg_toplevel_decoration_v1");
    assert_eq!(error.object_id, id);
    assert_eq!(error.code, Error::UnconfiguredBuffer as u32);
}

fn commit_before_configure(mut app: Client) {
    let buffer = app.client.shm_buffer(320, 480).unwrap();
    // The bare XDG ACK (or the old decoration's ACK) cannot cover this role.
    // No flush between these requests: the compositor has not sent its reply.
    let id = app.client.decorate().unwrap().id().protocol_id();
    app.client.surface().attach(Some(&buffer), 0, 0);
    app.client.surface().commit();
    expect_buffer_error(app, id);
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn late_decoration_requires_configure() {
    run("late_decoration_requires_configure", |runtime, _| {
        commit_before_configure(bare(runtime));
    });
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn decoration_rejects_pending_buffer() {
    run("decoration_rejects_pending_buffer", |runtime, _| {
        let mut app = bare(runtime);
        let buffer = app.client.shm_buffer(320, 480).unwrap();
        app.client.surface().attach(Some(&buffer), 0, 0);
        let id = app.client.decorate().unwrap().id().protocol_id();
        expect_buffer_error(app, id);
    });
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn decoration_rejects_mapped_buffer() {
    run("decoration_rejects_mapped_buffer", |runtime, _| {
        let mut app = bare(runtime);
        attach(&mut app, 320, [255, 0, 0]);
        let id = app.client.decorate().unwrap().id().protocol_id();
        expect_buffer_error(app, id);
    });
}

fn replaceable(runtime: &Path) -> Client {
    let mut app = bare(runtime);
    app.client.decorate().unwrap();
    expect_csd(&mut app, 320);
    app.client.destroy_decoration();
    app
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn recreated_decoration_requires_configure() {
    run("recreated_decoration_requires_configure", |runtime, _| {
        commit_before_configure(replaceable(runtime));
    });
}

#[test]
#[ignore = "requires the opt-in headless workspace session"]
fn recreated_decoration_can_renegotiate() {
    run("recreated_decoration_can_renegotiate", |runtime, server| {
        let mut app = replaceable(runtime);
        app.client.decorate().unwrap().set_mode(Mode::ServerSide);
        expect_csd(&mut app, 320);
        attach(&mut app, 320, [255, 0, 0]);
        app.expect(Event::KeyboardFocus(true));
        app.sync();
        app.pending
            .retain(|event| !matches!(event, Event::Configure { .. }));

        // An unset asks for another decision, not a new initial handshake.
        // Attach in the same batch before that decision can arrive.
        app.client.unset_decoration_mode().unwrap();
        let blue = [0, 0, 255];
        attach(&mut app, 320, blue);
        server.call(move |s| assert_eq!(pixel(s, 0, 160, 200), blue));
        expect_csd(&mut app, 320);
        let green = [0, 255, 0];
        attach(&mut app, 320, green);
        server.call(move |s| assert_eq!(pixel(s, 0, 160, 200), green));
        app.client.close().unwrap();
    });
}

fn expect_csd(app: &mut Client, width: i32) {
    let Event::Configure {
        serial,
        width: w,
        height,
    } = app.take("surface configure", |event| {
        matches!(event, Event::Configure { .. })
    })
    else {
        unreachable!()
    };
    assert_eq!((w, height), (width, 480));
    assert_eq!(
        app.client.decoration_configure(),
        Some((serial, WEnum::Value(Mode::ClientSide)))
    );
    assert!(app.client.ack_configure());
}

fn decoration(runtime: &Path, server: &Server) {
    let (_, page) = server.call(|s| head(s, 0));
    let name = "Decorated";
    let mut app = Client {
        name,
        client: XdgClient::connect_decorated(&runtime.join(DISPLAY), name, Mode::ServerSide)
            .unwrap(),
        pending: Vec::new(),
        last: 0,
    };
    expect_csd(&mut app, 320);
    attach(&mut app, 320, [255, 0, 0]);
    app.expect(Event::KeyboardFocus(true));

    // Leave a resize unanswered past the layout deadline. The newer decoration
    // configure must still carry the owner's size and accept the new buffer.
    server.at_deadline(
        move |s| s.workspace_layout(page, Layout::Master).unwrap(),
        |s| assert!(s.dispatch().unwrap()),
    );
    app.configure(640, 480);
    app.sync();
    app.pending.clear();
    app.client.unset_decoration_mode().unwrap();
    expect_csd(&mut app, 640);
    let green = [0, 255, 0];
    attach(&mut app, 640, green);
    server.call(move |s| assert_eq!(pixel(s, 0, 540, 200), green));

    server.refresh(move |s| s.workspace_layout(page, Layout::Scroll).unwrap());
    app.configure(320, 480);
    app.present(320, 480);
    app.client.close().unwrap();
}
