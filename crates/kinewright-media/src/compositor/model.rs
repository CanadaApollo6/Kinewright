use std::{
    collections::VecDeque,
    num::NonZeroU64,
    sync::{Arc, PoisonError},
    time::Instant,
};

use kinewright_core::MediaError;

use super::{
    Compositor, GpuContext, HeldTexture, Ledgered, OUTPUT_FORMAT, RESIDENT_EXPIRY, SourcePass,
    Staging, TEXTURE_POOL_MAX_BYTES, TexturePoolKey,
};
use crate::{color_pipeline::GradeDomain, model::ModelFrame};
use geometry::{Geometry, Upload};
use pipeline::{Camera, DEPTH, SAMPLES, STRIDE};

mod floor;
mod geometry;
mod pick;
mod pipeline;
mod shutter;
#[cfg(test)]
mod tests;

pub(super) use pick::PickResources;
pub(super) use pipeline::Pipelines;

const MAX_SCENES: usize = 8;
const MAX_GEOMETRY_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Cache {
    scenes: VecDeque<(Instant, Arc<Geometry>)>,
    targets: Option<(Instant, Arc<Targets>)>,
}

impl Cache {
    // Publish only after submission. A simultaneous encoder must never sample
    // geometry whose upload is still in another frame's command buffer.
    pub(super) fn publish(&mut self, passes: &[Pass]) {
        if passes.is_empty() {
            return;
        }
        let now = Instant::now();
        for pass in passes {
            self.publish_scene_at(&pass.geometry, now);
            if pass.targets.bytes() <= TEXTURE_POOL_MAX_BYTES {
                self.targets = Some((now, pass.targets.clone()));
            }
        }
    }

    fn publish_scene(&mut self, geometry: &Arc<Geometry>) {
        self.publish_scene_at(geometry, Instant::now());
    }

    fn publish_scene_at(&mut self, geometry: &Arc<Geometry>, now: Instant) {
        self.scenes
            .retain(|(_, scene)| !scene.source.ptr_eq(&geometry.source));
        self.scenes.push_back((now, geometry.clone()));
        while self.scenes.len() > MAX_SCENES
            || self.scenes.iter().map(|(_, g)| g.bytes()).sum::<u64>() > MAX_GEOMETRY_BYTES
        {
            self.scenes.pop_front();
        }
    }

    pub(super) fn maintain(&mut self, clear: bool) {
        self.scenes.retain(|(used, scene)| {
            !clear && used.elapsed() < RESIDENT_EXPIRY && scene.source.strong_count() != 0
        });
        self.targets
            .take_if(|(used, _)| clear || used.elapsed() >= RESIDENT_EXPIRY);
    }

    pub(super) fn expiry(&self) -> Option<Instant> {
        self.scenes
            .front()
            .map(|(used, _)| *used)
            .into_iter()
            .chain(self.targets.as_ref().map(|(used, _)| *used))
            .min()
            .map(|used| used + RESIDENT_EXPIRY)
    }
}

struct Targets {
    size: (u32, u32),
    color: HeldTexture,
    depth: HeldTexture,
}

impl Targets {
    fn new(gpu: &GpuContext, size: (u32, u32)) -> Self {
        let attachment = |label, format| {
            gpu.charge_texture(gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: size.0,
                    height: size.1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: SAMPLES,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            }))
        };
        Self {
            size,
            color: attachment("Model color samples", OUTPUT_FORMAT),
            depth: attachment("Model depth samples", DEPTH),
        }
    }

    fn bytes(&self) -> u64 {
        self.color.1 + self.depth.1
    }
}

pub(super) struct Pass {
    floor: Option<floor::Pass>,
    screen: Option<Screen>,
    geometry: Arc<Geometry>,
    upload: Option<Upload>,
    targets: Arc<Targets>,
    resolved: wgpu::TextureView,
    accumulation: Option<shutter::Accumulation>,
    primitives: Vec<usize>,
    first_record: usize,
    uniforms: wgpu::BindGroup,
    // The first pass holds the upload for the entire occurrence. The passes
    // are retired together even if a later stage or the GPU wait fails.
    _upload: Option<DrawBuffer>,
}

// The buffer size can exceed the range of a dynamic uniform offset.
fn check_draw_count(count: usize, max_buffer_size: u64) -> Result<(), MediaError> {
    if let Some(bytes) = (count as u64).checked_mul(STRIDE)
        && bytes <= max_buffer_size
        && u32::try_from(bytes.saturating_sub(STRIDE)).is_ok()
    {
        Ok(())
    } else {
        Err(MediaError::Backend(
            "Model draws exceed device limits".into(),
        ))
    }
}

impl Pass {
    fn offset(&self, index: usize) -> u32 {
        u32::try_from((self.first_record + index) as u64 * STRIDE).expect("bounded model draws")
    }
}

struct ModelResources {
    geometry: Arc<Geometry>,
    upload: Option<Upload>,
    targets: Arc<Targets>,
}

