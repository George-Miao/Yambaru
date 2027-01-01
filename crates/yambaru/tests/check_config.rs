use std::fs::Permissions;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;
use std::{env, fs};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::inotify::{self, CreateFlags, WatchFlags};
use rustix::process::{Pid, PidfdFlags, Signal, kill_process_group, pidfd_open};
use tempfile::TempDir;

const CHECK: [&str; 2] = ["--check-config", "desktop.toml"];

fn scratch() -> TempDir {
    tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
        .unwrap()
}

#[track_caller]
fn check(dir: &Path, args: &[&str], expected: i32) -> String {
    // Never pass a probe, native or nested mode, even in conflict tests. A
    // dispatch regression has neither a runtime directory nor a parent display.
    let child = Command::new(env!("CARGO_BIN_EXE_yambaru"))
        .args(args)
        .current_dir(dir)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    let pid = Pid::from_child(&child);
    let limit = Duration::from_secs(5).try_into().unwrap();
    let ready = pidfd_open(pid, PidfdFlags::empty())
        .and_then(|fd| poll(&mut [PollFd::new(&fd, PollFlags::IN)], Some(&limit)));
    // Keep the group leader unreaped until its process group is gone.
    let _ = kill_process_group(pid, Signal::KILL);
    let output = child.wait_with_output().unwrap();
    assert_eq!(ready.unwrap(), 1, "preflight timed out: {args:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    for text in [&stdout, &stderr] {
        assert!(
            !text.contains("private-argument"),
            "disclosed command argument"
        );
    }
    assert_eq!(
        output.status.code(),
        Some(expected),
        "{args:?}: {stdout} {stderr}"
    );
    match expected {
        0 => assert_eq!(stdout, "Desktop settings checked\n"),
        1 => assert!(stderr.contains("desktop config"), "{stderr}"),
        _ => assert!(!stderr.is_empty()),
    }
    stderr
}

#[test]
fn drm_lease_checks_a_boolean_without_requiring_a_device() {
    let tmp = scratch();
    let dir = tmp.path();
    for (value, status) in [
        ("true", 0),
        ("false", 0),
        ("1", 1),
        ("'private-argument'", 1),
    ] {
        fs::write(
            dir.join("desktop.toml"),
            format!("version=1\n[desktop]\ndrm_lease={value}\n"),
        )
        .unwrap();
        check(dir, &CHECK, status);
    }
}

#[test]
fn render_node_checks_exact_device_paths_without_requiring_a_device() {
    let tmp = scratch();
    let dir = tmp.path();
    let profile = |path: &str| {
        fs::write(
            dir.join("desktop.toml"),
            format!("version=1\n[desktop]\nrender_node='{path}'\n"),
        )
        .unwrap();
    };
    for path in ["/dev/dri/renderD128", "/dev/dri/renderD191"] {
        profile(path);
        check(dir, &CHECK, 0);
    }
    for path in [
        "/dev/dri/card0",
        "/dev/dri/../private-argument",
        "renderD128",
        "/dev/dri/by-path/renderD129",
        "/dev/dri/renderD0128",
        "/dev/dri/renderD+128",
        "/dev/dri/renderD127",
        "/dev/dri/renderD192",
    ] {
        profile(path);
        let error = check(dir, &CHECK, 1);
        assert!(error.contains("desktop.render_node"), "{error}");
    }
}

#[test]
fn screencast_requires_portal_support_even_with_a_valid_stop_binding() {
    let tmp = scratch();
    let dir = tmp.path();
    let packaged = [
        option_env!("YAMBARU_PORTAL"),
        option_env!("YAMBARU_PORTAL_FRONTEND"),
    ]
    .into_iter()
    .all(|path| path.is_some_and(|path| Path::new(path).is_absolute()));

    for enabled in [false, true] {
        let profile = format!(
            r"version=1
desktop.screencast={enabled}
[[keyboard.bindings]]
code=31
modifiers=['super','shift']
action='stop-sharing'
"
        );
        fs::write(dir.join("desktop.toml"), profile).unwrap();
        if enabled && !packaged {
            let error = check(dir, &CHECK, 1);
            assert!(
                error.contains("desktop.screencast") && error.contains("portal"),
                "{error}"
            );
        } else {
            check(dir, &CHECK, 0);
        }
    }
}

