use std::{
    collections::HashMap,
    sync::{Arc, Weak},
};

use kinewright_core::MediaError;

use super::super::{Compositor, GpuContext, HeldTexture, Ledgered};
use crate::model::{Material, Scene, Texture, Wrap};

struct Image {
    texture: HeldTexture,
    color: wgpu::TextureView,
    linear: wgpu::TextureView,
}

struct Mesh {
    start: u64,
    indices: u64,
    count: u32,
    material: wgpu::BindGroup,
}

pub(super) struct Geometry {
    pub(super) source: Weak<Scene>,
    buffer: Ledgered<wgpu::Buffer>,
    meshes: Vec<Mesh>,
    images: Vec<Image>,
}

pub(super) struct Upload {
    mesh: Ledgered<wgpu::Buffer>,
    images: Vec<(Ledgered<wgpu::Buffer>, u32)>,
}

impl Geometry {
    pub(super) fn matches(&self, scene: &Arc<Scene>) -> bool {
        self.source.as_ptr() == Arc::as_ptr(scene)
    }

    pub(super) fn bytes(&self) -> u64 {
        self.buffer.size() + self.images.iter().map(|i| i.texture.1).sum::<u64>()
    }

    pub(super) fn stage(
        compositor: &Compositor,
        scene: &Arc<Scene>,
        layout: &wgpu::BindGroupLayout,
    ) -> Result<(Arc<Self>, Upload), MediaError> {
        let gpu = &compositor.gpu;
        let limits = gpu.device.limits();
        let size = scene
            .primitives
            .iter()
            .map(|p| {
                size_of_val(p.vertices.as_slice()) as u64 + size_of_val(p.indices.as_slice()) as u64
            })
            .sum::<u64>();
        if size == 0
            || size > limits.max_buffer_size
            || scene
                .images
                .iter()
                .any(|i| i.width().max(i.height()) > limits.max_texture_dimension_2d)
        {
            return Err(MediaError::Backend("Model exceeds device limits".into()));
        }

        let mut images = Vec::new();
        let mut rows = Vec::new();
        for image in &scene.images {
            let (width, height) = image.dimensions();
            images.push(Image::new(gpu, width, height));
            rows.push(compositor.staging_rows(
                "Model texture upload",
                (width * 4, height),
                image.as_raw().chunks_exact(width as usize * 4),
            ));
        }
        let mesh = gpu.charge_buffer(gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Model geometry upload"),
            size,
            usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: true,
        }));
        let mut meshes = Vec::with_capacity(scene.primitives.len());
        {
            let mut materials = Materials {
                compositor,
                images: &images,
                layout,
                samplers: HashMap::new(),
            };
            let mut mapped = mesh.get_mapped_range_mut(..);
            let mut offset = 0;
            for primitive in &scene.primitives {
                let start = offset;
                let vertices = bytemuck::cast_slice(&primitive.vertices);
                let indices = bytemuck::cast_slice(&primitive.indices);
                let split = offset + vertices.len();
                mapped.slice(offset..split).copy_from_slice(vertices);
                offset = split + indices.len();
                mapped.slice(split..offset).copy_from_slice(indices);
                meshes.push(Mesh {
                    start: start as u64,
                    indices: split as u64,
                    count: u32::try_from(primitive.indices.len())
                        .expect("bounded model index count"),
                    material: materials.bind(&primitive.material),
                });
            }
        }
        mesh.unmap();
        let buffer = gpu.charge_buffer(gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Model vertices and indices"),
            size,
            usage: wgpu::BufferUsages::COPY_DST
                | wgpu::BufferUsages::VERTEX
                | wgpu::BufferUsages::INDEX,
            mapped_at_creation: false,
        }));
        let geometry = Self {
            source: Arc::downgrade(scene),
            buffer,
            meshes,
            images,
        };
        Ok((Arc::new(geometry), Upload { mesh, images: rows }))
    }

    pub(super) fn upload(&self, upload: &Upload, encoder: &mut wgpu::CommandEncoder) {
        encoder.copy_buffer_to_buffer(&upload.mesh, 0, &self.buffer, 0, self.buffer.size());
        for ((buffer, pitch), image) in upload.images.iter().zip(&self.images) {
            encoder.copy_buffer_to_texture(
                wgpu::TexelCopyBufferInfo {
                    buffer,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(*pitch),
                        rows_per_image: None,
                    },
                },
                image.texture.as_image_copy(),
                image.texture.size(),
            );
        }
    }

    pub(super) fn draw(&self, pass: &mut wgpu::RenderPass<'_>, primitive: usize) {
        let mesh = &self.meshes[primitive];
        pass.set_bind_group(1, &mesh.material, &[]);
        pass.set_vertex_buffer(0, self.buffer.slice(mesh.start..mesh.indices));
        pass.set_index_buffer(self.buffer.slice(mesh.indices..), wgpu::IndexFormat::Uint32);
        pass.draw_indexed(0..mesh.count, 0, 0..1);
    }
}

