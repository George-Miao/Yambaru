use ash::vk::{self, AccessFlags as Access, ImageLayout as Layout, PipelineStageFlags as Stage};

use crate::frame::Slot;
use crate::image::{Backing, Image, Source};
use crate::passes::{Layer, Scene};
use crate::{Error, Format, Texture};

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
        // acquired from the producer in GENERAL and are returned after this
        // pass.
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
        scene: &Scene<'_>,
        panel: vk::Pipeline,
        sources: &[Texture],
    ) -> Result<(), Error> {
        let target = scene.dest.map_or(yambaru_color::Target::SDR, |d| d.target);
        let white = f32::from(target.white());
        let gpu = &self.target.gpu;
        let raw = &gpu.raw;
        let cmd = self.cmd;
        let start = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        // SAFETY: The slot is neither in flight nor pinned by a frame handle.
        unsafe {
            raw.reset_command_pool(self.pool, vk::CommandPoolResetFlags::empty())?;
            raw.begin_command_buffer(cmd, &start)?;
            if gpu.timestamp_bits != 0 {
                raw.cmd_reset_query_pool(cmd, self.queries, 0, 2);
                raw.cmd_write_timestamp(cmd, Stage::TOP_OF_PIPE, self.queries, 0);
            }
        }
        for texture in sources {
            texture.0.acquire(cmd);
        }
        let pipeline = &gpu.pipeline;
        let mut layers = scene.layers();
        let _ = self.begin(&self.target, vk::AttachmentLoadOp::CLEAR);
        if let Some(glass) = &scene.glass {
            let [a, b] = self.blur.as_ref().expect("glass slot");
            self.compose(layers.by_ref().take(glass.split), white);
            self.end();

            self.filter(&self.target, a, pipeline.reduce);
            self.filter(a, b, pipeline.horizontal);
            self.filter(b, a, pipeline.vertical);
            self.sample(a);

            let _ = self.begin(&self.target, vk::AttachmentLoadOp::LOAD);
            self.bind(panel);
            self.push(0, glass.constants.map(f32::to_bits));
            self.draw(a, glass.rect);
        }
        self.compose(layers, white);
        self.end();
        for texture in sources {
            texture.0.release(cmd);
        }
        if let Some((packed, dest)) = self.packed.as_ref().zip(scene.dest) {
            self.sample(&self.target);
            let rect = self.begin(&packed.image, vk::AttachmentLoadOp::DONT_CARE);
            self.bind(if packed.format == Format::Xrgb2101010 {
                pipeline.hdr
            } else {
                pipeline.sdr
            });
            self.push(
                48,
                [target.kind() as u32, target.peak().to_bits(), dest.seed],
            );
            self.draw(&self.target, rect);
            self.end();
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

    fn filter(&self, source: &Image, output: &Image, pipeline: vk::Pipeline) {
        self.sample(source);
        let rect = self.begin(output, vk::AttachmentLoadOp::DONT_CARE);
        self.bind(pipeline);
        self.draw(source, rect);
        self.end();
    }

    fn sample(&self, image: &Image) {
        let barrier = image
            .barrier()
            .old_layout(Layout::COLOR_ATTACHMENT_OPTIMAL)
            .new_layout(Layout::SHADER_READ_ONLY_OPTIMAL)
            .src_access_mask(Access::COLOR_ATTACHMENT_WRITE)
            .dst_access_mask(Access::SHADER_READ);
        // SAFETY: A completed rendering scope stored this image. Publish the
        // whole color attachment to its next sampled fragment read.
        unsafe {
            image.gpu.raw.cmd_pipeline_barrier(
                self.cmd,
                Stage::COLOR_ATTACHMENT_OUTPUT,
                Stage::FRAGMENT_SHADER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier],
            );
        }
    }

    fn begin(&self, image: &Image, load: vk::AttachmentLoadOp) -> vk::Rect2D {
        let [width, height] = image.size;
        let rect = vk::Rect2D::default().extent(vk::Extent2D { width, height });
        // Only the panel resumes earlier contents. Other passes overwrite
        // every pixel. Include fragment reads even when discarding the old
        // layout: the vertical blur reuses the reduction image horizontally
        // read.
        let old = if load == vk::AttachmentLoadOp::LOAD {
            Layout::SHADER_READ_ONLY_OPTIMAL
        } else {
            Layout::UNDEFINED
        };
        let barrier = image
            .barrier()
            .old_layout(old)
            .new_layout(Layout::COLOR_ATTACHMENT_OPTIMAL)
            .src_access_mask(Access::SHADER_READ | Access::COLOR_ATTACHMENT_WRITE)
            .dst_access_mask(Access::COLOR_ATTACHMENT_READ | Access::COLOR_ATTACHMENT_WRITE);
        let attachment = [vk::RenderingAttachmentInfo::default()
            .image_view(image.view)
            .image_layout(Layout::COLOR_ATTACHMENT_OPTIMAL)
            .load_op(load)
            .store_op(vk::AttachmentStoreOp::STORE)
            .clear_value(vk::ClearValue {
                color: vk::ClearColorValue { float32: [0.0; 4] },
            })];
        let rendering = vk::RenderingInfo::default()
            .render_area(rect)
            .layer_count(1)
            .color_attachments(&attachment);
        let viewport = vk::Viewport::default()
            .width(width as f32)
            .height(height as f32)
            .max_depth(1.0);
        let raw = &image.gpu.raw;
        // SAFETY: The slot owns all attachments. Every pass targets the
        // full single-sample image, outside any previous rendering scope.
        unsafe {
            raw.cmd_pipeline_barrier(
                self.cmd,
                Stage::FRAGMENT_SHADER | Stage::COLOR_ATTACHMENT_OUTPUT,
                Stage::COLOR_ATTACHMENT_OUTPUT,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier],
            );
            raw.cmd_begin_rendering(self.cmd, &rendering);
            raw.cmd_set_viewport(self.cmd, 0, &[viewport]);
        }
        rect
    }

    fn end(&self) {
        // SAFETY: Matches the preceding begin on this command buffer.
        unsafe { self.target.gpu.raw.cmd_end_rendering(self.cmd) };
    }

    fn bind(&self, pipeline: vk::Pipeline) {
        // SAFETY: The active color format matches this pass's pipeline.
        unsafe {
            self.target.gpu.raw.cmd_bind_pipeline(
                self.cmd,
                vk::PipelineBindPoint::GRAPHICS,
                pipeline,
            );
        }
    }

    fn push<const N: usize>(&self, offset: u32, constants: [u32; N]) {
        let gpu = &self.target.gpu;
        // SAFETY: Each call passes the active fragment's WGSL members at
        // their aligned byte offset within the shared 64-byte push range.
        unsafe {
            gpu.raw.cmd_push_constants(
                self.cmd,
                gpu.pipeline.layout,
                vk::ShaderStageFlags::FRAGMENT,
                offset,
                constants.map(u32::to_ne_bytes).as_flattened(),
            );
        }
    }

    fn draw(&self, image: &Image, rect: vk::Rect2D) {
        let gpu = &self.target.gpu;
        // SAFETY: The descriptor is sampled-only and distinct from the
        // active attachment. The clipped triangle needs no vertex buffers.
        unsafe {
            gpu.raw.cmd_set_scissor(self.cmd, 0, &[rect]);
            gpu.raw.cmd_bind_descriptor_sets(
                self.cmd,
                vk::PipelineBindPoint::GRAPHICS,
                gpu.pipeline.layout,
                0,
                &[image.descriptor],
                &[],
            );
            gpu.raw.cmd_draw(self.cmd, 3, 1, 0, 0);
        }
    }

    fn compose<'a>(&self, layers: impl Iterator<Item = Layer<'a>>, white: f32) {
        let gpu = &self.target.gpu;
        self.bind(gpu.pipeline.compose);
        for layer in layers {
            let draw = match layer {
                Layer::Sample(draw) => draw,
                Layer::Black(None) => continue,
                Layer::Black(Some(rect)) => {
                    let black = vk::ClearAttachment::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .clear_value(vk::ClearValue {
                            color: vk::ClearColorValue {
                                float32: [0.0, 0.0, 0.0, 1.0],
                            },
                        });
                    let area = vk::ClearRect::default().rect(rect).layer_count(1);
                    // SAFETY: The opaque replacement lies inside the working
                    // attachment. No descriptor or protected texture is used.
                    unsafe { gpu.raw.cmd_clear_attachments(self.cmd, &[black], &[area]) };
                    continue;
                }
            };
            let Some(rect) = draw.clip(self.target.size) else {
                continue;
            };
            let [x, y] = draw.origin;
            let [w, h] = draw.size;
            let [sx, sy, sw, sh] = draw.source;
            self.push(
                0,
                [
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
                    white.to_bits(),
                ],
            );
            self.draw(&draw.texture.0.image, rect);
        }
    }
}
