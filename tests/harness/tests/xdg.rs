use std::env;
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use yambaru_harness::{ClientEvent, XdgClient};

#[test]
fn invalid_titles_fail_before_connecting() {
    for title in ["left\0right", &"é".repeat(2042)] {
        let error = XdgClient::connect(Path::new("/dev/null"), title).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }
}

fn wait_for(
    client: &mut XdgClient,
    expected: &str,
    timeout: Duration,
    matches: impl Fn(&ClientEvent) -> bool,
) -> io::Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        let events = client
            .dispatch_until(deadline)
            .map_err(|e| io::Error::new(e.kind(), format!("waiting for {expected}: {e}")))?;
        assert!(
            !events.contains(&ClientEvent::Close),
            "closed before {expected}"
        );
        if events.iter().any(&matches) {
            return Ok(());
        }
    }
}

#[test]
#[ignore = "requires YAMBARU_TEST_SOCKET pointing to a private headless compositor"]
fn absent_release_reports_the_client_and_missing_event() -> io::Result<()> {
    let socket = env::var_os("YAMBARU_TEST_SOCKET").expect("set YAMBARU_TEST_SOCKET");
    let mut client = XdgClient::connect(Path::new(&socket), "C")?;
    let error = wait_for(
        &mut client,
        "client C buffer release",
        Duration::from_millis(50),
        |e| matches!(e, ClientEvent::Released(_)),
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(error.to_string().contains("client C buffer release"));
    client.close()?;
    Ok(())
}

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
    let timeout = Duration::from_secs(2);
    for (client, expected) in [
        (&mut a, "client A initial configure"),
        (&mut b, "client B initial configure"),
    ] {
        wait_for(client, expected, timeout, |e| {
            matches!(e, ClientEvent::Configure { .. })
        })?;
    }
    let first = b.commit(96, 48)?;
    b.commit(128, 64)?;
    wait_for(&mut b, "client B first buffer release", timeout, |e| {
        *e == ClientEvent::Released(first)
    })?;
    b.close()?;
    assert!(a.commit(i32::MAX, 8).is_err());
    a.commit(80, 40)?;
    a.roundtrip()?;
    a.close()?;
    Ok(())
}
