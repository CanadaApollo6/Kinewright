use std::{num::NonZeroU64, sync::OnceLock};

use glam::{DMat3, DQuat, DVec3, DVec4, Mat3, Mat4, Quat, Vec3};
use kinewright_core::MediaError;

use super::super::OUTPUT_FORMAT;
use crate::{
    color_pipeline::GradeDomain,
    model::{CameraPose, Material, ModelFrame, Texture, Vertex, View, exposure::Endpoint},
};

pub(super) const SAMPLES: u32 = 4;
pub(super) const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
pub(super) const PICK_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R32Uint;

#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
pub(super) struct Uniform {
    world: [[f32; 4]; 4],
    // Three normal columns. The fourth lane of each carries the eye in room space.
    normal: [[f32; 4]; 3],
    rotation: [f32; 4],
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
    pub(super) eye: Vec3,
    pub(super) rotation: Quat,
    pub(super) depth: [f32; 2],
    pub(super) key: [f32; 4],
    pub(super) floor_motion: Option<(kinewright_core::ModelFloorLook, f32)>,
    surround: f32,
    hdr: f32,
}

impl Camera {
    pub(super) fn new(
        model: &ModelFrame,
        size: (u32, u32),
        domain: GradeDomain,
    ) -> Result<Self, MediaError> {
        Self::at(model, size, domain, None)
    }

