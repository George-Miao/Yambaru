use ash::vk::{self, AccessFlags as Access, ImageLayout as Layout, PipelineStageFlags as Stage};
use yambaru_color::{Kind, Target};

use crate::dmabuf::Write;
use crate::frame::Slot;
use crate::image::{Backing, Image, Source};
use crate::passes::{Audience, Layer, Scene};
use crate::scene::Destination;
use crate::window::{edges, intersect};
use crate::{Error, Texture, Window};

impl Source {
    fn acquire(&self, cmd: vk::CommandBuffer) {
        let Some(backing) = self.backing() else {
            return;
        };
        let image = self.image();
        let gpu = &image.gpu;
        let barrier = image
            .barrier()
            .new_layout(Layout::SHADER_READ_ONLY_OPTIMAL)
            .dst_access_mask(Access::SHADER_READ);
        let barrier = match backing {
            Backing::DmaBuf { .. } => barrier
                .old_layout(Layout::GENERAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
                .dst_queue_family_index(gpu.family),
            Backing::Detached { acquired } if !acquired.get() => barrier
                .old_layout(Layout::TRANSFER_DST_OPTIMAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_EXTERNAL)
                .dst_queue_family_index(gpu.family),
            Backing::Shm { uploaded } if !uploaded.get() => barrier
                .old_layout(Layout::PREINITIALIZED)
                .src_access_mask(Access::HOST_WRITE),
            Backing::Shm { .. } | Backing::Detached { .. } => return,
        };
        // SAFETY: Once per distinct source per command buffer. SHM and
        // detached images stay acquired after the first successful submit.
        // Only leased DMA-BUFs return to their producer after each pass.
        unsafe {
            gpu.raw.cmd_pipeline_barrier(
                cmd,
                if matches!(backing, Backing::Shm { .. }) {
                    Stage::HOST
                } else {
                    Stage::ALL_COMMANDS
                },
                Stage::FRAGMENT_SHADER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier],
            );
        }
    }

    fn release(&self, cmd: vk::CommandBuffer) {
        if !matches!(self.backing(), Some(Backing::DmaBuf { .. })) {
            return;
        }
        let image = self.image();
        let gpu = &image.gpu;
        let barrier = image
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
        hook: vk::Pipeline,
        backdrop: bool,
        sources: &[Texture],
        scanout: Option<&Write>,
    ) -> Result<(), Error> {
        let gpu = &self.gpu;
        let raw = &gpu.raw;
        let cmd = self.cmd;
        let start = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        // SAFETY: The slot is neither in flight nor pinned by a frame handle.
        unsafe {
            raw.reset_command_pool(self.pool, vk::CommandPoolResetFlags::empty())?;
            raw.begin_command_buffer(cmd, &start)?;
            if gpu.timestamp_bits != 0 {
                raw.cmd_reset_query_pool(cmd, self.queries, 0, self.query_count());
                raw.cmd_write_timestamp(cmd, Stage::TOP_OF_PIPE, self.queries, 0);
            }
        }
        for texture in sources {
            texture.0.acquire(cmd);
        }
        let pipeline = &gpu.pipeline;
        if matches!(scene.dest, Destination::CopyXrgb) {
            // The sole admitted texture is already in output code space.
            let rect = self.begin_output(scanout);
            self.bind(pipeline.copy);
            let [x, y] = scene.magnification.pan();
            self.push(72, [x, y, scene.magnification.shift()]);
            self.draw(sources[0].0.image(), rect);
            self.end();
        } else {
            self.linear(scene, panel, hook, backdrop);
            if matches!(scene.audience, Audience::Page { .. }) {
                // Same queue, including the first display submission which
                // can be recorded before the page fence has signalled.
                self.sample(self.working());
            }
        }
        for texture in sources {
            texture.0.release(cmd);
        }
        if let Destination::Resolve { target, seed } = scene.dest {
            self.pack(scene, target, seed, scanout);
        }
        if let Some(write) = scanout {
            self.release_output(write);
        }
        if let Some(readback) = &self.readback {
            readback.record(
                cmd,
                self.working(),
                matches!(scene.dest, Destination::Resolve { .. }),
            );
        }
        if let Some(packed) = &self.packed {
            // Keep packed readback last, separate from a requested linear copy.
            if gpu.timestamp_bits != 0 {
                // SAFETY: Only packed slots have a middle query. The
                // execution dependency prevents the transfer starting before
                // the timestamp, even if a linear readback is still in flight.
                unsafe {
                    raw.cmd_write_timestamp(cmd, Stage::BOTTOM_OF_PIPE, self.queries, 1);
                    raw.cmd_pipeline_barrier(
                        cmd,
                        Stage::BOTTOM_OF_PIPE,
                        Stage::TRANSFER,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[],
                    );
                }
            }
            packed.readback.record(cmd, &packed.image, false);
        }
        // SAFETY: All queries were reset, and rendering and copies have ended.
        unsafe {
            if gpu.timestamp_bits != 0 {
                raw.cmd_write_timestamp(
                    cmd,
                    Stage::BOTTOM_OF_PIPE,
                    self.queries,
                    self.query_count() - 1,
                );
            }
            raw.end_command_buffer(cmd)?;
        }
        Ok(())
    }

