use std::env;
use std::io;
use std::path::Path;

use yambaru_harness::{ClientEvent, XdgClient};

#[test]
#[ignore = "requires YAMBARU_TEST_SOCKET pointing to a private headless compositor"]
fn delayed_configure_does_not_block_the_other_client() -> io::Result<()> {
    let socket = env::var_os("YAMBARU_TEST_SOCKET").expect("set YAMBARU_TEST_SOCKET");
    let mut a = XdgClient::connect(Path::new(&socket), "A")?;
    let mut b = XdgClient::connect(Path::new(&socket), "B")?;
    assert_eq!(
        a.commit(80, 40).unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );
    for client in [&mut a, &mut b] {
        loop {
            let events = client.dispatch()?;
            assert!(!events.contains(&ClientEvent::Close));
            if events
                .iter()
                .any(|e| matches!(e, ClientEvent::Configure { .. }))
            {
                break;
            }
        }
    }
    let first = b.commit(96, 48)?;
    b.commit(128, 64)?;
    loop {
        let events = b.dispatch()?;
        assert!(!events.contains(&ClientEvent::Close));
        if events.contains(&ClientEvent::Released(first)) {
            break;
        }
    }
    b.close()?;
    assert!(a.commit(i32::MAX, 8).is_err());
    a.commit(80, 40)?;
    a.roundtrip()?;
    a.close()
}