#[test]
fn global_shortcuts_require_their_own_backend_without_screen_sharing() {
    let tmp = scratch();
    let dir = tmp.path();
    let packaged = [
        option_env!("YAMBARU_SHORTCUT_PORTAL"),
        option_env!("YAMBARU_PORTAL_FRONTEND"),
    ]
    .into_iter()
    .all(|path| path.is_some_and(|path| Path::new(path).is_absolute()));
    fs::write(
        dir.join("desktop.toml"),
        r"version=1
desktop.global_shortcuts=true
[[keyboard.bindings]]
code=31
action='stop-global-shortcuts'
[[keyboard.bindings]]
code=21
modifiers=['super']
action='global-shortcut'
app_id='org.example.Talk'
name='private-argument'
",
    )
    .unwrap();
    if packaged {
        check(dir, &CHECK, 0);
    } else {
        let error = check(dir, &CHECK, 1);
        assert!(
            error.contains("desktop.global_shortcuts") && error.contains("portal"),
            "{error}"
        );
    }
}

#[test]
fn assist_window_checks_literal_argv_without_a_portal_or_an_installed_helper() {
    let tmp = scratch();
    let dir = tmp.path();
    for (program, status) in [
        ("/private-argument/helper", 0),
        ("private-argument/helper", 1),
    ] {
        let profile = format!(
            r"version=1
[[keyboard.bindings]]
code=49
modifiers=['super']
action='assist-window'
app_id='org.example.private-argument'
command=['{program}', 'private-argument']
"
        );
        fs::write(dir.join("desktop.toml"), profile).unwrap();
        check(dir, &CHECK, status);
    }
}

#[test]
fn xwayland_requires_a_packaged_satellite_unless_overridden() {
    let tmp = scratch();
    let dir = tmp.path();
    let profile = dir.join("desktop.toml");
    let root = "version=1\ninclude=['bridge.toml']";
    fs::write(dir.join("bridge.toml"), "version=1\ndesktop.xwayland=true").unwrap();

    fs::write(&profile, format!("{root}\ndesktop.xwayland=false")).unwrap();
    check(dir, &CHECK, 0);

    fs::write(&profile, root).unwrap();
    if option_env!("YAMBARU_XWAYLAND_SATELLITE").is_some_and(|path| Path::new(path).is_absolute()) {
        check(dir, &CHECK, 0);
    } else {
        let error = check(dir, &CHECK, 1);
        assert!(error.len() <= 256 && error.lines().count() == 1);
        assert!(!error.contains('/') && !error.contains(".toml"));
        assert!(error.contains("desktop.xwayland") && error.contains("xwayland-satellite"));
    }
}

#[test]
fn profile_check_rereads_the_display_file_without_printing_its_path_or_contents() {
    let tmp = scratch();
    let dir = tmp.path();
    let profile = dir.join("private-argument.icc");
    fs::write(
        dir.join("desktop.toml"),
        format!(
            "version=1\noutputs.Panel.icc_profile='{}'\n",
            profile.display()
        ),
    )
    .unwrap();
    let args = ["--check-config", "desktop.toml"];
    fs::write(&profile, yambaru_color_tests::monitor([2.; 3])).unwrap();
    check(dir, &args, 0);
    fs::write(&profile, b"private-argument: this is not a profile").unwrap();
    assert!(check(dir, &args, 1).contains("icc_profile"));
    fs::remove_file(&profile).unwrap();
    assert!(check(dir, &args, 1).contains("icc_profile"));
}