    fn pack(&self, scene: &Scene<'_>, target: Target, seed: u32, scanout: Option<&Write>) {
        self.sample(self.working());
        let rect = self.begin_output(scanout);
        let pipeline = &self.gpu.pipeline;
        if let Some(calibration) = scene.calibration {
            self.bind(pipeline.calibrated);
            self.bind_image(1, calibration.table.0.image());
            // Nine row-major scalars immediately follow shift at byte 84.
            let m = calibration.profile().matrix();
            self.push::<9>(84, std::array::from_fn(|i| m[i / 3][i % 3].to_bits()));
        } else if target.kind() == Kind::Hdr10 {
            self.bind(pipeline.hdr);
        } else {
            self.bind(pipeline.sdr);
        }
        // Draw.gains starts at byte 48, kind fills its fourth word, and the
        // vec2u pan follows peak and seed at byte 72.
        let [r, g, b] = target.gains().map(f32::to_bits);
        let [x, y] = scene.magnification.pan();
        self.push(
            48,
            [
                r,
                g,
                b,
                target.kind() as u32,
                target.peak().to_bits(),
                seed,
                x,
                y,
                scene.magnification.shift(),
            ],
        );
        self.draw(self.working(), rect);
        self.end();
    }

    fn linear(&self, scene: &Scene<'_>, panel: vk::Pipeline, hook: vk::Pipeline, backdrop: bool) {
        let white = match scene.audience {
            Audience::Page { white, .. } => white,
            _ => scene.dest.color().unwrap_or(Target::SDR).white(),
        };
        let pipeline = &self.gpu.pipeline;
        let working = self.working();
        if let Some(damage) = scene.damage {
            let full = self.begin(working, vk::AttachmentLoadOp::DONT_CARE);
            // A scroll can leave only a panel-sized strip unchanged. Copy
            // those pixels, not the history under the entire moving scene.
            let [_, _, width, height] = edges(full);
            let [l, t, r, b] = edges(scene.repaint);
            let retained = [
                [0, 0, width, t],
                [0, b, width, height],
                [0, t, l, b],
                [r, t, width, b],
            ];
            self.copy(
                damage.previous.slot.working(),
                retained
                    .into_iter()
                    .filter_map(|rect| intersect(full, rect)),
                vk::Offset2D::default(),
            );
            if l < r && t < b {
                self.clear(scene.repaint, 0.);
            }
        } else if self.transmittance() {
            let full = self.begin(working, vk::AttachmentLoadOp::DONT_CARE);
            self.clear(full, 1.);
        } else {
            let _ = self.begin(working, vk::AttachmentLoadOp::CLEAR);
        }
        let paint = |span| {
            for run in scene.runs(span) {
                let draws = scene.layers(&run);
                match run.window {
                    Some(w) if scene.blocked(w) => self.clear(run.rect, 1.),
                    Some(w) if !w.direct() => self.group(
                        w,
                        run.rect,
                        draws,
                        white,
                        hook,
                        backdrop && w.animation.is_some(),
                    ),
                    _ => self.compose(draws, white, None),
                }
            }
        };
        let mut first = 0;
        if let Some(glass) = &scene.glass {
            let [a, b] = self.blur.as_ref().expect("glass slot");
            paint(0..glass.split);
            first = glass.split;
            self.end();

            self.filter(working, a, pipeline.reduce);
            self.filter(a, b, pipeline.horizontal);
            self.filter(b, a, pipeline.vertical);
            self.sample(a);

            let _ = self.begin(working, vk::AttachmentLoadOp::LOAD);
            self.bind(panel);
            self.push(0, glass.constants.map(f32::to_bits));
            self.draw(a, glass.rect);
        }
        paint(first..scene.len());
        self.end();
    }

