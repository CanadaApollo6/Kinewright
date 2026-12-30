use std::cell::OnceCell;

use wgpu::{BindingResource, BufferUsages};

const ATLAS: u32 = 2048;
const QUAD_BYTES: usize = 80;
const GLYPH_BYTES: usize = 32;
const CLIP_BYTES: usize = 32;
const IMAGE_BYTES: usize = 64;

#[repr(C)]
pub(crate) struct Band {
    quad_end: u32,
    glyph_end: u32,
    program: u32,
}

pub(crate) struct Scene<'a> {
    pub bands: &'a [Band],
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub quads: &'a [u8],
    pub glyphs: &'a [u8],
    pub clips: &'a [u8],
    pub images: &'a [u8],
    pub atlas_y: u32,
    pub atlas_rows: &'a [u8],
}

struct Bindings {
    quads: wgpu::BindGroup,
    image: wgpu::BindGroup,
    glyphs: wgpu::BindGroup,
}

pub(crate) struct Painter {
    quad_pipeline: wgpu::RenderPipeline,
    image_pipeline: wgpu::RenderPipeline,
    glyph_pipeline: wgpu::RenderPipeline,
    image_layout: wgpu::BindGroupLayout,
    uniforms: wgpu::Buffer,
    target_px: wgpu::Buffer,
    quads: wgpu::Buffer,
    glyphs: wgpu::Buffer,
    clips: wgpu::Buffer,
    clip_bytes: u64,
    image: wgpu::Buffer,
    atlas: wgpu::TextureView,
    nearest: wgpu::Sampler,
    linear: wgpu::Sampler,
    bindings: OnceCell<Bindings>,
}

