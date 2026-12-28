use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use super::*;

struct Fixture(PathBuf);

impl Fixture {
    fn new(label: &str) -> Self {
        let pid = std::process::id();
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("yambaru-{label}-{pid}-{nonce}.wgsl"));
        File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        Self(path)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[test]
fn compile_local_file_and_reject_failed_replacement() {
    let fixture = Fixture::new("panel");
    let path = &fixture.0;
    fs::write(path, include_str!("panel.wgsl")).unwrap();
    let program = Program::load(path).unwrap();
    assert_eq!(program.words(), Program::bundled().unwrap().words());
    assert_eq!(program.words()[0], 0x0723_0203);

    fs::write(path, vec![b' '; MAX_BYTES + 1]).unwrap();
    let oversize = Program::load(path).unwrap_err();
    fs::write(path, "fn effect(").unwrap();
    let malformed = Program::load(path).unwrap_err();
    fs::write(
        path,
        "fn effect(b:vec4f,s:f32,p:f32,w:f32)->vec4f{return b;}",
    )
    .unwrap();
    let replacement = Program::load(path);
    assert_eq!(oversize.kind(), io::ErrorKind::InvalidData);
    assert_eq!(malformed.kind(), io::ErrorKind::InvalidData);
    assert_ne!(replacement.unwrap().words(), program.words());
}

#[test]
fn reject_direct_sampling_extra_resources_and_unbounded_work() {
    for source in [
        "fn effect(b:vec4f,s:f32,p:f32,w:f32)->vec4f{return textureLoad(permitted,vec2u(),0);}",
        "@group(0) @binding(1) var other:texture_2d<f32>;
         fn effect(b:vec4f,s:f32,p:f32,w:f32)->vec4f{return textureLoad(other,vec2u(),0);}",
        "var<immediate> extra:f32;
         fn effect(b:vec4f,s:f32,p:f32,w:f32)->vec4f{return b*extra;}",
        "fn effect(b:vec4f,s:f32,p:f32,w:f32)->vec4f{loop {if s>0.0 {break;}} return b;}",
        "fn effect(b:vec4f,s:f32,p:f32,w:f32)->vec4f{return dpdx(b);}",
        "fn effect(b:vec4f,s:f32,p:f32,w:f32)->vec4f{discard;}",
        "fn effect(b:vec4f,s:f32,p:f32,w:f32)->f32{return s;}",
        "fn effect(b:vec4f,s:f32,p:f32,w:f32)->vec4f{return b;}
         @fragment fn extra() -> @location(0) vec4f {return vec4f(0.0);}",
    ] {
        assert_eq!(
            Program::compile(source).unwrap_err().kind(),
            io::ErrorKind::InvalidData,
            "{source}"
        );
    }
}

#[test]
fn window_signature_controls_backdrop_and_rejects_undeclared_access() {
    let fixture = Fixture::new("window");
    let path = &fixture.0;
    let inputs = "uv: vec2f, event: u32, progress: f32, seconds: f32, extent: vec2f,
                  scale: f32, white: f32";
    let prefix = format!("fn window(p: vec4f, {inputs}) -> vec3f");
    let source = format!("{prefix} {{ return p.rgb * progress; }}");
    fs::write(path, source).unwrap();
    let plain = WindowProgram::load(path).unwrap();
    assert!(!plain.backdrop());

    for rejected in [
        format!("{prefix} {{ return textureLoad(subtree, vec2u(), 0).rgb; }}"),
        format!("{prefix} {{ return textureLoad(behind, vec2u(), 0).rgb; }}"),
        format!("{prefix} {{ return p.rgb * group.opacity; }}"),
        format!(
            "@group(1) @binding(0) var bg: texture_2d<f32>;
                 {prefix} {{ return textureLoad(bg, vec2u(1), 0).rgb; }}"
        ),
        format!("{prefix} {{ return dpdx(p.rgb); }}"),
        format!("{prefix} {{ loop {{ if seconds > 1.0 {{ break; }} }} return p.rgb; }}"),
        format!(
            "{prefix} {{ return p.rgb; }}
                 fn shade_window() -> f32 {{ return 1.0; }}"
        ),
        format!("fn window(p: vec4f, bg: vec2f, {inputs}) -> vec3f {{return p.rgb;}}"),
        format!("fn window(p: vec4f, {inputs}) -> vec4f {{ return p; }}"),
        format!("{prefix} {{ return p.rgb{}; }}", " + p.rgb".repeat(140)),
        "fn window(".to_owned(),
        " ".repeat(MAX_BYTES + 1),
    ] {
        fs::write(path, rejected).unwrap();
        assert_eq!(
            WindowProgram::load(path).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
    let source = format!(
        "fn window(p: vec4f, bg: vec4f, {inputs}) -> vec3f {{
        let pulse = progress * sin(seconds) + uv.y * scale / extent.x;
        return mix(p.rgb, bg.rgb * p.a, select(pulse, white, event == 3u));
    }}"
    );
    fs::write(path, source).unwrap();
    let permitted = WindowProgram::load(path).unwrap();
    assert!(permitted.backdrop());
    assert_ne!(permitted.words(), plain.words());
}

#[test]
fn stable_redraws_have_no_elapsed_time_or_intermediate_progress() {
    let stable = Animation {
        event: Event::Stable,
        progress: 1.0,
        seconds: 0.0,
        extent: [200.0, 100.0],
        scale: 1.0,
    };
    assert_eq!(stable.constants().unwrap()[..3], [0, 1.0f32.to_bits(), 0]);
    assert!(
        Animation {
            progress: 0.99,
            ..stable
        }
        .constants()
        .is_none()
    );
    assert!(
        Animation {
            seconds: 0.1,
            ..stable
        }
        .constants()
        .is_none()
    );
}

#[test]
fn validate_window_snapshots_before_push() {
    let animation = Animation {
        event: Event::Resize,
        progress: 0.25,
        seconds: 0.05,
        extent: [100.0, 50.0],
        scale: 1.5,
    };
    for (event, tag) in [(Event::Open, 1), (Event::Resize, 2), (Event::Close, 3)] {
        let words = Animation { event, ..animation }.constants().unwrap();
        assert_eq!(words[0], tag);
        assert_eq!(
            words.map(f32::from_bits)[1..],
            [0.25, 0.05, 100.0, 50.0, 1.5]
        );
    }
    for bad in [
        Animation {
            progress: 1.01,
            ..animation
        },
        Animation {
            seconds: f32::NAN,
            ..animation
        },
        Animation {
            extent: [2.0, 0.0],
            ..animation
        },
        Animation {
            extent: [f32::INFINITY, 2.0],
            ..animation
        },
        Animation {
            scale: -1.0,
            ..animation
        },
    ] {
        assert!(bad.constants().is_none());
    }
}

#[test]
fn bound_animation_inputs_before_recording() {
    let panel = Panel {
        origin: [-1, 0],
        size: [7, 3],
        seconds: 4.5,
        progress: 0.25,
    };
    assert_eq!(
        panel.constants(2.03),
        Some([-1.0, 0.0, 7.0, 3.0, 4.5, 0.25, 2.03, 0.0])
    );
    for bad in [f32::NAN, f32::INFINITY, -1.0, 86_401.0] {
        assert!(panel.constants(bad).is_none());
        assert!(
            Panel {
                seconds: bad,
                ..panel
            }
            .constants(2.03)
            .is_none()
        );
        assert!(
            Panel {
                progress: bad,
                ..panel
            }
            .constants(2.03)
            .is_none()
        );
    }
    assert!(
        Panel {
            size: [0, 1],
            ..panel
        }
        .constants(2.03)
        .is_none()
    );
}
