use std::{num::NonZeroU64, sync::OnceLock};

use glam::{DMat3, DVec3, DVec4, Mat3, Mat4, Vec3};
use kinewright_core::ModelLook;

use super::super::OUTPUT_FORMAT;
use crate::{
    color_pipeline::GradeDomain,
    model::{Material, Texture, Vertex},
};

pub(super) const SAMPLES: u32 = 4;
pub(super) const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
pub(super) const PICK_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R32Uint;

#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub(super) struct Uniform {
    world: [[f32; 4]; 4],
    normal: [[f32; 4]; 4],
    projection: [f32; 4],
    camera: [f32; 4],
    key: [f32; 4],
    base: [f32; 4],
    emission_cutoff: [f32; 4],
    surface: [f32; 4],
    maps: [u32; 4],
    flags: [u32; 4],
}

impl Uniform {
    /// Screen pixels are unlit, so this draw can reuse the four shading parameters.
    pub(super) fn show_screen(&mut self, uv: u32, bounds: [f32; 4]) {
        self.surface = bounds;
        self.flags[3] = uv + 1;
    }
}

pub(super) const STRIDE: u64 = size_of::<Uniform>() as u64;
const _: () = assert!(STRIDE == 256);

pub(super) struct Camera {
    pub(super) placement: Mat4,
    pub(super) projection: [f32; 4],
    pub(super) distance: f32,
    pub(super) key: [f32; 4],
    surround: f32,
    hdr: f32,
}

impl Camera {
    #[allow(
        clippy::cast_precision_loss,
        reason = "frame dimensions and validated controls fit in 24 bits"
    )]
    pub(super) fn new(look: ModelLook, size: (u32, u32), domain: GradeDomain) -> Self {
        let angle = |tenths: i64| (tenths as f32 / 10.0).to_radians();
        let fraction = |points: i64| points as f32 / 10_000.0;
        let aspect = size.0 as f32 / size.1 as f32;
        let focal = look.lens_mm as f32 / 12.0;
        let fit = 50.0 / (12.0 * 0.75 * aspect.min(1.0));
        let (az_sin, az_cos) = angle(look.light_azimuth_tenths).sin_cos();
        let (el_sin, el_cos) = angle(look.light_elevation_tenths).sin_cos();
        Self {
            placement: Mat4::from_scale(Vec3::splat(fraction(look.scale_basis_points)))
                * Mat4::from_rotation_z(angle(look.rotation_z_tenths))
                * Mat4::from_rotation_y(angle(look.rotation_y_tenths))
                * Mat4::from_rotation_x(angle(look.rotation_x_tenths)),
            projection: [
                focal / aspect,
                focal,
                2.0 * fraction(look.x_basis_points) - 1.0,
                1.0 - 2.0 * fraction(look.y_basis_points),
            ],
            distance: fit.hypot(1.0),
            key: [
                az_sin * el_cos,
                el_sin,
                az_cos * el_cos,
                fraction(look.light_basis_points),
            ],
            surround: fraction(look.surround_basis_points),
            hdr: match domain {
                GradeDomain::Sdr709 => 0.0,
                GradeDomain::Hdr2020 { gamma, .. } => gamma.recip() - 1.0,
            },
        }
    }

    pub(super) fn for_pick(look: ModelLook, size: (u32, u32), pixel: (u32, u32)) -> Self {
        let mut camera = Self::new(look, size, GradeDomain::Sdr709);
        let (w, h) = (f64::from(size.0), f64::from(size.1));
        let (px, py) = (f64::from(pixel.0) + 0.5, f64::from(pixel.1) + 0.5);
        let [sx, sy, tx, ty] = camera.projection.map(f64::from);
        camera.projection =
            DVec4::new(sx * w, sy * h, tx * w + w - 2.0 * px, ty * h - h + 2.0 * py)
                .as_vec4()
                .to_array();
        camera
    }

    pub(super) fn uniform(
        &self,
        transform: Mat4,
        mirrored: bool,
        material: &Material,
    ) -> Option<Uniform> {
        self.uniform_with_pick(transform, mirrored, material, 0)
    }

    pub(super) fn pick_uniform(
        &self,
        transform: Mat4,
        mirrored: bool,
        material: &Material,
        pick_id: u32,
    ) -> Option<Uniform> {
        self.uniform_with_pick(transform, mirrored, material, pick_id)
    }

    fn uniform_with_pick(
        &self,
        transform: Mat4,
        mirrored: bool,
        material: &Material,
        pick_id: u32,
    ) -> Option<Uniform> {
        let world = self.placement * transform;
        // Cofactors transform face areas even when a zero scale leaves just a plane.
        // Work in f64 to cover extreme source units, then remove the common scale.
        let basis = Mat3::from_mat4(world).as_dmat3();
        let cofactors = DMat3::from_cols(
            basis.y_axis.cross(basis.z_axis),
            basis.z_axis.cross(basis.x_axis),
            basis.x_axis.cross(basis.y_axis),
        );
        let scale = (cofactors.abs() * DVec3::ONE).max_element();
        if !world.is_finite() || scale == 0.0 {
            return None;
        }
        let orientation = if mirrored { -1.0 } else { 1.0 };
        let normal = (cofactors * (f64::from(orientation) / scale)).as_mat3();
        let uv = |map: Option<Texture>| map.map_or(0, |map| map.uv + 1);
        let [r, g, b] = material.emissive;
        Some(Uniform {
            world: world.to_cols_array_2d(),
            normal: Mat4::from_mat3(normal).to_cols_array_2d(),
            projection: self.projection,
            camera: [self.distance, self.hdr, self.surround, orientation],
            key: self.key,
            base: material.base_color,
            emission_cutoff: [r, g, b, material.alpha_cutoff.unwrap_or(-1.0)],
            surface: [
                material.metallic,
                material.roughness,
                material.normal_scale,
                material.occlusion_strength,
            ],
            maps: [
                uv(material.color_map),
                uv(material.metallic_roughness_map),
                uv(material.normal_map),
                uv(material.emissive_map),
            ],
            flags: [
                uv(material.occlusion_map),
                u32::from(material.double_sided),
                pick_id,
                0,
            ],
        })
    }
}

