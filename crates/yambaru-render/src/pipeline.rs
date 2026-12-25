use std::{ffi::CStr, io::Cursor};

use ash::{Device, vk};

use crate::{
    Error,
    device::{RGB, RGB10, WORKING},
};

// Two passes share a descriptor pool and layout. The enclosing Gpu also calls
// destroy on partial initialization; Vulkan permits null handles on teardown.
#[derive(Default)]
pub(crate) struct Pipeline {
    pub descriptors: vk::DescriptorSetLayout,
    pub pool: vk::DescriptorPool,
    pub layout: vk::PipelineLayout,
    pub compose: vk::Pipeline,
    pub sdr: vk::Pipeline,
    pub hdr: vk::Pipeline,
}

impl Pipeline {
    pub fn init(&mut self, device: &Device, hdr: bool) -> Result<(), Error> {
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
            .size(64)];
        // SAFETY: One sampled image per texture; layout and push range match
        // the validated WGSL fragment entry point. All arrays live across FFI.
        let module = unsafe {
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
                    .set_layouts(&[self.descriptors])
                    .push_constant_ranges(&draw),
                None,
            )?;
            device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None)?
        };
        let result = (|| {
            self.compose = self.create(device, module, WORKING, c"fragment")?;
            self.sdr = self.create(device, module, RGB, c"resolve")?;
            if hdr {
                self.hdr = self.create(device, module, RGB10, c"resolve")?;
            }
            Ok(())
        })();
        // SAFETY: Pipeline creation consumes the module synchronously.
        unsafe { device.destroy_shader_module(module, None) };
        result
    }

    fn create(
        &self,
        device: &Device,
        module: vk::ShaderModule,
        format: vk::Format,
        fragment: &CStr,
    ) -> Result<vk::Pipeline, Error> {
        let stages = [
            vk::PipelineShaderStageCreateInfo::default()
                .module(module)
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
            .blend_enable(format == WORKING)
            .src_color_blend_factor(vk::BlendFactor::ONE)
            .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
            .src_alpha_blend_factor(vk::BlendFactor::ONE)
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
        // SAFETY: Dynamic rendering was enabled; the module has both requested
        // entry points. Pipeline creation consumes the module synchronously.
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
        // SAFETY: Called once on the owning device after the final descriptor use.
        unsafe {
            device.destroy_pipeline(self.compose, None);
            device.destroy_pipeline(self.sdr, None);
            device.destroy_pipeline(self.hdr, None);
            device.destroy_pipeline_layout(self.layout, None);
            device.destroy_descriptor_pool(self.pool, None);
            device.destroy_descriptor_set_layout(self.descriptors, None);
        }
    }
}
