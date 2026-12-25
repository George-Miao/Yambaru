pub mod client;
use client::{Client, Event};
use yambaru_harness::ClientEvent;
#[test]
#[ignore = "requires a private headless Weston with --socket=wire-host"]
fn feedback() {
    let socket =
        std::path::Path::new(&std::env::var_os("XDG_RUNTIME_DIR").unwrap()).join("wire-host");
    let mut window = Client::connect(&socket, "wire-smoke");
    window.take(|e| matches!(e, Event::Window(ClientEvent::Frame(_))));
    let image = window.shm(1);
    image.paint([1, 2, 3, 255]);
    window.commit(&image, 10);
    let output = window.take(|e| matches!(e, Event::Output(10, _)));
    let displayed = window.take(|e| matches!(e, Event::Displayed { id: 10, .. }));
    let frame = window.take(|e| matches!(e, Event::Frame(10, _)));
    eprintln!("first commit {output:?} {displayed:?} {frame:?}");
    let second = window.shm(2);
    second.paint([60, 40, 20, 255]);
    window.commit(&second, 12);
    window.take(|e| matches!(e, Event::Displayed { id: 12, .. }));
    window.expect(Event::Release(1));
    image.paint([3, 2, 1, 255]);
    window.commit(&image, 11);
    window.take(|e| matches!(e, Event::Displayed { id: 11, .. }));
    window.expect(Event::Release(2));
    eprintln!("private SHM reuse events: {:?}", window.close());
}
