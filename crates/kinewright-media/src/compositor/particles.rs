use std::num::NonZeroU64;

use kinewright_core::{MediaError, ParticleLook, ParticlePreset, Rational, TimeCode};

use super::{
    Compositor, CompositorInput, CompositorLayer, FrameResources, OUTPUT_FORMAT, Staging,
    TexturePoolKey,
};
use crate::color_pipeline::{GradeDomain, decode_srgb};

mod motion;
mod tiles;

#[cfg(test)]
mod tests;

const HEADER: u64 = size_of::<[u32; 4]>() as u64;
const STRIDE: u64 = size_of::<motion::Instance>() as u64;
const BATCH_BYTES: u64 = tiles::BATCH as u64 * STRIDE;
const _: () =
    assert!(HEADER + BATCH_BYTES <= super::COMPOSITOR_REQUIRED_STORAGE_BUFFER_BINDING_SIZE);
const _: () = assert!(BATCH_BYTES.is_multiple_of(256));

pub(super) struct Draw {
    target: wgpu::TextureView,
    upload: usize,
    vertices: usize,
    count: u32,
    tiles: Vec<u32>,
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
        let tiles = tiles::bin(&instances, width, height);
        let header = [width, height, shape, tiles.edge];
        let records = bytemuck::cast_slice::<_, u8>(&instances);
        let masks = bytemuck::cast_slice::<_, u8>(&tiles.instances);
        let size = HEADER + records.len() as u64 + masks.len() as u64;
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
            let split = size_of_val(&header) + records.len();
            mapped
                .slice(size_of_val(&header)..split)
                .copy_from_slice(records);
            if !masks.is_empty() {
                mapped.slice(split..).copy_from_slice(masks);
            }
        }
        upload.unmap();
        let vertices = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Kinewright particle field and instances"),
            size,
            usage: wgpu::BufferUsages::COPY_DST
                | wgpu::BufferUsages::UNIFORM
                | wgpu::BufferUsages::VERTEX
                | wgpu::BufferUsages::STORAGE,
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
            tiles: tiles.counts,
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
            let upload = &frame.buffers[draw.upload];
            let vertices = &frame.buffers[draw.vertices];
            encoder.copy_buffer_to_buffer(upload, 0, vertices, 0, upload.size());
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
            draw.encode(self, &mut pass, vertices);
        }
    }
}

impl Draw {
    fn encode(
        &self,
        compositor: &Compositor,
        pass: &mut wgpu::RenderPass<'_>,
        buffer: &wgpu::Buffer,
    ) {
        let device = &compositor.gpu.device;
        let tiled = !self.tiles.is_empty();
        let pipeline = if tiled {
            &compositor.particle_tile_pipeline
        } else {
            &compositor.particle_pipeline
        }
        .get_or_init(|| pipeline(device, tiled));
        pass.set_pipeline(pipeline);
        let binding = |binding, offset, len| wgpu::BindGroupEntry {
            binding,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer,
                offset,
                size: NonZeroU64::new(len),
            }),
        };
        let group = |entries: &[wgpu::BindGroupEntry<'_>]| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Kinewright particle field"),
                layout: &pipeline.get_bind_group_layout(0),
                entries,
            })
        };
        if !tiled {
            let field = group(&[binding(0, 0, HEADER)]);
            pass.set_bind_group(0, &field, &[]);
            pass.set_vertex_buffer(0, buffer.slice(HEADER..));
            pass.draw(0..4, 0..self.count);
            return;
        }

        let end = HEADER + u64::from(self.count) * STRIDE;
        pass.set_vertex_buffer(0, buffer.slice(end..));
        let mut start = 0;
        for (index, &count) in self.tiles.iter().enumerate() {
            if count == 0 {
                continue;
            }
            let offset = index as u64 * BATCH_BYTES;
            let length = (end - offset).min(HEADER + BATCH_BYTES);
            let field = group(&[binding(0, 0, HEADER), binding(1, offset, length)]);
            pass.set_bind_group(0, &field, &[]);
            pass.draw(0..4, start..start + count);
            start += count;
        }
    }
}

fn pipeline(device: &wgpu::Device, tiled: bool) -> wgpu::RenderPipeline {
    let (vertex, fragment, stride, attributes): (_, _, _, &[wgpu::VertexAttribute]) = if tiled {
        (
            "tile_vertex",
            "tile_fragment",
            size_of::<tiles::Tile>(),
            &wgpu::vertex_attr_array![0 => Uint32x2, 1 => Uint32x4, 2 => Uint32x4, 3 => Uint32x4, 4 => Uint32x4],
        )
    } else {
        (
            "vertex_main",
            "fragment_main",
            size_of::<motion::Instance>(),
            &wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2, 2 => Float32x2, 3 => Float32x4],
        )
    };
    let shader = device.create_shader_module(wgpu::include_wgsl!("particles.wgsl"));
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("Kinewright particle billboards"),
        layout: None,
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some(vertex),
            buffers: &[wgpu::VertexBufferLayout {
                array_stride: stride as u64,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes,
            }],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some(fragment),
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
