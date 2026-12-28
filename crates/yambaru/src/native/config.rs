use std::collections::BTreeMap;
use std::io;
use std::num::NonZeroU32;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use compio::buf::BufResult;
use compio::fs::{self, OpenOptions};
use compio::io::AsyncReadAtExt;
use compio::runtime::fd::PollFd;
use compio::runtime::spawn_blocking;
use nix::sys::signal::{SIGHUP, SigSet};
use nix::sys::signalfd::{SfdFlags, SignalFd};
use serde::Deserialize;
use yambaru_kms::SignalPolicy;
use yambaru_render::effects::Program;
use yambaru_wayland::native::{Config, Profile};
use yambaru_wayland::{GraphicsConfig, OutputConfig};

const LIMIT: u64 = 64 * 1024;

#[derive(Default)]
pub(super) struct ProfileSet {
    pub pads: Config,
    pub graphics: GraphicsConfig,
}

pub(crate) struct Source {
    path: PathBuf,
    signal: SignalFd,
}

impl Source {
    // Block SIGHUP before creating the runtime, separately from shutdown.
    pub(crate) fn new(path: PathBuf) -> io::Result<Self> {
        let mut mask = SigSet::empty();
        mask.add(SIGHUP);
        mask.thread_block()?;
        let signal = SignalFd::with_flags(&mask, SfdFlags::SFD_NONBLOCK | SfdFlags::SFD_CLOEXEC)?;
        Ok(Self { path, signal })
    }

    pub(super) async fn load(&self) -> io::Result<ProfileSet> {
        load(&self.path).await.map_err(|error| {
            io::Error::new(error.kind(), format!("{}: {error}", self.path.display()))
        })
    }

    pub(super) async fn watch(
        self,
        mut apply: impl FnMut(ProfileSet) -> io::Result<()>,
    ) -> io::Result<()> {
        let signal = PollFd::new(self.signal)?;
        loop {
            // One read and parse at a time. Linux coalesces pending SIGHUPs.
            reload(&signal, &self.path, &mut apply).await?;
        }
    }
}

async fn reload(
    signal: &PollFd<SignalFd>,
    path: &Path,
    apply: impl FnOnce(ProfileSet) -> io::Result<()>,
) -> io::Result<()> {
    signal.read_ready().await?;
    if signal.read_signal()?.is_some() {
        match load(path).await.and_then(apply) {
            Ok(()) => eprintln!("yambaru: config reload accepted"),
            Err(error) => eprintln!("yambaru: config reload rejected: {error}"),
        }
    }
    Ok(())
}

