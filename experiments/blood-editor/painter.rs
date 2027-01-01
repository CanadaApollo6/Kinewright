use std::cell::OnceCell;

use wgpu::{BindingResource, BufferUsages, TextureUsages};

use crate::monitors::CAMERA_COUNT;

pub(crate) type Views<'a> = [Option<&'a wgpu::TextureView>; 1 + CAMERA_COUNT];

const ATLAS: u32 = 2048;
const QUAD_BYTES: usize = 80;
const GLYPH_BYTES: usize = 32;
const CLIP_BYTES: usize = 32;
const IMAGE_BYTES: usize = 64;
const QUAD_SHADOW_OFFSET: usize = 72;
const UNSHADOWED_PAD: f32 = 2.0;
const IMAGE_FLAGS_OFFSET: usize = 60;
const INDEXED_CLIP: u8 = 32;
const GLYPH_CLIP_OFFSET: usize = 28;

#[repr(C)]
pub(crate) struct Band {
    quad_end: u32,
    glyph_end: u32,
    slot: u32,
    instance: u32,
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

#[derive(Clone, Copy)]
struct Bounds {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

impl Bounds {
    fn rect(data: &[u8]) -> Option<Self> {
        let [x, y, w, h] = bytemuck::pod_read_unaligned::<[f32; 4]>(data.get(..16)?);
        (w > 0.0
            && h > 0.0
            && x.is_finite()
            && y.is_finite()
            && (x + w).is_finite()
            && (y + h).is_finite())
        .then_some(Self {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        })
    }

    fn outside(self, clip: &[u8]) -> bool {
        Self::rect(clip).is_some_and(|other| {
            other.right < self.left
                || other.bottom < self.top
                || other.left > self.right
                || other.top > self.bottom
        })
    }
}

impl Scene<'_> {
    pub(crate) fn has_program(&self) -> bool {
        self.bands.iter().any(|band| band.slot == 1)
    }

    fn timeline_is_separate(&self, first: &Band, second: &Band) -> bool {
        let mut region = Bounds {
            left: f32::INFINITY,
            top: f32::INFINITY,
            right: f32::NEG_INFINITY,
            bottom: f32::NEG_INFINITY,
        };
        let start = first.quad_end as usize * QUAD_BYTES;
        let end = second.quad_end as usize * QUAD_BYTES;
        for quad in self.quads[start..end].as_chunks::<QUAD_BYTES>().0 {
            let Some(rect) = Bounds::rect(quad) else {
                return false;
            };
            if quad[QUAD_SHADOW_OFFSET..] != [0; 8] {
                return false;
            }
            region.left = region.left.min(rect.left - UNSHADOWED_PAD);
            region.top = region.top.min(rect.top - UNSHADOWED_PAD);
            region.right = region.right.max(rect.right + UNSHADOWED_PAD);
            region.bottom = region.bottom.max(rect.bottom + UNSHADOWED_PAD);
        }
        if first.slot != 0 {
            let image = &self.images[first.instance as usize * IMAGE_BYTES..];
            if image[IMAGE_FLAGS_OFFSET] & INDEXED_CLIP != 0 || !region.outside(&image[16..]) {
                return false;
            }
        }
        self.glyphs[..first.glyph_end as usize * GLYPH_BYTES]
            .as_chunks::<GLYPH_BYTES>()
            .0
            .iter()
            .all(|glyph| {
                let slot =
                    u16::from_le_bytes([glyph[GLYPH_CLIP_OFFSET], glyph[GLYPH_CLIP_OFFSET + 1]])
                        as usize;
                self.clips
                    .get(slot * CLIP_BYTES..)
                    .is_some_and(|clip| region.outside(clip))
            })
    }
}

struct Panels {
    view: wgpu::TextureView,
    inputs: PanelInputs,
}

#[derive(Default)]
struct PanelInputs {
    viewport: (u32, u32, u32),
    cached: u32,
    quads: Vec<u8>,
    clips: Vec<u8>,
}

impl PanelInputs {
    fn changed(&mut self, scene: &Scene<'_>, first: u32) -> bool {
        let viewport = (scene.width, scene.height, scene.scale.to_bits());
        let limit = match scene.bands {
            [a, b, ..] if b.quad_end > first && scene.timeline_is_separate(a, b) => b.quad_end,
            _ => first,
        };
        let quads = &scene.quads[..limit as usize * QUAD_BYTES];
        let common = self
            .quads
            .as_chunks::<QUAD_BYTES>()
            .0
            .iter()
            .zip(quads.as_chunks::<QUAD_BYTES>().0)
            .take_while(|(old, new)| old == new)
            .count() as u32;
        let count = if self.quads == quads {
            self.cached.max(first)
        } else {
            common.max(first)
        };
        let redraw = self.viewport != viewport
            || self.clips != scene.clips
            || self.cached != count
            || common < count;
        self.cached = count;
        self.viewport = viewport;
        quads.clone_into(&mut self.quads);
        if redraw {
            scene.clips.clone_into(&mut self.clips);
        }
        redraw
    }
}

impl Panels {
    fn new(device: &wgpu::Device, target: &wgpu::Texture) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Blood panels"),
            size: target.size(),
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: target.format(),
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        Self {
            view: texture.create_view(&Default::default()),
            inputs: PanelInputs::default(),
        }
    }
}

