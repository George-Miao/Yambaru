#[cfg(test)]
mod reload;

use std::ffi::CStr;
use std::io::Cursor;
use std::rc::Rc;

use ash::{Device, vk};

use crate::Error;
use crate::device::{BYTES, Extents, Gpu, RGB, RGB10, WORKING};
use crate::effects::{Program, WindowProgram};

// All passes share a descriptor pool and layout. The enclosing Gpu also calls
// destroy on partial initialization; Vulkan permits null handles on teardown.
#[derive(Default)]
pub(crate) struct Pipeline {
    pub descriptors: vk::DescriptorSetLayout,
    pub pool: vk::DescriptorPool,
    pub layout: vk::PipelineLayout,
    pub compose: vk::Pipeline,
    pub page: vk::Pipeline,
    pub page_window: vk::Pipeline,
    pub sdr: vk::Pipeline,
    pub calibrated: vk::Pipeline,
    pub copy: vk::Pipeline,
    pub hdr: vk::Pipeline,
    pub reduce: vk::Pipeline,
    pub horizontal: vk::Pipeline,
    pub vertical: vk::Pipeline,
    pub panel: vk::Pipeline,
    pub window: vk::Pipeline,
    pub retain: vk::Pipeline,
    shader: vk::ShaderModule,
}