    #[allow(
        clippy::cast_precision_loss,
        reason = "frame dimensions and validated controls fit in 24 bits"
    )]
    pub(super) fn at(
        model: &ModelFrame,
        size: (u32, u32),
        domain: GradeDomain,
        motion: Option<(Endpoint, f32)>,
    ) -> Result<Self, MediaError> {
        let value = |get: fn(kinewright_core::ModelLook) -> i64| {
            let a = get(model.look) as f32;
            motion.map_or(a, |(other, t)| a + (get(other.look) as f32 - a) * t)
        };
        let angle = |get| (value(get) / 10.0).to_radians();
        let fraction = |get| value(get) / 10_000.0;
        let aspect = size.0 as f32 / size.1 as f32;
        let focal = value(|l| l.lens_mm) / 12.0;
        let fit = 50.0 / (12.0 * 0.75 * aspect.min(1.0));
        let (az_sin, az_cos) = angle(|l| l.light_azimuth_tenths).sin_cos();
        let (el_sin, el_cos) = angle(|l| l.light_elevation_tenths).sin_cos();
        let mut camera = Self {
            placement: Mat4::from_scale(Vec3::splat(fraction(|l| l.scale_basis_points)))
                * Mat4::from_rotation_z(angle(|l| l.rotation_z_tenths))
                * Mat4::from_rotation_y(angle(|l| l.rotation_y_tenths))
                * Mat4::from_rotation_x(angle(|l| l.rotation_x_tenths)),
            projection: [
                focal / aspect,
                focal,
                2.0 * fraction(|l| l.x_basis_points) - 1.0,
                1.0 - 2.0 * fraction(|l| l.y_basis_points),
            ],
            eye: Vec3::Z * fit.hypot(1.0),
            rotation: Quat::IDENTITY,
            depth: [0.01, 0.],
            key: [
                az_sin * el_cos,
                el_sin,
                az_cos * el_cos,
                fraction(|l| l.light_basis_points),
            ],
            floor_motion: motion.and_then(|(other, t)| Some((other.floor?, t))),
            surround: fraction(|l| l.surround_basis_points),
            hdr: match domain {
                GradeDomain::Sdr709 => 0.0,
                GradeDomain::Hdr2020 { gamma, .. } => gamma.recip() - 1.0,
            },
        };
        match model.camera {
            None => {}
            Some(View::File(pose)) => camera.use_file(pose, size)?,
            Some(View::Matched(calibration)) => {
                let view = calibration
                    .view(size)
                    .map_err(|reason| MediaError::Backend(reason.to_string()))?;
                let anchor = [
                    f64::from(value(|l| l.x_basis_points)) * f64::from(size.0) / 10_000.,
                    f64::from(value(|l| l.y_basis_points)) * f64::from(size.1) / 10_000.,
                ];
                camera.use_match(&view, anchor, model.scene.floor_y());
            }
        }
        Ok(camera)
    }

    fn use_match(
        &mut self,
        view: &kinewright_core::perspective::ReconstructedView,
        anchor: [f64; 2],
        foot: f32,
    ) {
        let basis = DMat3::from_cols_array_2d(&view.basis().room_to_eye_cols());
        self.rotation = DQuat::from_mat3(&basis).as_quat();
        self.projection = DVec4::from_array(view.projection_params())
            .as_vec4()
            .to_array();
        self.eye = Vec3::ZERO;
        // The eye sits one unit above the reference plane. Rotate and scale
        // about the bind foot before moving it to the anchor ray's hit.
        self.placement = match view.floor_contact_px(anchor) {
            Ok(hit) => {
                let [x, z] = hit.room_xz;
                Mat4::from_translation(DVec3::new(x, -1., z).as_vec3())
                    * self.placement
                    * Mat4::from_translation(-Vec3::Y * foot)
            }
            // The ray can miss while the anchor is animated across the horizon.
            // An empty pose contributes transparent black during an exposure.
            Err(_) => Mat4::ZERO,
        };
    }

    fn use_file(&mut self, pose: CameraPose, size: (u32, u32)) -> Result<(), MediaError> {
        let aspect = f64::from(size.0) / f64::from(size.1);
        // Keep both film axes at the same pixel scale. A narrower authored
        // frame fills the width and crops top and bottom.
        let focal = (pose.yfov * 0.5).tan().recip();
        let width = focal / pose.aspect.unwrap_or(aspect).min(aspect);
        let axes = glam::DVec2::new(width, width * aspect).as_vec2();
        // Reversed Z maps the near plane to 1 and the far plane to 0.
        // Keep the difference of the normalized planes in f64.
        let slope = pose.far.map_or(0., |far| -pose.near / (far - pose.near));
        let depth = glam::DVec2::new(pose.near * (1. - slope), slope).as_vec2();
        if !axes.is_finite() || !depth.is_finite() || axes.min_element() <= 0. {
            return Err(MediaError::Backend(
                "The model camera is outside the projection range.".into(),
            ));
        }
        self.projection[..2].copy_from_slice(&axes.to_array());
        self.eye = pose.eye.as_vec3();
        self.rotation = DQuat::from_mat3(&pose.camera_to_world.transpose()).as_quat();
        self.depth = depth.to_array();
        Ok(())
    }

    pub(super) fn for_pick(
        model: &ModelFrame,
        size: (u32, u32),
        pixel: (u32, u32),
    ) -> Result<Self, MediaError> {
        let mut camera = Self::new(model, size, GradeDomain::Sdr709)?;
        let (w, h) = (f64::from(size.0), f64::from(size.1));
        let (px, py) = (f64::from(pixel.0) + 0.5, f64::from(pixel.1) + 0.5);
        let [sx, sy, tx, ty] = camera.projection.map(f64::from);
        camera.projection =
            DVec4::new(sx * w, sy * h, tx * w + w - 2.0 * px, ty * h - h + 2.0 * py)
                .as_vec4()
                .to_array();
        if !camera.projection.into_iter().all(f32::is_finite) {
            return Err(MediaError::Backend(
                "The model camera is outside the projection range.".into(),
            ));
        }
        Ok(camera)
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
        let normal = (cofactors * (orientation / scale)).as_mat3();
        let uv = |map: Option<Texture>| map.map_or(0, |map| map.uv + 1);
        let [r, g, b] = material.emissive;
        Some(Uniform {
            world: world.to_cols_array_2d(),
            normal: [
                normal.x_axis.extend(self.eye.x).to_array(),
                normal.y_axis.extend(self.eye.y).to_array(),
                normal.z_axis.extend(self.eye.z).to_array(),
            ],
            rotation: self.rotation.to_array(),
            projection: self.projection,
            camera: [self.depth[0], self.hdr, self.surround, self.depth[1]],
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
                u32::from(material.double_sided) | (u32::from(mirrored) << 1),
                pick_id,
                0,
            ],
        })
    }
}

#[derive(Default)]
pub(in crate::compositor) struct Pipelines {
    pub(super) floor: OnceLock<super::floor::Pipelines>,
    pub(super) shutter: OnceLock<wgpu::RenderPipeline>,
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
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Model"),
            source: wgpu::ShaderSource::Wgsl(
                concat!(include_str!("view.wgsl"), include_str!("../model.wgsl"),).into(),
            ),
        });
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