    fn copy(&self, src: &Image, rects: impl IntoIterator<Item = vk::Rect2D>, offset: vk::Offset2D) {
        self.bind(self.gpu.pipeline.retain);
        self.push(
            0,
            [
                (offset.x as f32).to_bits(),
                (offset.y as f32).to_bits(),
                0,
                0,
            ],
        );
        self.bind_image(0, src);
        for rect in rects {
            self.triangle(rect);
        }
    }

    fn group<'a>(
        &self,
        w: Window,
        rect: vk::Rect2D,
        draws: impl Iterator<Item = Layer<'a>>,
        white: u16,
        hook: vk::Pipeline,
        backdrop: bool,
    ) {
        self.end();
        let working = self.working();
        self.sample(working);
        let scratch = self.scratch.as_ref().expect("window attachment");
        let local = vk::Rect2D::default().extent(rect.extent);
        self.begin_area(scratch, vk::AttachmentLoadOp::CLEAR, local);
        self.compose(draws, white, Some(rect.offset));
        self.end();
        self.sample(scratch);
        let behind = if backdrop {
            let image = self.backdrop.as_ref().expect("window backdrop");
            self.begin_area(image, vk::AttachmentLoadOp::DONT_CARE, local);
            self.copy(working, [local], rect.offset);
            self.end();
            self.sample(image);
            image
        } else {
            // Keep the second descriptor valid without reading the target.
            scratch
        };
        let _ = self.begin(working, vk::AttachmentLoadOp::LOAD);
        self.bind(hook);
        self.push(0, w.constants(rect.offset, white, backdrop));
        self.bind_image(1, behind);
        self.draw(scratch, rect);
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

    fn begin_output(&self, scanout: Option<&Write>) -> vk::Rect2D {
        let load = vk::AttachmentLoadOp::DONT_CARE;
        let Some(write) = scanout else {
            return self.begin(
                &self.packed.as_ref().expect("packed attachment").image,
                load,
            );
        };
        // KMS released this plane before admission. It is in foreign GENERAL
        // layout, including on reuse after a previous complete overwrite.
        let image = write.output.image();
        let rect = image.area();
        let barrier = image
            .barrier()
            .src_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
            .dst_queue_family_index(self.gpu.family)
            .old_layout(Layout::GENERAL)
            .new_layout(Layout::COLOR_ATTACHMENT_OPTIMAL)
            .dst_access_mask(Access::COLOR_ATTACHMENT_WRITE);
        self.attach(write.view, load, rect, Stage::ALL_COMMANDS, barrier);
        rect
    }

    fn release_output(&self, write: &Write) {
        let barrier = write
            .output
            .image()
            .barrier()
            .src_queue_family_index(self.gpu.family)
            .dst_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
            .old_layout(Layout::COLOR_ATTACHMENT_OPTIMAL)
            .new_layout(Layout::GENERAL)
            .src_access_mask(Access::COLOR_ATTACHMENT_WRITE);
        // SAFETY: All color stores precede this release. The queue signals
        // the exported binary semaphore after the ownership transfer.
        unsafe {
            self.gpu.raw.cmd_pipeline_barrier(
                self.cmd,
                Stage::COLOR_ATTACHMENT_OUTPUT,
                Stage::ALL_COMMANDS,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier],
            );
        }
    }

    fn begin(&self, image: &Image, load: vk::AttachmentLoadOp) -> vk::Rect2D {
        let rect = image.area();
        self.begin_area(image, load, rect);
        rect
    }

    fn begin_area(&self, image: &Image, load: vk::AttachmentLoadOp, rect: vk::Rect2D) {
        // Resume the backdrop after glass or a subtree. Include fragment
        // reads even when discarding the old scratch or reduction image.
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
        self.attach(
            image.view,
            load,
            rect,
            Stage::FRAGMENT_SHADER | Stage::COLOR_ATTACHMENT_OUTPUT,
            barrier,
        );
    }

    fn attach(
        &self,
        view: vk::ImageView,
        load: vk::AttachmentLoadOp,
        rect: vk::Rect2D,
        source: Stage,
        barrier: vk::ImageMemoryBarrier<'_>,
    ) {
        let vk::Extent2D { width, height } = rect.extent;
        let attachment = [vk::RenderingAttachmentInfo::default()
            .image_view(view)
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
        let raw = &self.gpu.raw;
        // SAFETY: The slot or reserved display buffer owns each attachment.
        // The area fits the single-sample image; rendering has not begun.
        unsafe {
            raw.cmd_pipeline_barrier(
                self.cmd,
                source,
                Stage::COLOR_ATTACHMENT_OUTPUT,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier],
            );
            raw.cmd_begin_rendering(self.cmd, &rendering);
            raw.cmd_set_viewport(self.cmd, 0, &[viewport]);
        }
    }

    fn end(&self) {
        // SAFETY: Matches the preceding begin on this command buffer.
        unsafe { self.gpu.raw.cmd_end_rendering(self.cmd) };
    }

    fn bind(&self, pipeline: vk::Pipeline) {
        // SAFETY: The active color format matches this pass's pipeline.
        unsafe {
            self.gpu
                .raw
                .cmd_bind_pipeline(self.cmd, vk::PipelineBindPoint::GRAPHICS, pipeline);
        }
    }

    fn push<const N: usize>(&self, offset: u32, constants: [u32; N]) {
        let gpu = &self.gpu;
        // SAFETY: Each call passes the active fragment's WGSL members at
        // their aligned byte offset within the shared 128-byte push range.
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

    fn bind_image(&self, set: u32, image: &Image) {
        let gpu = &self.gpu;
        // SAFETY: Both sets accept a sampled image in fragment-read layout.
        // The slot or flight pins it, distinct from the active attachment.
        unsafe {
            gpu.raw.cmd_bind_descriptor_sets(
                self.cmd,
                vk::PipelineBindPoint::GRAPHICS,
                gpu.pipeline.layout,
                set,
                &[image.descriptor],
                &[],
            );
        }
    }

    fn draw(&self, image: &Image, rect: vk::Rect2D) {
        self.bind_image(0, image);
        self.triangle(rect);
    }

    fn triangle(&self, rect: vk::Rect2D) {
        let gpu = &self.gpu;
        // SAFETY: The clipped triangle needs no vertex buffers.
        unsafe {
            gpu.raw.cmd_set_scissor(self.cmd, 0, &[rect]);
            gpu.raw.cmd_draw(self.cmd, 3, 1, 0, 0);
        }
    }

    fn clear(&self, rect: vk::Rect2D, alpha: f32) {
        let color = vk::ClearAttachment::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .clear_value(vk::ClearValue {
                color: vk::ClearColorValue {
                    float32: [0., 0., 0., alpha],
                },
            });
        let area = vk::ClearRect::default().rect(rect).layer_count(1);
        // SAFETY: The region lies within the active single-layer attachment.
        unsafe {
            self.gpu
                .raw
                .cmd_clear_attachments(self.cmd, &[color], &[area])
        };
    }

    fn compose<'a>(
        &self,
        layers: impl Iterator<Item = Layer<'a>>,
        white: u16,
        scratch: Option<vk::Offset2D>,
    ) {
        let white = f32::from(white);
        let origin = scratch.unwrap_or_default();
        let pipeline = &self.gpu.pipeline;
        self.bind(if scratch.is_none() && self.transmittance() {
            pipeline.page
        } else {
            pipeline.compose
        });
        for layer in layers {
            let (draw, mut rect) = match layer {
                Layer::Sample(draw, rect) => (draw, rect),
                Layer::Black(rect) => {
                    self.clear(rect, 1.);
                    continue;
                }
            };
            rect.offset.x -= origin.x;
            rect.offset.y -= origin.y;
            let [x, y] = draw.origin;
            let [w, h] = draw.size;
            let [sx, sy, sw, sh] = draw.source;
            self.push(
                0,
                [
                    (x as f32 - origin.x as f32).to_bits(),
                    (y as f32 - origin.y as f32).to_bits(),
                    (w as f32).to_bits(),
                    (h as f32).to_bits(),
                    sx.to_bits(),
                    sy.to_bits(),
                    sw.to_bits(),
                    sh.to_bits(),
                    draw.transform as u32,
                    draw.opacity.to_bits(),
                    match &*draw.texture.0 {
                        Source::Page(slot) => 8 | u32::from(slot.transmittance()),
                        Source::Encoded { .. } => draw.color.selector(),
                    },
                    white.to_bits(),
                ],
            );
            self.draw(draw.texture.0.image(), rect);
        }
    }
}
