use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use super::*;

#[test]
fn compile_local_file_and_reject_failed_replacement() {
    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    let pid = std::process::id();
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("yambaru-{pid}-{nonce}.wgsl"));
    let file = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .unwrap();
    let fixture = Fixture(path);
    let path = &fixture.0;
    fs::write(path, include_str!("panel.wgsl")).unwrap();
    let program = Program::load(path).unwrap();
    assert_eq!(program.words(), Program::bundled().unwrap().words());
    assert_eq!(program.words()[0], 0x0723_0203);

    file.set_len(MAX_BYTES as u64 + 1).unwrap();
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
