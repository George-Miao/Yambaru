use ash::vk::{self, AccessFlags as Access, ImageLayout as Layout, PipelineStageFlags as Stage};

use crate::frame::Slot;
use crate::image::{Backing, Source};
use crate::scene::Destination;
use crate::{Error, Format, Plan, Texture};

impl Source {
    fn acquire(&self, cmd: vk::CommandBuffer) {
        let gpu = &self.image.gpu;
        let barrier = self
            .image
            .barrier()
            .new_layout(Layout::SHADER_READ_ONLY_OPTIMAL)
            .dst_access_mask(Access::SHADER_READ);
        let barrier = match &self.backing {
            Backing::DmaBuf { .. } => barrier
                .old_layout(Layout::GENERAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
                .dst_queue_family_index(gpu.family),
            Backing::Shm { uploaded } if !uploaded.get() => barrier
                .old_layout(Layout::PREINITIALIZED)
                .src_access_mask(Access::HOST_WRITE),
            Backing::Shm { .. } => return,
        };
        // SAFETY: Once per distinct source per command buffer. A successful SHM
        // submission permanently transitions the image; external images arrive
        // acquired from the producer in GENERAL and are returned after this pass.
        unsafe {
            gpu.raw.cmd_pipeline_barrier(
                cmd,
                Stage::ALL_COMMANDS | Stage::HOST,
                Stage::FRAGMENT_SHADER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier],
            );
        }
    }

    fn release(&self, cmd: vk::CommandBuffer) {
        if !matches!(self.backing, Backing::DmaBuf { .. }) {
            return;
        }
        let gpu = &self.image.gpu;
        let barrier = self
            .image
            .barrier()
            .old_layout(Layout::SHADER_READ_ONLY_OPTIMAL)
            .new_layout(Layout::GENERAL)
            .src_access_mask(Access::SHADER_READ)
            .src_queue_family_index(gpu.family)
            .dst_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT);
        // SAFETY: Matches the acquisition above after all fragment reads.
        unsafe {
            gpu.raw.cmd_pipeline_barrier(
                cmd,
                Stage::FRAGMENT_SHADER,
                Stage::ALL_COMMANDS,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier],
            );
        }
    }
}

