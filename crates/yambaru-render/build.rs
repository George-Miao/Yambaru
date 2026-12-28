use std::path::PathBuf;
use std::{env, fs};

use naga::back::spv;
use naga::valid::{Capabilities, ValidationFlags, Validator};

fn main() {
    println!("cargo:rerun-if-changed=src/compose.wgsl");
    println!("cargo:rerun-if-changed=src/blur.wgsl");
    let source = [
        yambaru_color::WGSL,
        include_str!("src/compose.wgsl"),
        include_str!("src/blur.wgsl"),
    ]
    .join("\n");
    let module = naga::front::wgsl::parse_str(&source)
        .unwrap_or_else(|err| panic!("{}", err.emit_to_string(&source)));
    let info = Validator::new(ValidationFlags::all(), Capabilities::IMMEDIATES)
        .validate(&module)
        .unwrap_or_else(|err| panic!("{}", err.emit_to_string(&source)));
    let words = spv::write_vec(&module, &info, &spv::Options::default(), None)
        .expect("composition module must lower to SPIR-V");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    fs::write(out.join("compose.spv"), bytes).expect("write composition module");
}
