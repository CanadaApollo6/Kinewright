use std::{
    collections::VecDeque,
    num::NonZeroU64,
    sync::{Arc, PoisonError},
    time::Instant,
};

use kinewright_core::MediaError;

use super::{
    Compositor, FrameResources, GpuContext, HeldTexture, Ledgered, OUTPUT_FORMAT, RESIDENT_EXPIRY,
    Staging, TEXTURE_POOL_MAX_BYTES, TexturePoolKey,
};
use crate::{color_pipeline::GradeDomain, model::ModelFrame};
use geometry::{Geometry, Upload};
use pipeline::{Camera, DEPTH, SAMPLES, STRIDE};

mod geometry;
mod pipeline;
#[cfg(test)]
mod tests;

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
            self.scenes
                .retain(|(_, scene)| !scene.source.ptr_eq(&pass.geometry.source));
            self.scenes.push_back((now, pass.geometry.clone()));
            while self.scenes.len() > MAX_SCENES
                || self.scenes.iter().map(|(_, g)| g.bytes()).sum::<u64>() > MAX_GEOMETRY_BYTES
            {
                self.scenes.pop_front();
            }
            if pass.targets.bytes() <= TEXTURE_POOL_MAX_BYTES {
                self.targets = Some((now, pass.targets.clone()));
            }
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
    geometry: Arc<Geometry>,
    upload: Option<Upload>,
    targets: Arc<Targets>,
    resolved: wgpu::TextureView,
    primitives: Vec<usize>,
    uniforms: wgpu::BindGroup,
    _buffer: Ledgered<wgpu::Buffer>,
    _staging: Ledgered<()>,
}

impl Compositor {
    pub(super) fn stage_model(
        &self,
        model: &ModelFrame,
        size: (u32, u32),
        domain: GradeDomain,
        staging: &mut Staging<'_>,
    ) -> Result<wgpu::TextureView, MediaError> {
        let (width, height) = size;
        if width.min(height) == 0
            || width.max(height) > self.gpu.device.limits().max_texture_dimension_2d
        {
            return Err(MediaError::Backend("Invalid model layer size".into()));
        }
        let camera = Camera::new(model.look, size, domain);
        let (primitives, records): (Vec<_>, Vec<_>) = model
            .draws
            .iter()
            .filter_map(|draw| {
                let material = &model.scene.primitives[draw.primitive].material;
                camera
                    .uniform(draw.transform, draw.mirrored, material)
                    .map(|u| (draw.primitive, u))
            })
            .unzip();
        if records.is_empty() {
            return Ok(self.dummy_accumulator.0.clone());
        }
        let device = &self.gpu.device;
        let pipeline = self.model_pipeline.get_or_init(|| pipeline::create(device));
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
            let (scene, upload) =
                Geometry::stage(self, &model.scene, &pipeline.get_bind_group_layout(1))?;
            (scene, Some(upload))
        };
        let targets = targets.unwrap_or_else(|| Arc::new(Targets::new(&self.gpu, size)));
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
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &buffer,
                    offset: 0,
                    size: NonZeroU64::new(STRIDE),
                }),
            }],
        });
        let key = TexturePoolKey {
            width,
            height,
            format: OUTPUT_FORMAT,
            drawn: true,
        };
        let (_, view) = self.snapshot(key, staging, None);
        self.gpu.queue.write_buffer(&buffer, 0, bytes);
        staging.models.push(Pass {
            geometry,
            upload,
            targets,
            resolved: view.clone(),
            primitives,
            uniforms,
            _staging: self.gpu.ledger.charge((), buffer.size()),
            _buffer: buffer,
        });
        Ok(view)
    }

    pub(super) fn encode_models(&self, encoder: &mut wgpu::CommandEncoder, frame: &FrameResources) {
        for model in &frame.models {
            if let Some(upload) = &model.upload {
                model.geometry.upload(upload, encoder);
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
            pass.set_pipeline(self.model_pipeline.get().expect("staged model"));
            for (index, &primitive) in model.primitives.iter().enumerate() {
                let offset = u32::try_from(index as u64 * STRIDE).expect("bounded model draws");
                pass.set_bind_group(0, &model.uniforms, &[offset]);
                model.geometry.draw(&mut pass, primitive);
            }
        }
    }
}