impl Slot {
    pub fn record(
        &self,
        plan: Plan<'_>,
        dest: Option<Destination>,
        sources: &[Texture],
    ) -> Result<(), Error> {
        let target = dest.map_or(yambaru_color::Target::SDR, |d| d.target);
        let gpu = &self.target.gpu;
        let raw = &gpu.raw;
        let cmd = self.cmd;
        let start = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        let barrier = self
            .target
            .barrier()
            .new_layout(Layout::COLOR_ATTACHMENT_OPTIMAL)
            .dst_access_mask(Access::COLOR_ATTACHMENT_READ | Access::COLOR_ATTACHMENT_WRITE);
        // SAFETY: This slot is not in flight or referenced by a returned frame.
        // The target is cleared in full, so its previous contents can be discarded.
        unsafe {
            raw.reset_command_pool(self.pool, vk::CommandPoolResetFlags::empty())?;
            raw.begin_command_buffer(cmd, &start)?;
            if gpu.timestamp_bits != 0 {
                raw.cmd_reset_query_pool(cmd, self.queries, 0, 2);
                raw.cmd_write_timestamp(cmd, Stage::TOP_OF_PIPE, self.queries, 0);
            }
            raw.cmd_pipeline_barrier(
                cmd,
                Stage::TOP_OF_PIPE,
                Stage::COLOR_ATTACHMENT_OUTPUT,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier],
            );
        }
        for texture in sources {
            texture.0.acquire(cmd);
        }
        let [width, height] = plan.size;
        let attachment = [vk::RenderingAttachmentInfo::default()
            .image_view(self.target.view)
            .image_layout(Layout::COLOR_ATTACHMENT_OPTIMAL)
            .load_op(vk::AttachmentLoadOp::CLEAR)
            .store_op(vk::AttachmentStoreOp::STORE)
            .clear_value(vk::ClearValue {
                color: vk::ClearColorValue { float32: [0.0; 4] },
            })];
        let rendering = vk::RenderingInfo::default()
            .render_area(vk::Rect2D::default().extent(vk::Extent2D { width, height }))
            .layer_count(1)
            .color_attachments(&attachment);
        let viewport = vk::Viewport::default()
            .width(width as f32)
            .height(height as f32)
            .max_depth(1.0);
        let pipeline = &gpu.pipeline;
        // SAFETY: The attachment and pipeline agree on WORKING and one sample.
        // Every sampled descriptor belongs to this device, and scissoring keeps
        // integer texel fetches inside each image. No vertex buffer is read.
        unsafe {
            raw.cmd_begin_rendering(cmd, &rendering);
            raw.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, pipeline.compose);
            raw.cmd_set_viewport(cmd, 0, &[viewport]);
            for draw in plan.draws.iter().copied().chain(plan.cursor) {
                let Some(rect) = draw.clip(plan.size) else {
                    continue;
                };
                raw.cmd_set_scissor(cmd, 0, &[rect]);
                raw.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::GRAPHICS,
                    pipeline.layout,
                    0,
                    &[draw.texture.0.image.descriptor],
                    &[],
                );
                let [x, y] = draw.origin;
                let [w, h] = draw.size;
                let [sx, sy, sw, sh] = draw.source;
                let constants = [
                    (x as f32).to_bits(),
                    (y as f32).to_bits(),
                    (w as f32).to_bits(),
                    (h as f32).to_bits(),
                    sx.to_bits(),
                    sy.to_bits(),
                    sw.to_bits(),
                    sh.to_bits(),
                    draw.transform as u32,
                    draw.opacity.to_bits(),
                    draw.color.selector(),
                    f32::from(target.white()).to_bits(),
                ]
                .map(u32::to_ne_bytes);
                raw.cmd_push_constants(
                    cmd,
                    pipeline.layout,
                    vk::ShaderStageFlags::FRAGMENT,
                    0,
                    constants.as_flattened(),
                );
                raw.cmd_draw(cmd, 3, 1, 0, 0);
            }
            raw.cmd_end_rendering(cmd);
        }
        for texture in sources {
            texture.0.release(cmd);
        }
        if let Some((packed, dest)) = self.packed.as_ref().zip(dest) {
            let resolve = if packed.format == Format::Xrgb2101010 {
                pipeline.hdr
            } else {
                pipeline.sdr
            };
            let constants =
                [target.kind() as u32, target.peak().to_bits(), dest.seed].map(u32::to_ne_bytes);
            let barriers = [
                self.target
                    .barrier()
                    .old_layout(Layout::COLOR_ATTACHMENT_OPTIMAL)
                    .new_layout(Layout::SHADER_READ_ONLY_OPTIMAL)
                    .src_access_mask(Access::COLOR_ATTACHMENT_WRITE)
                    .dst_access_mask(Access::SHADER_READ),
                packed
                    .image
                    .barrier()
                    .new_layout(Layout::COLOR_ATTACHMENT_OPTIMAL)
                    .dst_access_mask(Access::COLOR_ATTACHMENT_WRITE),
            ];
            let output = [vk::RenderingAttachmentInfo::default()
                .image_view(packed.image.view)
                .image_layout(Layout::COLOR_ATTACHMENT_OPTIMAL)
                .load_op(vk::AttachmentLoadOp::DONT_CARE)
                .store_op(vk::AttachmentStoreOp::STORE)];
            let rendering = rendering.color_attachments(&output);
            // SAFETY: The barrier publishes the first pass to the fragment
            // stage. The full-screen draw replaces the entire same-sized output
            // attachment. Both pipelines share the viewport and set layout.
            unsafe {
                raw.cmd_pipeline_barrier(
                    cmd,
                    Stage::COLOR_ATTACHMENT_OUTPUT,
                    Stage::FRAGMENT_SHADER | Stage::COLOR_ATTACHMENT_OUTPUT,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &barriers,
                );
                raw.cmd_begin_rendering(cmd, &rendering);
                raw.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, resolve);
                raw.cmd_push_constants(
                    cmd,
                    pipeline.layout,
                    vk::ShaderStageFlags::FRAGMENT,
                    48,
                    constants.as_flattened(),
                );
                raw.cmd_set_scissor(cmd, 0, &[rendering.render_area]);
                raw.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::GRAPHICS,
                    pipeline.layout,
                    0,
                    &[self.target.descriptor],
                    &[],
                );
                raw.cmd_draw(cmd, 3, 1, 0, 0);
                raw.cmd_end_rendering(cmd);
            }
            packed.readback.record(cmd, &packed.image, false);
        }
        if let Some(readback) = &self.readback {
            readback.record(cmd, &self.target, self.packed.is_some());
        }
        // SAFETY: Both queries were reset, and rendering and copies have ended.
        unsafe {
            if gpu.timestamp_bits != 0 {
                raw.cmd_write_timestamp(cmd, Stage::BOTTOM_OF_PIPE, self.queries, 1);
            }
            raw.end_command_buffer(cmd)?;
        }
        Ok(())
    }
}