async fn load(path: &Path) -> io::Result<ProfileSet> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
        .await?;
    let before = file.metadata().await?;
    if !before.is_file() || before.len() > LIMIT {
        return Err(invalid("expected a regular config file of at most 64 KiB"));
    }
    let BufResult(result, bytes) = file
        .read_exact_at(Vec::with_capacity(before.len() as usize), 0)
        .await;
    result?;
    let config = spawn_blocking(move || parse(&bytes))
        .await
        .map_err(|_| io::Error::other("config parser failed"))??;
    // Reject concurrent replacement or mutation before publishing the result.
    let after = fs::metadata(path).await?;
    if before.dev() != after.dev()
        || before.ino() != after.ino()
        || before.len() != after.len()
        || before.ctime() != after.ctime()
        || before.ctime_nsec() != after.ctime_nsec()
    {
        return Err(invalid("configuration changed while loading"));
    }
    Ok(config)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    version: u32,

    #[serde(default)]
    touchpad: Settings,

    #[serde(default)]
    pads: BTreeMap<String, Settings>,

    #[serde(default)]
    outputs: BTreeMap<String, Output>,

    #[serde(default)]
    scene: Scene,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Scene {
    effect: Option<PathBuf>,

    #[serde(default)]
    private_apps: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Output {
    #[serde(default)]
    mode: Mode,

    white_nits: Option<u16>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    #[default]
    Sdr,

    Auto,
    Hdr,
}

impl Output {
    fn resolve(self) -> io::Result<OutputConfig> {
        let white_nits = self.white_nits.unwrap_or(203);
        if !(1..=9090).contains(&white_nits) {
            return Err(invalid("white_nits must allow 10% headroom (1 to 9090)"));
        }
        let mode = match self.mode {
            Mode::Sdr => SignalPolicy::Sdr,
            Mode::Auto => SignalPolicy::Auto,
            Mode::Hdr => SignalPolicy::Hdr,
        };
        Ok(OutputConfig { mode, white_nits })
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    drag: Option<bool>,
    tap: Option<bool>,
    speed: Option<f64>,
    resolution_x: Option<NonZeroU32>,
}

impl Settings {
    fn resolve(self, base: Profile) -> Profile {
        Profile {
            drag: self.drag.unwrap_or(base.drag),
            tap: self.tap.unwrap_or(base.tap),
            speed: self.speed.unwrap_or(base.speed),
            resolution_x: self.resolution_x.or(base.resolution_x),
        }
    }
}

fn parse(bytes: &[u8]) -> io::Result<ProfileSet> {
    let file: File = toml::from_slice(bytes).map_err(|e| invalid(e.message()))?;
    if file.version != 1 {
        return Err(invalid("expected config version 1"));
    }
    let default = file.touchpad.resolve(Profile::default());
    let mut config = Config {
        default,
        pads: BTreeMap::new(),
    };
    for (name, settings) in file.pads {
        if name.trim().is_empty() {
            return Err(invalid("empty pad identifier"));
        }
        config.pads.insert(name, settings.resolve(default));
    }
    config.validate().map_err(invalid)?;
    let mut outputs = BTreeMap::new();
    for (connector, output) in file.outputs {
        if connector.trim().is_empty() || connector.trim() != connector {
            return Err(invalid("expected an exact connector name"));
        }
        outputs.insert(connector, output.resolve()?);
    }
    let Scene {
        effect,
        private_apps,
    } = file.scene;
    if private_apps
        .iter()
        .any(|id| id.trim().is_empty() || id.trim() != id)
    {
        return Err(invalid("expected exact protected app IDs"));
    }
    // This function runs on a blocking worker, including Naga validation.
    let effect = match effect {
        None => None,
        Some(path) if path.is_absolute() => Some(Program::load(&path)?),
        Some(_) => return Err(invalid("expected an absolute WGSL file path")),
    };
    Ok(ProfileSet {
        pads: config,
        graphics: GraphicsConfig {
            outputs,
            private_apps,
            effect,
        },
    })
}

fn invalid(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("native config: {error}"),
    )
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use compio::time::timeout;
    use nix::sys::signal::raise;
    use yambaru::Driver;

    use super::*;

    #[test]
    fn invalid_profiles_reject_the_entire_file() {
        for text in [
            "[touchpad]\ntap = false",
            "version = 2",
            "version = 1\n[pads.'']",
            "version = 1\n[touchpad]\ntap_drag = true",
            "version = 1\n[pads.Pad]\nresolution_x = 0",
            "version = 1\n[pads.Pad]\nspeed = nan",
            "version = 1\n[outputs.'']\nmode = 'hdr'",
            "version = 1\n[outputs.DP-1]\nmode = 'pq'",
            "version = 1\n[outputs.DP-1]\nwhite_nits = 0",
            "version = 1\n[outputs.DP-1]\nwhite_nits = 9091",
            "version = 1\n[scene]\neffect = 'local.wgsl'",
            "version = 1\n[scene]\nprivate_apps = ['private', '']",
        ] {
            assert!(parse(text.as_bytes()).is_err(), "accepted {text}");
        }
    }

    #[test]
    fn only_the_explicit_head_requests_hdr() {
        let config = parse(b"version = 1\n[outputs.DP-1]\nmode = 'hdr'\nwhite_nits = 180\n[outputs.DP-2]\n[scene]\nprivate_apps = ['bank']").unwrap();
        let heads = config.graphics.outputs;
        assert_eq!(heads["DP-1"].mode, SignalPolicy::Hdr);
        assert_eq!(heads["DP-1"].white_nits, 180);
        assert_eq!(heads["DP-2"].mode, SignalPolicy::Sdr);
        assert_eq!(config.graphics.private_apps, ["bank"]);
    }

    #[test]
    fn rejected_hangup_keeps_live_settings_until_a_valid_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("pads.toml");
        let temp = dir.path().join("next");
        let mask = SigSet::thread_get_mask().unwrap();
        let source = Source::new(path.clone()).unwrap();
        Driver::Polling.runtime().unwrap().block_on(async {
            std::fs::write(&path, "version = 1\n[touchpad]\ndrag = false").unwrap();
            let original = source.load().await.unwrap().pads;
            let mut active = original.clone();
            let signal = PollFd::new(source.signal).unwrap();
            let replacement =
                "version = 1\n[touchpad]\ntap = false\nspeed = 0.3\n[pads.Pad]\nresolution_x = 42";
            for (text, valid) in [
                ("version = 1\n[touchpad]\nspeed = 1.1", false),
                ("version = 1\n[pads.Pad]\ntap =", false),
                (replacement, true),
            ] {
                std::fs::write(&temp, text).unwrap();
                std::fs::rename(&temp, &path).unwrap();
                // Deliver only to this thread, not to other tests.
                raise(SIGHUP).unwrap();
                let event = reload(&signal, &path, |config| {
                    active = config.pads;
                    Ok(())
                });
                timeout(Duration::from_secs(2), event)
                    .await
                    .unwrap()
                    .unwrap();
                if !valid {
                    assert_eq!(active, original);
                }
            }
            let pad = active.pads["Pad"];
            assert!(pad.drag && !pad.tap);
            assert_eq!(pad.speed, 0.3);
            assert_eq!(pad.resolution_x, NonZeroU32::new(42));
            assert_eq!(active.default.resolution_x, None);
        });
        mask.thread_set_mask().unwrap();
    }
}