#[derive(Default)]
pub(in crate::compositor) struct Pipelines {
    pub(super) floor: OnceLock<super::floor::Pipelines>,
    parts: OnceLock<PipelineParts>,
    render: OnceLock<wgpu::RenderPipeline>,
    pick: OnceLock<wgpu::RenderPipeline>,
    screen: OnceLock<wgpu::RenderPipeline>,
}

struct PipelineParts {
    uniforms: wgpu::BindGroupLayout,
    maps: wgpu::BindGroupLayout,
    layout: wgpu::PipelineLayout,
    shader: wgpu::ShaderModule,
}

impl PipelineParts {
    fn new(device: &wgpu::Device) -> Self {
        let uniforms = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Model draw layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: NonZeroU64::new(STRIDE),
                },
                count: None,
            }],
        });
        let maps = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Model material layout"),
            entries: &std::array::from_fn::<_, 10, _>(|i| wgpu::BindGroupLayoutEntry {
                binding: u32::try_from(i).unwrap(),
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: if i.is_multiple_of(2) {
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    }
                } else {
                    wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)
                },
                count: None,
            }),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Model pipeline layout"),
            bind_group_layouts: &[Some(&uniforms), Some(&maps)],
            immediate_size: 0,
        });
        let shader = device.create_shader_module(wgpu::include_wgsl!("../model.wgsl"));
        Self {
            uniforms,
            maps,
            layout,
            shader,
        }
    }
}

impl Pipelines {
    fn parts(&self, device: &wgpu::Device) -> &PipelineParts {
        self.parts.get_or_init(|| PipelineParts::new(device))
    }

    pub(super) fn render(
        &self,
        device: &wgpu::Device,
    ) -> (&wgpu::BindGroupLayout, &wgpu::BindGroupLayout) {
        let parts = self.parts(device);
        let _ = self.render.get_or_init(|| {
            create_pipeline(
                device,
                parts,
                &parts.layout,
                "Kinewright model layer",
                "fragment_main",
                OUTPUT_FORMAT,
                SAMPLES,
            )
        });
        (&parts.uniforms, &parts.maps)
    }

    pub(super) fn render_ready(&self) -> &wgpu::RenderPipeline {
        self.render.get().expect("staged model")
    }

    pub(super) fn screen(&self, device: &wgpu::Device) -> &wgpu::RenderPipeline {
        let parts = self.parts(device);
        self.screen.get_or_init(|| {
            let picture = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("Model screen shot"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                ],
            });
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("Model screen pipeline"),
                bind_group_layouts: &[Some(&parts.uniforms), Some(&parts.maps), Some(&picture)],
                immediate_size: 0,
            });
            create_pipeline(
                device,
                parts,
                &layout,
                "Kinewright model screen",
                "screen_main",
                OUTPUT_FORMAT,
                SAMPLES,
            )
        })
    }

    pub(super) fn pick(
        &self,
        device: &wgpu::Device,
    ) -> (
        &wgpu::RenderPipeline,
        &wgpu::BindGroupLayout,
        &wgpu::BindGroupLayout,
    ) {
        let parts = self.parts(device);
        let pipeline = self.pick.get_or_init(|| {
            create_pipeline(
                device,
                parts,
                &parts.layout,
                "Kinewright model picker",
                "pick_fragment_main",
                PICK_FORMAT,
                1,
            )
        });
        (pipeline, &parts.uniforms, &parts.maps)
    }

    #[cfg(test)]
    pub(super) fn has_pick_pipeline(&self) -> bool {
        self.pick.get().is_some()
    }
}

fn create_pipeline(
    device: &wgpu::Device,
    parts: &PipelineParts,
    layout: &wgpu::PipelineLayout,
    label: &str,
    fragment_entry: &str,
    format: wgpu::TextureFormat,
    samples: u32,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: &parts.shader,
            entry_point: Some("vertex_main"),
            buffers: &[wgpu::VertexBufferLayout {
                array_stride: size_of::<Vertex>() as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &wgpu::vertex_attr_array![
                    0 => Float32x3, 1 => Float32x3, 2 => Float32x4,
                    3 => Float32x2, 4 => Float32x2, 5 => Float32x4
                ],
            }],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &parts.shader,
            entry_point: Some(fragment_entry),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: Some(wgpu::DepthStencilState {
            format: DEPTH,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::Greater),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState {
            count: samples,
            ..Default::default()
        },
        multiview_mask: None,
        cache: None,
    })
}