struct DrawBuffer {
    _buffer: Ledgered<wgpu::Buffer>,
    _staging: Ledgered<()>,
}

/// Bound for one compacted draw in one frame, never on the shared mesh.
struct Screen {
    index: usize,
    picture: wgpu::BindGroup,
}

struct DrawRecords {
    first_record: usize,
    primitives: Vec<usize>,
    screen_index: Option<usize>,
    receiver: Option<floor::Receiver>,
    samples: u32,
}

impl Compositor {
    fn screen_binding(&self, view: &wgpu::TextureView) -> wgpu::BindGroup {
        let device = &self.gpu.device;
        let pipeline = self.model_pipelines.screen(device);
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Shot on a model"),
            layout: &pipeline.get_bind_group_layout(2),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        })
    }

    fn draw_records(
        &self,
        model: &ModelFrame,
        camera: &Camera,
        requested: Option<usize>,
        samples: u32,
        records: &mut Vec<pipeline::Uniform>,
    ) -> Option<DrawRecords> {
        let first_record = records.len();
        let mut primitives = Vec::with_capacity(model.draws.len());
        let mut screen_index = None;
        for (slot, draw) in model.draws.iter().enumerate() {
            let material = &model.scene.primitives[draw.primitive].material;
            let Some(mut uniform) = camera.uniform(draw.transform, draw.mirrored, material) else {
                continue;
            };
            if requested == Some(slot)
                && let Some(part) = model.scene.screen_part(slot)
            {
                uniform.show_screen(part.uv, part.bounds);
                screen_index = Some(primitives.len());
            }
            primitives.push(draw.primitive);
            records.push(uniform);
        }
        (!primitives.is_empty()).then(|| DrawRecords {
            first_record,
            primitives,
            screen_index,
            receiver: floor::receiver(self, model, camera),
            samples,
        })
    }

    fn model_poses(
        &self,
        model: &ModelFrame,
        size: (u32, u32),
        domain: GradeDomain,
        requested: Option<usize>,
    ) -> Result<(Vec<DrawRecords>, Vec<pipeline::Uniform>), MediaError> {
        // Compact each pose separately, but upload all surviving draws in
        // one buffer. Only the current sample needs a posed scene on the CPU.
        let mut records = Vec::with_capacity(model.draws.len());
        let mut poses = Vec::with_capacity(if model.exposure.is_some() { 8 } else { 1 });
        if let Some(exposure) = &model.exposure {
            for sample in exposure.poses(model) {
                let (pose, motion) = sample?;
                let camera = Camera::at(&pose, size, domain, motion)?;
                let samples = if motion.is_some() { 1 } else { 4 };
                poses.extend(self.draw_records(&pose, &camera, requested, samples, &mut records));
            }
        } else {
            let camera = Camera::new(model, size, domain)?;
            poses.extend(self.draw_records(model, &camera, requested, 1, &mut records));
        }
        Ok((poses, records))
    }

    pub(super) fn stage_model<F>(
        &self,
        model: &ModelFrame,
        size: (u32, u32),
        domain: GradeDomain,
        picture: Option<(&str, F)>,
        staging: &mut Staging<'_>,
    ) -> Result<wgpu::TextureView, MediaError>
    where
        F: FnOnce(&mut Staging<'_>) -> Result<wgpu::TextureView, MediaError>,
    {
        let (width, height) = size;
        if width.min(height) == 0
            || width.max(height) > self.gpu.device.limits().max_texture_dimension_2d
        {
            return Err(MediaError::Backend("Invalid model layer size".into()));
        }
        let requested = picture
            .as_ref()
            .map(|(key, _)| {
                model
                    .scene
                    .screen_draw(key)
                    .ok_or_else(|| MediaError::Backend(format!("Missing model surface {key}")))
            })
            .transpose()?;
        let (poses, records) = self.model_poses(model, size, domain, requested)?;
        if poses.is_empty() {
            return Ok(self.dummy_accumulator.0.clone());
        }
        // Finish device checks before queuing any draw parameter writes.
        if poses.iter().any(|p| p.receiver.is_some()) {
            floor::check_size(self)?;
        }
        check_draw_count(records.len(), self.gpu.device.limits().max_buffer_size)?;
        let binding = if let Some((_, render)) = picture
            && poses.iter().any(|p| p.screen_index.is_some())
        {
            Some(self.screen_binding(&render(staging)?))
        } else {
            None
        };
        let key = TexturePoolKey {
            width,
            height,
            format: OUTPUT_FORMAT,
            drawn: true,
        };
        let view = self.snapshot(key, staging, None).1;
        let resolved = if model.exposure.is_some() {
            staging
                .models
                .iter()
                .find_map(|pass| {
                    (pass.accumulation.is_some() && pass.targets.size == size)
                        .then(|| pass.resolved.clone())
                })
                .unwrap_or_else(|| self.snapshot(key, staging, None).1)
        } else {
            view.clone()
        };
        let source = model
            .exposure
            .as_ref()
            .map(|_| self.shutter_source(&resolved));
        let ModelResources {
            geometry,
            mut upload,
            targets,
        } = self.model_resources(model, size, staging)?;
        let (uniforms, allocation) = self.model_uniforms(&records);
        let mut allocation = Some(allocation);
        for (i, pose) in poses.into_iter().enumerate() {
            let screen = pose
                .screen_index
                .zip(binding.clone())
                .map(|(index, picture)| Screen { index, picture });
            let accumulation = source.clone().map(|source| shutter::Accumulation {
                source,
                target: view.clone(),
                first: i == 0,
                samples: pose.samples,
            });
            let floor = pose
                .receiver
                .as_ref()
                .map(|receiver| floor::stage(self, receiver, staging.models));
            staging
                .sources
                .push(SourcePass::Model(staging.models.len()));
            staging.models.push(Pass {
                screen,
                floor,
                geometry: geometry.clone(),
                upload: upload.take(),
                targets: targets.clone(),
                resolved: resolved.clone(),
                accumulation,
                primitives: pose.primitives,
                first_record: pose.first_record,
                uniforms: uniforms.clone(),
                _upload: allocation.take(),
            });
        }
        Ok(view)
    }

    fn model_resources(
        &self,
        model: &ModelFrame,
        size: (u32, u32),
        staging: &Staging<'_>,
    ) -> Result<ModelResources, MediaError> {
        let device = &self.gpu.device;
        let (_, material_layout) = self.model_pipelines.render(device);
        let (geometry, targets) = {
            let pool = self
                .texture_pool
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let scenes = pool.models.scenes.iter().map(|(_, scene)| scene);
            let geometry = staging
                .models
                .iter()
                .map(|pass| &pass.geometry)
                .chain(scenes)
                .find(|scene| scene.matches(&model.scene))
                .cloned();
            let cached = pool.models.targets.as_ref().map(|(_, targets)| targets);
            let targets = staging
                .models
                .iter()
                .map(|pass| &pass.targets)
                .chain(cached)
                .find(|targets| targets.size == size)
                .cloned();
            (geometry, targets)
        };
        let (geometry, upload) = if let Some(scene) = geometry {
            (scene, None)
        } else {
            let (scene, upload) = Geometry::stage(self, &model.scene, material_layout)?;
            (scene, Some(upload))
        };
        let targets = targets.unwrap_or_else(|| Arc::new(Targets::new(&self.gpu, size)));
        Ok(ModelResources {
            geometry,
            upload,
            targets,
        })
    }

    fn model_uniforms(&self, records: &[pipeline::Uniform]) -> (wgpu::BindGroup, DrawBuffer) {
        let device = &self.gpu.device;
        let (uniform_layout, _) = self.model_pipelines.render(device);
        let bytes = bytemuck::cast_slice(records);
        let buffer = self
            .gpu
            .charge_buffer(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Model draw parameters"),
                size: bytes.len() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        let uniforms = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Model pose"),
            layout: uniform_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &buffer,
                    offset: 0,
                    size: NonZeroU64::new(STRIDE),
                }),
            }],
        });
        self.gpu.queue.write_buffer(&buffer, 0, bytes);
        (
            uniforms,
            DrawBuffer {
                _staging: self.gpu.ledger.charge((), buffer.size()),
                _buffer: buffer,
            },
        )
    }

    pub(super) fn encode_model(&self, encoder: &mut wgpu::CommandEncoder, model: &Pass) {
        if let Some(upload) = &model.upload {
            model.geometry.upload(upload, encoder);
        }
        if let Some(floor) = &model.floor {
            floor.encode(encoder, model);
        }
        let color = model
            .targets
            .color
            .create_view(&wgpu::TextureViewDescriptor::default());
        let depth = model
            .targets
            .depth
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Kinewright model layer"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &color,
                depth_slice: None,
                resolve_target: Some(&model.resolved),
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Discard,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &depth,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(0.0),
                    store: wgpu::StoreOp::Discard,
                }),
                stencil_ops: None,
            }),
            ..Default::default()
        });
        if let Some(floor) = &model.floor {
            floor.draw(&mut pass);
        }
        pass.set_pipeline(self.model_pipelines.render_ready());
        for (index, &primitive) in model.primitives.iter().enumerate() {
            let offset = model.offset(index);
            let screen = model.screen.as_ref().filter(|s| s.index == index);
            if let Some(screen) = screen {
                pass.set_pipeline(self.model_pipelines.screen(&self.gpu.device));
                pass.set_bind_group(2, &screen.picture, &[]);
            }
            pass.set_bind_group(0, &model.uniforms, &[offset]);
            model.geometry.draw(&mut pass, primitive);
            if screen.is_some() {
                pass.set_pipeline(self.model_pipelines.render_ready());
            }
        }
        drop(pass);
        if let Some(step) = &model.accumulation {
            self.integrate_pose(encoder, step);
        }
    }
}