fn buffer(device: &wgpu::Device, usage: BufferUsages, size: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Blood UI"),
        size: size as u64,
        usage: usage | BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn entry(binding: u32, resource: BindingResource<'_>) -> wgpu::BindGroupEntry<'_> {
    wgpu::BindGroupEntry { binding, resource }
}

impl Painter {
    pub(crate) fn new(device: &wgpu::Device, target: wgpu::TextureFormat, shader: &str) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Blood UI"),
            source: wgpu::ShaderSource::Wgsl(shader.into()),
        });
        let pipeline = |vertex, fragment| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(vertex),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some(vertex),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(fragment),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: target,
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let image_pipeline = pipeline("image_vs", "image_fs");
        let atlas = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Blood glyph atlas"),
            size: wgpu::Extent3d {
                width: ATLAS,
                height: ATLAS,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        Self {
            quad_pipeline: pipeline("quad_vs", "quad_fs"),
            glyph_pipeline: pipeline("glyph_vs", "glyph_fs"),
            image_layout: image_pipeline.get_bind_group_layout(1),
            image_pipeline,
            uniforms: buffer(device, BufferUsages::UNIFORM, 16),
            target_px: buffer(device, BufferUsages::UNIFORM, 8),
            quads: buffer(device, BufferUsages::STORAGE, QUAD_BYTES * 256),
            glyphs: buffer(device, BufferUsages::STORAGE, GLYPH_BYTES * 1024),
            clips: buffer(device, BufferUsages::STORAGE, CLIP_BYTES * 64),
            clip_bytes: 0,
            image: buffer(device, BufferUsages::STORAGE, IMAGE_BYTES),
            atlas: atlas.create_view(&Default::default()),
            nearest: device.create_sampler(&Default::default()),
            linear: device.create_sampler(&wgpu::SamplerDescriptor {
                min_filter: wgpu::FilterMode::Linear,
                mag_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
            bindings: OnceCell::new(),
        }
    }

    fn bind(&self, device: &wgpu::Device) -> Bindings {
        let group = |pipeline: &wgpu::RenderPipeline, extra: &[wgpu::BindGroupEntry<'_>]| {
            let mut entries = Vec::with_capacity(3 + extra.len());
            entries.extend([
                entry(0, self.uniforms.as_entire_binding()),
                entry(3, self.clips.as_entire_binding()),
                entry(9, self.target_px.as_entire_binding()),
            ]);
            entries.extend_from_slice(extra);
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Blood frame"),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &entries,
            })
        };
        Bindings {
            quads: group(
                &self.quad_pipeline,
                &[entry(1, self.quads.as_entire_binding())],
            ),
            image: group(
                &self.image_pipeline,
                &[entry(5, self.image.as_entire_binding())],
            ),
            glyphs: group(
                &self.glyph_pipeline,
                &[
                    entry(2, self.glyphs.as_entire_binding()),
                    entry(6, BindingResource::TextureView(&self.atlas)),
                    entry(7, BindingResource::Sampler(&self.nearest)),
                ],
            ),
        }
    }

    pub(crate) fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        target: &wgpu::TextureView,
        scene: &Scene<'_>,
        program: Option<&wgpu::TextureView>,
    ) {
        let uniforms = [scene.width as f32, scene.height as f32, scene.scale, 0.0];
        let size = target.texture().size();
        let pixels = [size.width as f32, size.height as f32];
        queue.write_buffer(&self.uniforms, 0, bytemuck::bytes_of(&uniforms));
        queue.write_buffer(&self.target_px, 0, bytemuck::bytes_of(&pixels));
        for (storage, data, stride) in [
            (&mut self.quads, scene.quads, QUAD_BYTES),
            (&mut self.glyphs, scene.glyphs, GLYPH_BYTES),
            (&mut self.clips, scene.clips, CLIP_BYTES),
        ] {
            debug_assert!(data.len().is_multiple_of(stride));
            if data.len() as u64 > storage.size() {
                let capacity = (data.len() / stride).next_power_of_two();
                *storage = buffer(device, BufferUsages::STORAGE, capacity * stride);
                self.bindings.take();
            }
            if !data.is_empty() {
                queue.write_buffer(storage, 0, data);
            }
        }
        if !scene.images.is_empty() {
            queue.write_buffer(&self.image, 0, scene.images);
        }
        if !scene.atlas_rows.is_empty() {
            let mut dst = self.atlas.texture().as_image_copy();
            dst.origin.y = scene.atlas_y;
            queue.write_texture(
                dst,
                scene.atlas_rows,
                wgpu::TexelCopyBufferLayout {
                    bytes_per_row: Some(ATLAS),
                    ..Default::default()
                },
                wgpu::Extent3d {
                    width: ATLAS,
                    height: scene.atlas_rows.len() as u32 / ATLAS,
                    depth_or_array_layers: 1,
                },
            );
        }
        let bindings = self.bindings.get_or_init(|| self.bind(device));
        let mut encoder = device.create_command_encoder(&Default::default());
        let clip_bytes = scene.clips.len() as u64;
        if clip_bytes < self.clip_bytes {
            encoder.clear_buffer(&self.clips, clip_bytes, Some(self.clip_bytes - clip_bytes));
        }
        self.clip_bytes = clip_bytes;
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Blood UI"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            let (mut q, mut g) = (0, 0);
            for band in scene.bands {
                if band.quad_end > q {
                    pass.set_pipeline(&self.quad_pipeline);
                    pass.set_bind_group(0, &bindings.quads, &[]);
                    pass.draw(0..6, q..band.quad_end);
                    q = band.quad_end;
                }
                if let Some(view) = program.filter(|_| band.program != 0) {
                    let image = device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("Blood program"),
                        layout: &self.image_layout,
                        entries: &[
                            entry(0, BindingResource::TextureView(view)),
                            entry(1, BindingResource::Sampler(&self.linear)),
                        ],
                    });
                    pass.set_pipeline(&self.image_pipeline);
                    pass.set_bind_group(0, &bindings.image, &[]);
                    pass.set_bind_group(1, &image, &[]);
                    pass.draw(0..6, 0..1);
                }
                if band.glyph_end > g {
                    pass.set_pipeline(&self.glyph_pipeline);
                    pass.set_bind_group(0, &bindings.glyphs, &[]);
                    pass.draw(0..6, g..band.glyph_end);
                    g = band.glyph_end;
                }
            }
        }
        queue.submit([encoder.finish()]);
    }
}