#[test]
fn startup_checks_the_merged_desktop_without_launching_clients() {
    let tmp = scratch();
    let dir = tmp.path();
    // A private executable whose interpreter only lists tests. Watch the
    // kernel's open on exec, even if a detached client would exit immediately.
    symlink(env::current_exe().unwrap(), dir.join("runner")).unwrap();
    let client = dir.join("client");
    fs::write(&client, "#!./runner --list\n").unwrap();
    fs::set_permissions(&client, Permissions::from_mode(0o700)).unwrap();
    let events = inotify::init(CreateFlags::CLOEXEC).unwrap();
    inotify::add_watch(&events, &client, WatchFlags::OPEN).unwrap();

    let layers = dir.join("layers");
    fs::create_dir(&layers).unwrap();
    fs::write(
        dir.join("desktop.toml"),
        r"version=1
include=['layers/login.toml']
outputs.Panel.mode='hdr'
outputs.DP-1.mode='auto'
outputs.DP-1.direct_scanout=true
outputs.DP-1.allow_tearing=true
",
    )
    .unwrap();
    fs::write(
        layers.join("login.toml"),
        r"version=1
include=['output.toml']
[desktop]
idle_lock_seconds=120
autostart=[['./client','private-argument']]
shell=[['./client','private-argument']]
",
    )
    .unwrap();
    let leaf = layers.join("output.toml");
    // Validate only the merged mode and timing, without a connected display.
    for (scale, status) in [("1.5", 0), ("1.501", 1)] {
        fs::write(
            &leaf,
            format!(
                "version=1\n[outputs.Panel]\nmode='pq'\nscale={scale}\ntiming={{width=2256,\
                 height=1504,refresh_mhz=60000}}"
            ),
        )
        .unwrap();
        check(dir, &CHECK, status);
    }
    let mut watch = [PollFd::new(&events, PollFlags::IN)];
    assert_eq!(
        poll(&mut watch, Some(&Timespec::default())).unwrap(),
        0,
        "opened a startup executable"
    );
}

#[test]
fn rejects_bad_files_and_unsafe_desktop_settings_without_dumping_commands() {
    let tmp = scratch();
    let dir = tmp.path();
    check(dir, &CHECK, 1);
    for setting in [
        "include=['missing.toml']",
        "include=['desktop.toml']",
        "desktop.shell=[['./private-argument']",
        "desktop.autostart=['./private-argument']",
        "desktop.shell=[['','private-argument']]",
        "desktop.unknown=true",
        "outputs.Panel.mode='pq'",
        "outputs.Panel.mode='hdr'\noutputs.Panel.white_nits=9091",
        "outputs.Panel.mode='auto'\noutputs.Panel.white_nits=0",
        "outputs.Panel.vrr='automatic'",
        "outputs.Panel.vrr=true",
        "outputs.Panel.direct_scanout='private-argument'",
        "outputs.Panel.direct_scanout=1",
        "outputs.Panel.allow_tearing=true",
        "outputs.Panel.allow_tearing=1\noutputs.Panel.direct_scanout=true",
        "outputs.Panel={direct_scanout=true,allow_tearing=true,vrr='always'}",
        "outputs.Panel={direct_scanout=true,allow_tearing=true,vrr='fullscreen'}",
        "outputs.Panel.temperature_kelvin=1999",
        "outputs.Panel.temperature_kelvin=10001",
        "outputs.Panel.temperature_kelvin=3200.5",
        "outputs.Panel.timing={width=1920,height=1080,refresh_mhz=0}",
        "desktop.screencast=true\nkeyboard.bindings=[]",
        "keyboard.bindings=[{code=49, action='minimize'}]",
    ] {
        fs::write(dir.join("desktop.toml"), format!("version=1\n{setting}")).unwrap();
        check(dir, &CHECK, 1);
    }
}

#[test]
fn check_requires_one_explicit_path_and_excludes_session_options() {
    let tmp = scratch();
    let dir = tmp.path();
    fs::write(dir.join("desktop.toml"), "version=1").unwrap();
    for args in [
        &["--check-config"][..],
        &["--check-conf", "desktop.toml"],
        &["--check-config", "desktop.toml", "desktop.toml"],
        &["--check-config", "desktop.toml", "--headless"],
        &["--headless", "--check-config", "desktop.toml"],
        &["--check-config", "desktop.toml", "--socket", "example"],
    ] {
        check(dir, args, 2);
    }
}