fn render_pass<'a>(
    encoder: &'a mut wgpu::CommandEncoder,
    target: &wgpu::TextureView,
    load: wgpu::LoadOp<wgpu::Color>,
) -> wgpu::RenderPass<'a> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("Blood UI"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: target,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load,
                store: wgpu::StoreOp::Store,
            },
        })],
        ..Default::default()
    })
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
    panels: Option<Panels>,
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
            image: buffer(
                device,
                BufferUsages::STORAGE,
                IMAGE_BYTES * (1 + CAMERA_COUNT),
            ),
            atlas: atlas.create_view(&Default::default()),
            nearest: device.create_sampler(&Default::default()),
            linear: device.create_sampler(&wgpu::SamplerDescriptor {
                min_filter: wgpu::FilterMode::Linear,
                mag_filter: wgpu::FilterMode::Linear,
                ..Default::default()
            }),
            bindings: OnceCell::new(),
            panels: None,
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
        views: &Views<'_>,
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
        let clear = wgpu::LoadOp::Clear(wgpu::Color::BLACK);
        let mut q = 0;
        if self
            .panels
            .as_ref()
            .is_some_and(|p| p.view.texture().size() != size)
        {
            self.panels = None;
        }
        let first = scene.bands.first().map_or(0, |band| band.quad_end);
        if first > 0
            && target.texture().usage().contains(TextureUsages::COPY_DST)
            && size.width.saturating_mul(size.height) <= 4096 * 2160
        {
            let panels = self
                .panels
                .get_or_insert_with(|| Panels::new(device, target.texture()));
            let redraw = panels.inputs.changed(scene, first);
            q = panels.inputs.cached;
            if redraw {
                let mut pass = render_pass(&mut encoder, &panels.view, clear);
                pass.set_pipeline(&self.quad_pipeline);
                pass.set_bind_group(0, &bindings.quads, &[]);
                pass.draw(0..6, 0..q);
            }
            encoder.copy_texture_to_texture(
                panels.view.texture().as_image_copy(),
                target.texture().as_image_copy(),
                size,
            );
        }
        {
            let mut pass = render_pass(
                &mut encoder,
                target,
                if q == 0 { clear } else { wgpu::LoadOp::Load },
            );
            let mut g = 0;
            for band in scene.bands {
                if band.quad_end > q {
                    pass.set_pipeline(&self.quad_pipeline);
                    pass.set_bind_group(0, &bindings.quads, &[]);
                    pass.draw(0..6, q..band.quad_end);
                    q = band.quad_end;
                }
                if band.slot != 0
                    && let Some(view) = views[(band.slot - 1) as usize]
                {
                    let image = device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("Blood image"),
                        layout: &self.image_layout,
                        entries: &[
                            entry(0, BindingResource::TextureView(view)),
                            entry(1, BindingResource::Sampler(&self.linear)),
                        ],
                    });
                    pass.set_pipeline(&self.image_pipeline);
                    pass.set_bind_group(0, &bindings.image, &[]);
                    pass.set_bind_group(1, &image, &[]);
                    pass.draw(0..6, band.instance..band.instance + 1);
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

#[test]
fn panels_ignore_later_drawing_and_refresh_on_clip_or_view_changes() {
    let mut inputs = PanelInputs::default();
    let mut scene = Scene {
        bands: &[],
        width: 960,
        height: 640,
        scale: 1.0,
        quads: &[0; 2 * QUAD_BYTES],
        glyphs: &[],
        clips: &[0; CLIP_BYTES],
        images: &[],
        atlas_y: 0,
        atlas_rows: &[],
    };
    assert!(inputs.changed(&scene, 1));
    let mut moved = [0; 2 * QUAD_BYTES];
    moved[QUAD_BYTES] = 1;
    scene.quads = &moved;
    scene.glyphs = &[1; GLYPH_BYTES];
    scene.images = &[1; IMAGE_BYTES];
    assert!(!inputs.changed(&scene, 1));
    scene.quads = &[1; 2 * QUAD_BYTES];
    assert!(inputs.changed(&scene, 1));
    assert!(inputs.changed(&scene, 2));
    scene.clips = &[];
    assert!(inputs.changed(&scene, 2));
    scene.width /= 2;
    assert!(inputs.changed(&scene, 2));
    scene.scale = 2.0;
    assert!(inputs.changed(&scene, 2));
    assert!(!inputs.changed(&scene, 2));
}

#[test]
fn timeline_cache_stops_at_motion_and_respects_earlier_draws() {
    let first = Band {
        quad_end: 1,
        glyph_end: 1,
        slot: 1,
        instance: 0,
    };
    let second = Band {
        quad_end: 3,
        glyph_end: 1,
        slot: 0,
        instance: 0,
    };
    let mut quads = [0; 3 * QUAD_BYTES];
    let track = [64.0_f32, 300.0, 500.0, 100.0];
    for quad in &mut quads.as_chunks_mut::<QUAD_BYTES>().0[1..] {
        quad[..16].copy_from_slice(bytemuck::bytes_of(&track));
    }
    let mut image = [0; IMAGE_BYTES];
    image[16..32].copy_from_slice(bytemuck::bytes_of(&[0.0_f32, 0.0, 600.0, 280.0]));
    let mut clips = [0; 2 * CLIP_BYTES];
    clips[..16].copy_from_slice(bytemuck::bytes_of(&[10.0_f32, 300.0, 48.0, 12.0]));
    clips[CLIP_BYTES..][..16].copy_from_slice(bytemuck::bytes_of(&track));
    let mut scene = Scene {
        bands: &[first, second],
        width: 600,
        height: 400,
        scale: 1.25,
        quads: &quads,
        glyphs: &[0; GLYPH_BYTES],
        clips: &clips,
        images: &image,
        atlas_y: 0,
        atlas_rows: &[],
    };
    let mut cache = PanelInputs::default();
    assert!(cache.changed(&scene, 1));
    let mut moving = quads;
    moving[2 * QUAD_BYTES..][..4].copy_from_slice(&80_f32.to_ne_bytes());
    scene.quads = &moving;
    assert!(cache.changed(&scene, 1));
    assert_eq!(cache.cached, 2);
    scene.quads = &quads;
    assert!(!cache.changed(&scene, 1));
    assert!(!cache.changed(&scene, 1));
    let mut glyph = [0; GLYPH_BYTES];
    glyph[GLYPH_CLIP_OFFSET] = 1;
    scene.glyphs = &glyph;
    assert!(cache.changed(&scene, 1));
    assert_eq!(cache.cached, 1);
    scene.glyphs = &[0; GLYPH_BYTES];
    scene.quads = &moving;
    assert!(!cache.changed(&scene, 1));
    scene.quads = &quads;
    assert!(cache.changed(&scene, 1));
    assert_eq!(cache.cached, 2);
    let mut overlapping = image;
    overlapping[16..32].copy_from_slice(bytemuck::bytes_of(&track));
    scene.images = &overlapping;
    assert!(cache.changed(&scene, 1));
    assert_eq!(cache.cached, 1);
    scene.images = &image;
    let mut shadow = quads;
    shadow[QUAD_BYTES + QUAD_SHADOW_OFFSET] = 1;
    scene.quads = &shadow;
    assert!(!scene.timeline_is_separate(&scene.bands[0], &scene.bands[1]));
}
