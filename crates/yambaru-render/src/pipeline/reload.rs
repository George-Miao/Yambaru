use std::cell::Cell;
use std::fs::{self, File};
use std::io::Write;
use std::rc::Rc;
use std::thread;
use std::time::{Duration, Instant};

use ash::vk;
use yambaru_color::Target as Output;

use crate::effects::{Panel, Program};
use crate::{Error, Plan, Renderer, Target};

thread_local! {
    static FORWARD: Cell<Option<vk::PFN_vkCreateGraphicsPipelines>> = const { Cell::new(None) };
}

unsafe extern "system" fn create(
    device: vk::Device,
    cache: vk::PipelineCache,
    count: u32,
    infos: *const vk::GraphicsPipelineCreateInfo<'_>,
    allocator: *const vk::AllocationCallbacks<'_>,
    pipelines: *mut vk::Pipeline,
) -> vk::Result {
    // SAFETY: The dispatch and all arguments belong to this same test device.
    // Vulkan reports a null handle for each pipeline it failed to construct.
    unsafe {
        if let Some(forward) = FORWARD.get() {
            forward(device, cache, count, infos, allocator, pipelines)
        } else {
            pipelines.write_bytes(0, count as usize);
            vk::Result::ERROR_OUT_OF_DEVICE_MEMORY
        }
    }
}

#[test]
#[ignore = "requires isolated Lavapipe"]
fn failed_vulkan_replacement_preserves_live_panel_and_extended_light() {
    let driver = std::env::var("VK_DRIVER_FILES").unwrap();
    assert!(driver.contains("lvp_icd") && !driver.contains(':'));
    let mut renderer = Renderer::new(None).unwrap();
    assert!(renderer.device_name().contains("llvmpipe"));
    let gpu = Rc::get_mut(&mut renderer.gpu).unwrap();
    let raw = &gpu.raw;
    let mut dispatch = raw.fp_v1_0().clone();
    let original = dispatch.create_graphics_pipelines;
    dispatch.create_graphics_pipelines = create;
    gpu.raw = ash::Device::from_parts_1_3(
        raw.handle(),
        dispatch,
        raw.fp_v1_1().clone(),
        raw.fp_v1_2().clone(),
        raw.fp_v1_3().clone(),
    );
    let path = std::env::temp_dir().join(format!("yambaru-{}-reload.wgsl", std::process::id()));
    File::create_new(&path)
        .unwrap()
        .write_all(
            b"fn effect(b:vec4f,s:f32,p:f32,w:f32)->vec4f{return b + vec4f(-0.125, p, 4., 1.);}",
        )
        .unwrap();
    let custom = Program::load(&path);
    fs::remove_file(path).unwrap();
    let panel = Panel {
        origin: [0, 0],
        size: [1; 2],
        seconds: 2.,
        progress: 0.5,
    };
    let plan = Plan {
        target: Target {
            epoch: 1,
            generation: 1,
            output: 1,
            frame: 1,
            revision: 1,
        },
        size: panel.size,
        draws: &[],
        cursor: None,
        deadline: Instant::now(),
        readback: true,
    };
    FORWARD.set(Some(original));
    renderer.install(&custom.unwrap()).unwrap();
    FORWARD.set(None);
    let next = Program::bundled().unwrap();
    assert!(matches!(
        renderer.install(&next),
        Err(Error::Vulkan(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY))
    ));
    let first = renderer.panel(plan, Output::SDR, 1, panel).unwrap();
    FORWARD.set(Some(original));
    renderer.install(&next).unwrap();
    FORWARD.set(None);
    let second = renderer.panel(plan, Output::SDR, 1, panel).unwrap();
    let timeout = Instant::now() + Duration::from_secs(3);
    while !second.is_ready().unwrap() {
        assert!(Instant::now() < timeout);
        thread::sleep(Duration::from_micros(100));
    }
    let pixel = first.pixels().unwrap().unwrap()[0].map(half::f16::to_f32);
    assert_eq!(pixel, [-0.125, 0.5, 4.0, 1.0]);
    assert_ne!(first.xrgb8888().unwrap(), second.xrgb8888().unwrap());
}
