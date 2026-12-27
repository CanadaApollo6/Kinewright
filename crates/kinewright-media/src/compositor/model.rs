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
    uniforms: wgpu::BindGroup,
    _buffer: Ledgered<wgpu::Buffer>,
    _staging: Ledgered<()>,
}

/// Bound for one compacted draw in one frame, never on the shared mesh.
struct Screen {
    index: usize,
    picture: wgpu::BindGroup,
}

struct PoseOutput {
    size: (u32, u32),
    screen: Option<Screen>,
    resolved: wgpu::TextureView,
    accumulation: Option<shutter::Accumulation>,
}

struct DrawRecords {
    primitives: Vec<usize>,
    records: Vec<pipeline::Uniform>,
    screen_index: Option<usize>,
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
        model: &ModelFrame,
        camera: &Camera,
        part: Option<&str>,
    ) -> Result<DrawRecords, MediaError> {
        let requested = part
            .map(|key| {
                model
                    .scene
                    .screen_draw(key)
                    .ok_or_else(|| MediaError::Backend(format!("Missing model surface {key}")))
            })
            .transpose()?;
        let mut primitives = Vec::with_capacity(model.draws.len());
        let mut records = Vec::with_capacity(model.draws.len());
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
                screen_index = Some(records.len());
            }
            primitives.push(draw.primitive);
            records.push(uniform);
        }
        Ok(DrawRecords {
            primitives,
            records,
            screen_index,
        })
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
        let part = picture.as_ref().map(|p| p.0);
        let mut draw = picture.map(|p| p.1);
        let mut binding = None;
        let mut output = None;
        let key = TexturePoolKey {
            width,
            height,
            format: OUTPUT_FORMAT,
            drawn: true,
        };
        let mut emit = |pose: &ModelFrame, camera: Camera| -> Result<(), MediaError> {
            let records = Self::draw_records(pose, &camera, part)?;
            if records.records.is_empty() {
                return Ok(());
            }
            // Filtering can change the compacted screen index at every sample.
            // Only stage the nominal shot once, on the first pose that needs it.
            if records.screen_index.is_some()
                && let Some(render) = draw.take()
            {
                binding = Some(self.screen_binding(&render(staging)?));
            }
            let screen = records
                .screen_index
                .zip(binding.clone())
                .map(|(index, picture)| Screen { index, picture });
            let first = output.is_none();
            let view = output.get_or_insert_with(|| self.snapshot(key, staging, None).1);
            let (resolved, accumulation) = if model.exposure.is_some() {
                let previous = staging
                    .models
                    .iter()
                    .find(|pass| pass.accumulation.is_some() && pass.targets.size == size)
                    .map(|pass| pass.resolved.clone());
                let scratch = previous.unwrap_or_else(|| self.snapshot(key, staging, None).1);
                let step = self.accumulate_pose(&scratch, view, first);
                (scratch, Some(step))
            } else {
                (view.clone(), None)
            };
            self.stage_pose(
                pose,
                &camera,
                records,
                PoseOutput {
                    size,
                    screen,
                    resolved,
                    accumulation,
                },
                staging,
            )
        };
        if let Some(exposure) = &model.exposure {
            for sample in exposure.poses(model) {
                let (pose, motion) = sample?;
                emit(&pose, Camera::at(&pose, size, domain, motion)?)?;
            }
        } else {
            emit(model, Camera::new(model, size, domain)?)?;
        }
        Ok(output.unwrap_or_else(|| self.dummy_accumulator.0.clone()))
    }

    fn stage_pose(
        &self,
        model: &ModelFrame,
        camera: &Camera,
        draws: DrawRecords,
        output: PoseOutput,
        staging: &mut Staging<'_>,
    ) -> Result<(), MediaError> {
        let DrawRecords {
            primitives,
            records,
            ..
        } = draws;
        let PoseOutput {
            size,
            screen,
            resolved,
            accumulation,
        } = output;
        let device = &self.gpu.device;
        let (uniform_layout, material_layout) = self.model_pipelines.render(device);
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
        let floor = floor::stage(self, model, camera, staging.models)?;
        let bytes = bytemuck::cast_slice(&records);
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
        staging
            .sources
            .push(SourcePass::Model(staging.models.len()));
        staging.models.push(Pass {
            screen,
            floor,
            geometry,
            upload,
            targets,
            resolved,
            accumulation,
            primitives,
            uniforms,
            _staging: self.gpu.ledger.charge((), buffer.size()),
            _buffer: buffer,
        });
        Ok(())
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
            let offset = u32::try_from(index as u64 * STRIDE).expect("bounded model draws");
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
