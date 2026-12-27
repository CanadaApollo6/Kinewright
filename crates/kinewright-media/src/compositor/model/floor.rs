use std::sync::{Arc, OnceLock};

use super::{Camera, Compositor, HeldTexture, Ledgered, MediaError, ModelFrame};
use pipeline::Graphics;
use projection::{BoundsCache, Plane};

mod pipeline;
mod projection;

const SIDE: u16 = 1024;
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R8Unorm;

#[derive(Default)]
pub(super) struct Pipelines {
    bounds: BoundsCache,
    graphics: OnceLock<Arc<Graphics>>,
}

struct Target {
    _texture: HeldTexture,
    view: wgpu::TextureView,
    sample: wgpu::BindGroup,
}

impl Target {
    fn new(compositor: &Compositor, graphics: &Graphics) -> Arc<Self> {
        let gpu = &compositor.gpu;
        let texture = gpu.charge_texture(gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Floor mask"),
            size: wgpu::Extent3d {
                width: u32::from(SIDE),
                height: u32::from(SIDE),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        }));
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let sample = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Floor mask"),
            layout: &graphics.image,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&compositor.sampler),
                },
            ],
        });
        Arc::new(Self {
            _texture: texture,
            view,
            sample,
        })
    }

    fn clear<'a>(
        &self,
        encoder: &'a mut wgpu::CommandEncoder,
        label: &str,
    ) -> wgpu::RenderPass<'a> {
        encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some(label),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &self.view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        })
    }
}

pub(super) struct Pass {
    graphics: Arc<Graphics>,
    mask: Arc<Target>,
    scratch: Option<Arc<Target>>,
    _parameters: Ledgered<wgpu::Buffer>,
    _staging: Ledgered<()>,
    uniforms: wgpu::BindGroup,
}

pub(super) struct Receiver {
    parameters: projection::Parameters,
    soft: bool,
}

pub(super) fn receiver(
    compositor: &Compositor,
    model: &ModelFrame,
    camera: &Camera,
) -> Option<Receiver> {
    let plane = Plane::new(model, camera)?;
    let cache = compositor
        .model_pipelines
        .floor
        .get_or_init(Pipelines::default);
    Some(Receiver {
        parameters: plane.parameters(model, camera, &cache.bounds)?,
        soft: plane.sigma > 0.,
    })
}

pub(super) fn check_size(compositor: &Compositor) -> Result<(), MediaError> {
    if u32::from(SIDE) > compositor.gpu.device.limits().max_texture_dimension_2d {
        return Err(MediaError::Backend(
            "Model floor exceeds device limits".into(),
        ));
    }
    Ok(())
}

pub(super) fn stage(compositor: &Compositor, receiver: &Receiver, earlier: &[super::Pass]) -> Pass {
    let cache = compositor
        .model_pipelines
        .floor
        .get_or_init(Pipelines::default);
    let gpu = &compositor.gpu;
    let graphics = cache
        .graphics
        .get_or_init(|| Arc::new(Graphics::new(compositor)));
    // A model consumes its own mask before the next model starts.
    let mut floors = earlier.iter().filter_map(|pass| pass.floor.as_ref());
    let target = || Target::new(compositor, graphics);
    let mask = floors
        .clone()
        .next()
        .map_or_else(target, |p| p.mask.clone());
    let scratch = receiver.soft.then(|| {
        floors
            .find_map(|p| p.scratch.clone())
            .unwrap_or_else(target)
    });
    let bytes = bytemuck::bytes_of(&receiver.parameters);
    let buffer = gpu.charge_buffer(gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Floor parameters"),
        size: bytes.len() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    }));
    gpu.queue.write_buffer(&buffer, 0, bytes);
    let uniforms = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Floor parameters"),
        layout: &graphics.parameters,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: buffer.as_entire_binding(),
        }],
    });
    Pass {
        graphics: Arc::clone(graphics),
        mask,
        scratch,
        _staging: gpu.ledger.charge((), buffer.size()),
        _parameters: buffer,
        uniforms,
    }
}

impl Pass {
    pub(super) fn encode(&self, encoder: &mut wgpu::CommandEncoder, model: &super::Pass) {
        {
            let mut pass = self.mask.clear(encoder, "Project model onto floor");
            pass.set_pipeline(&self.graphics.cast);
            pass.set_bind_group(2, &self.uniforms, &[]);
            for (index, &primitive) in model.primitives.iter().enumerate() {
                let offset = model.offset(index);
                pass.set_bind_group(0, &model.uniforms, &[offset]);
                model.geometry.draw(&mut pass, primitive);
            }
        }
        if let Some(scratch) = &self.scratch {
            for (source, target, pipeline) in [
                (&self.mask, scratch, &self.graphics.horizontal),
                (scratch, &self.mask, &self.graphics.vertical),
            ] {
                let mut pass = target.clear(encoder, "Soften floor shadow");
                self.quad(&mut pass, pipeline, source);
            }
        }
    }

    pub(super) fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        self.quad(pass, &self.graphics.receive, &self.mask);
    }

    fn quad(
        &self,
        pass: &mut wgpu::RenderPass<'_>,
        pipeline: &wgpu::RenderPipeline,
        source: &Target,
    ) {
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &self.uniforms, &[]);
        pass.set_bind_group(1, &source.sample, &[]);
        pass.draw(0..6, 0..1);
    }
}
