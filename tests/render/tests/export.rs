pub mod client;

use std::env;
use std::io;
use std::path::PathBuf;

use client::{Client, Event};

#[test]
#[ignore = "requires the SDR export guest and its daemon"]
fn scene() {
    assert_eq!(env::var("YAMBARU_RENDER_VKMS").unwrap(), "1");
    let socket = PathBuf::from(env::var_os("XDG_RUNTIME_DIR").unwrap())
        .join(env::var_os("WAYLAND_DISPLAY").unwrap());
    // Three adjacent 128px windows. The private app deliberately has a public
    // title and vice versa: policy must follow the app ID, not the title.
    let mut windows = [
        ("secret", "left"),
        ("visible", "secret"),
        ("right", "right"),
    ]
    .map(|(title, app)| Client::connect_app(&socket, title, app));
    for (id, levels, command) in [(1, [255, 128, 128], "next"), (2, [128, 255, 255], "quit")] {
        for (window, value) in windows.iter_mut().zip(levels) {
            let image = window.shm(id);
            image.paint([value, value, value, 255]);
            window.commit(&image, id);
            let event = window.take(|e| matches!(e, Event::Displayed { .. } | Event::Discarded(_)));
            assert!(
                matches!(event, Event::Displayed { id: seen, .. } if seen == id),
                "{event:?}"
            );
            window.expect(Event::Release(id));
        }
        eprintln!("scene {id} presented");
        let mut line = String::new();
        io::stdin().read_line(&mut line).unwrap();
        assert_eq!(line.trim_end(), command);
    }
    for window in windows {
        window.close();
    }
}
