use std::num::NonZeroU64;

use kinewright_core::{MediaError, ParticleLook, ParticlePreset, Rational, TimeCode};

use super::{
    Compositor, CompositorInput, CompositorLayer, FrameResources, OUTPUT_FORMAT, Staging,
    TexturePoolKey,
};
use crate::color_pipeline::{GradeDomain, decode_srgb};

mod motion;

#[cfg(test)]
mod tests;

const HEADER: u64 = size_of::<[u32; 4]>() as u64;

pub(super) struct Draw {
    target: wgpu::TextureView,
    upload: usize,
    vertices: usize,
    count: u32,
}

impl Compositor {
    pub(super) fn stage_particles<F: CompositorInput>(
        &self,
        layer: &CompositorLayer<'_, F>,
        (preset, at, fps): (ParticlePreset, TimeCode, Rational),
        domain: GradeDomain,
        staging: &mut Staging<'_>,
    ) -> Result<wgpu::TextureView, MediaError> {
        let (width, height) = (layer.frame.width(), layer.frame.height());
        let look = ParticleLook::of(layer.effects);
        let mut instances = motion::instances(preset, look, at, fps, (width, height))?;
        if instances.is_empty() {
            return Ok(self.dummy_accumulator.0.clone());
        }
        for instance in &mut instances {
            let [r, g, b, alpha] = instance.tint;
            let [r, g, b] = domain.insert_graphic([r, g, b].map(decode_srgb))?;
            instance.tint = [r, g, b, alpha];
        }
        let shape = match preset {
            ParticlePreset::Dust | ParticlePreset::Snow | ParticlePreset::Embers => 0,
            ParticlePreset::Sparks => 1,
            ParticlePreset::Confetti => 2,
        };
        let header = [width, height, shape, 0];
        let records = bytemuck::cast_slice::<_, u8>(&instances);
        let size = HEADER + records.len() as u64;
        let upload = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Kinewright particle staging"),
            size,
            usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: true,
        });
        {
            let mut mapped = upload.get_mapped_range_mut(..);
            mapped
                .slice(..size_of_val(&header))
                .copy_from_slice(bytemuck::bytes_of(&header));
            mapped
                .slice(size_of_val(&header)..)
                .copy_from_slice(records);
        }
        upload.unmap();
        let vertices = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Kinewright particle field and instances"),
            size,
            usage: wgpu::BufferUsages::COPY_DST
                | wgpu::BufferUsages::UNIFORM
                | wgpu::BufferUsages::VERTEX,
            mapped_at_creation: false,
        });
        let key = TexturePoolKey {
            width,
            height,
            format: OUTPUT_FORMAT,
            drawn: true,
        };
        let (_, view) = self.snapshot(key, staging, None);
        let draw = Draw {
            target: view.clone(),
            upload: staging.buffers.len(),
            vertices: staging.buffers.len() + 1,
            count: u32::try_from(instances.len()).expect("at most 4096 particles"),
        };
        staging.buffers.push(self.gpu.charge_buffer(upload));
        staging.buffers.push(self.gpu.charge_buffer(vertices));
        staging.particles.push(draw);
        Ok(view)
    }

    pub(super) fn encode_particles(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        frame: &FrameResources,
    ) {
        for draw in &frame.particles {
            let device = &self.gpu.device;
            let pipeline = self.particle_pipeline.get_or_init(|| pipeline(device));
            let upload = &frame.buffers[draw.upload];
            let vertices = &frame.buffers[draw.vertices];
            encoder.copy_buffer_to_buffer(upload, 0, vertices, 0, upload.size());
            let field = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Kinewright particle field"),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: vertices,
                        offset: 0,
                        size: NonZeroU64::new(HEADER),
                    }),
                }],
            });
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Kinewright particle layer"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &draw.target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &field, &[]);
            pass.set_vertex_buffer(0, vertices.slice(HEADER..));
            pass.draw(0..4, 0..draw.count);
        }
    }
}

fn pipeline(device: &wgpu::Device) -> wgpu::RenderPipeline {
    let shader = device.create_shader_module(wgpu::include_wgsl!("particles.wgsl"));
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("Kinewright particle billboards"),
        layout: None,
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vertex_main"),
            buffers: &[wgpu::VertexBufferLayout {
                array_stride: size_of::<motion::Instance>() as u64,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &wgpu::vertex_attr_array![
                    0 => Float32x2, 1 => Float32x2, 2 => Float32x2, 3 => Float32x4
                ],
            }],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fragment_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format: OUTPUT_FORMAT,
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleStrip,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}