impl Image {
    fn new(gpu: &GpuContext, width: u32, height: u32) -> Self {
        let srgb = wgpu::TextureFormat::Rgba8UnormSrgb;
        let texture = gpu.charge_texture(gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Model material image"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[srgb],
        }));
        Self {
            color: texture.create_view(&wgpu::TextureViewDescriptor {
                format: Some(srgb),
                ..wgpu::TextureViewDescriptor::default()
            }),
            linear: texture.create_view(&wgpu::TextureViewDescriptor::default()),
            texture,
        }
    }
}

struct Materials<'a> {
    compositor: &'a Compositor,
    images: &'a [Image],
    layout: &'a wgpu::BindGroupLayout,
    samplers: HashMap<(wgpu::AddressMode, wgpu::AddressMode, bool), wgpu::Sampler>,
}

fn address(wrap: Wrap) -> wgpu::AddressMode {
    match wrap {
        Wrap::Repeat => wgpu::AddressMode::Repeat,
        Wrap::Mirror => wgpu::AddressMode::MirrorRepeat,
        Wrap::Clamp => wgpu::AddressMode::ClampToEdge,
    }
}

impl Materials<'_> {
    fn bind(&mut self, material: &Material) -> wgpu::BindGroup {
        let maps = [
            (material.color_map, true),
            (material.metallic_roughness_map, false),
            (material.normal_map, false),
            (material.emissive_map, true),
            (material.occlusion_map, false),
        ]
        .map(|(map, srgb)| self.map(map, srgb));
        let entries = std::array::from_fn::<_, 10, _>(|i| {
            let (view, sampler) = &maps[i / 2];
            let resource = if i.is_multiple_of(2) {
                wgpu::BindingResource::TextureView(view)
            } else {
                wgpu::BindingResource::Sampler(sampler)
            };
            wgpu::BindGroupEntry {
                binding: u32::try_from(i).unwrap(),
                resource,
            }
        });
        self.compositor
            .gpu
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Model material"),
                layout: self.layout,
                entries: &entries,
            })
    }

    fn map(&mut self, map: Option<Texture>, srgb: bool) -> (wgpu::TextureView, wgpu::Sampler) {
        let Some(map) = map else {
            return (
                self.compositor.dummy_accumulator.0.clone(),
                self.compositor.sampler.clone(),
            );
        };
        let image = &self.images[map.image];
        let view = if srgb { &image.color } else { &image.linear };
        let u = address(map.wrap_s);
        let v = address(map.wrap_t);
        let sampler = self.samplers.entry((u, v, map.nearest)).or_insert_with(|| {
            let filter = if map.nearest {
                wgpu::FilterMode::Nearest
            } else {
                wgpu::FilterMode::Linear
            };
            self.compositor
                .gpu
                .device
                .create_sampler(&wgpu::SamplerDescriptor {
                    address_mode_u: u,
                    address_mode_v: v,
                    mag_filter: filter,
                    min_filter: filter,
                    ..wgpu::SamplerDescriptor::default()
                })
        });
        (view.clone(), sampler.clone())
    }
}