impl Pipeline {
    pub fn init(&mut self, device: &Device, output: Extents) -> Result<(), Error> {
        let code = ash::util::read_spv(&mut Cursor::new(include_bytes!(concat!(
            env!("OUT_DIR"),
            "/compose.spv"
        ))))?;
        let binding = [vk::DescriptorSetLayoutBinding::default()
            .binding(0)
            .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::FRAGMENT)];
        let sizes = [vk::DescriptorPoolSize::default()
            .ty(vk::DescriptorType::SAMPLED_IMAGE)
            .descriptor_count(4096)];
        let draw = [vk::PushConstantRange::default()
            .stage_flags(vk::ShaderStageFlags::FRAGMENT)
            .size(128)];
        // SAFETY: One sampled image per texture; layout and push range match
        // the validated WGSL fragment entry point. All arrays live across FFI.
        unsafe {
            self.descriptors = device.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&binding),
                None,
            )?;
            self.pool = device.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .flags(vk::DescriptorPoolCreateFlags::FREE_DESCRIPTOR_SET)
                    .pool_sizes(&sizes)
                    .max_sets(4096),
                None,
            )?;
            self.layout = device.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&[self.descriptors; 2])
                    .push_constant_ranges(&draw),
                None,
            )?;
            self.shader = device
                .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None)?;
        }
        self.compose = self.create(device, self.shader, WORKING, c"fragment", false)?;
        self.page = self.create(device, self.shader, WORKING, c"fragment", true)?;
        self.sdr = self.create(device, self.shader, RGB, c"resolve", false)?;
        self.calibrated = self.create(device, self.shader, RGB, c"calibrated", false)?;
        if output.bytes.is_some() {
            self.copy = self.create(device, self.shader, BYTES, c"copy_xrgb", false)?;
        }
        if output.rgb10.is_some() {
            self.hdr = self.create(device, self.shader, RGB10, c"resolve", false)?;
        }
        self.reduce = self.create(device, self.shader, WORKING, c"reduce", false)?;
        self.horizontal = self.create(device, self.shader, WORKING, c"horizontal", false)?;
        self.vertical = self.create(device, self.shader, WORKING, c"vertical", false)?;
        self.panel = self.compile(device, Program::bundled()?.words(), c"panel", false)?;
        self.retain = self.create(device, self.shader, WORKING, c"retain", false)?;
        let words = ash::util::read_spv(&mut Cursor::new(include_bytes!(concat!(
            env!("OUT_DIR"),
            "/window.spv"
        ))))?;
        self.window = self.compile(device, &words, c"window_fragment", false)?;
        self.page_window = self.compile(device, &words, c"window_fragment", true)?;
        Ok(())
    }

    fn compile(
        &self,
        device: &Device,
        words: &[u32],
        entry: &CStr,
        transmittance: bool,
    ) -> Result<vk::Pipeline, Error> {
        let info = vk::ShaderModuleCreateInfo::default().code(words);
        // SAFETY: Only validated fragments with the shared layout reach here.
        let shader = unsafe { device.create_shader_module(&info, None)? };
        let result = self.create(device, shader, WORKING, entry, transmittance);
        // SAFETY: Pipeline creation consumes the shader synchronously.
        unsafe { device.destroy_shader_module(shader, None) };
        result
    }

    fn create(
        &self,
        device: &Device,
        module: vk::ShaderModule,
        format: vk::Format,
        fragment: &CStr,
        transmittance: bool,
    ) -> Result<vk::Pipeline, Error> {
        let stages = [
            vk::PipelineShaderStageCreateInfo::default()
                .module(self.shader)
                .stage(vk::ShaderStageFlags::VERTEX)
                .name(c"vertex"),
            vk::PipelineShaderStageCreateInfo::default()
                .module(module)
                .stage(vk::ShaderStageFlags::FRAGMENT)
                .name(fragment),
        ];
        let vertex = vk::PipelineVertexInputStateCreateInfo::default();
        let assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
            .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
        let viewport = vk::PipelineViewportStateCreateInfo::default()
            .viewport_count(1)
            .scissor_count(1);
        let raster = vk::PipelineRasterizationStateCreateInfo::default().line_width(1.0);
        let samples = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(vk::SampleCountFlags::TYPE_1);
        let attachments = [vk::PipelineColorBlendAttachmentState::default()
            .blend_enable(fragment == c"fragment" || fragment == c"window_fragment")
            .src_color_blend_factor(vk::BlendFactor::ONE)
            .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
            // Page layers over a wallpaper accumulate the fraction of
            // background still visible, T' = T * (1 - source alpha).
            .src_alpha_blend_factor(if transmittance {
                vk::BlendFactor::ZERO
            } else {
                vk::BlendFactor::ONE
            })
            .dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
            .color_write_mask(vk::ColorComponentFlags::RGBA)];
        let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&attachments);
        let dynamic = vk::PipelineDynamicStateCreateInfo::default()
            .dynamic_states(&[vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR]);
        let formats = [format];
        let mut rendering =
            vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&formats);
        let pipeline = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(&vertex)
            .input_assembly_state(&assembly)
            .viewport_state(&viewport)
            .rasterization_state(&raster)
            .multisample_state(&samples)
            .color_blend_state(&blend)
            .dynamic_state(&dynamic)
            .layout(self.layout)
            .push_next(&mut rendering);
        // SAFETY: Dynamic rendering was enabled. Both validated modules have
        // the requested entry points and match this descriptor layout.
        let handles = unsafe {
            device.create_graphics_pipelines(vk::PipelineCache::null(), &[pipeline], None)
        };
        match handles {
            Ok(handles) => Ok(handles[0]),
            Err((partial, err)) => {
                for handle in partial {
                    // SAFETY: None of these partial results were submitted.
                    unsafe { device.destroy_pipeline(handle, None) };
                }
                Err(err.into())
            }
        }
    }

    pub fn destroy(&self, device: &Device) {
        // SAFETY: Called once on the owning device after the final descriptor
        // use.
        unsafe {
            device.destroy_pipeline(self.compose, None);
            device.destroy_pipeline(self.page, None);
            device.destroy_pipeline(self.page_window, None);
            device.destroy_pipeline(self.sdr, None);
            device.destroy_pipeline(self.calibrated, None);
            device.destroy_pipeline(self.copy, None);
            device.destroy_pipeline(self.hdr, None);
            device.destroy_pipeline(self.reduce, None);
            device.destroy_pipeline(self.horizontal, None);
            device.destroy_pipeline(self.vertical, None);
            device.destroy_pipeline(self.panel, None);
            device.destroy_pipeline(self.window, None);
            device.destroy_pipeline(self.retain, None);
            device.destroy_shader_module(self.shader, None);
            device.destroy_pipeline_layout(self.layout, None);
            device.destroy_descriptor_pool(self.pool, None);
            device.destroy_descriptor_set_layout(self.descriptors, None);
        }
    }
}

/// Non-default pipeline. Submitted flights pin their actual program across
/// reloads, including when the caller discards the frame before retirement.
pub(crate) struct Installed {
    gpu: Rc<Gpu>,
    pub handle: vk::Pipeline,
    pub backdrop: bool,
}

impl Installed {
    pub fn new(gpu: &Rc<Gpu>, program: &Program) -> Result<Self, Error> {
        Self::compile(gpu, program.words(), c"panel", false)
    }

    pub fn window(gpu: &Rc<Gpu>, program: &WindowProgram) -> Result<Self, Error> {
        Self::compile(gpu, program.words(), c"window_fragment", program.backdrop())
    }

    fn compile(gpu: &Rc<Gpu>, words: &[u32], entry: &CStr, backdrop: bool) -> Result<Self, Error> {
        gpu.alive()?;
        let handle = gpu.track(gpu.pipeline.compile(&gpu.raw, words, entry, false))?;
        Ok(Self {
            gpu: Rc::clone(gpu),
            handle,
            backdrop,
        })
    }
}

impl Drop for Installed {
    fn drop(&mut self) {
        // SAFETY: The last pending flight using this handle has retired.
        unsafe { self.gpu.raw.destroy_pipeline(self.handle, None) };
    }
}
