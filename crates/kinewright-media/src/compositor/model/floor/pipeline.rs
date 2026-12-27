use std::num::NonZeroU64;

use super::{Compositor, FORMAT, projection::Parameters};
use crate::{
    compositor::{
        OUTPUT_FORMAT,
        model::pipeline::{DEPTH, SAMPLES},
    },
    model::Vertex,
};

pub(super) struct Graphics {
    pub parameters: wgpu::BindGroupLayout,
    pub image: wgpu::BindGroupLayout,
    pub cast: wgpu::RenderPipeline,
    pub horizontal: wgpu::RenderPipeline,
    pub vertical: wgpu::RenderPipeline,
    pub receive: wgpu::RenderPipeline,
}

impl Graphics {
    pub(super) fn new(compositor: &Compositor) -> Self {
        let device = &compositor.gpu.device;
        let (draw, material) = compositor.model_pipelines.render(device);
        let parameters = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Floor parameters"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: NonZeroU64::new(size_of::<Parameters>() as u64),
                },
                count: None,
            }],
        });
        let image = image_layout(device);
        let layout = |label, groups| {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: groups,
                immediate_size: 0,
            })
        };
        let shader = |label, source: &'static str| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            })
        };
        let project = shader(
            "Floor projection",
            concat!(
                include_str!("../view.wgsl"),
                include_str!("../../model.wgsl"),
                include_str!("parameters.wgsl"),
                include_str!("project.wgsl"),
            ),
        );
        let receive = shader(
            "Floor filter and receiver",
            concat!(
                include_str!("../view.wgsl"),
                include_str!("parameters.wgsl"),
                include_str!("receive.wgsl"),
            ),
        );
        let caster = [Some(draw), Some(material), Some(&parameters)];
        let cast_layout = layout("Floor projection", &caster);
        let quad_layout = layout(
            "Floor filter and receiver",
            &[Some(&parameters), Some(&image)],
        );
        let cast = pipeline(
            device,
            &cast_layout,
            &project,
            "project_vertex",
            "silhouette",
            &[wgpu::VertexBufferLayout {
                array_stride: size_of::<Vertex>() as u64,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &wgpu::vertex_attr_array![
                    0 => Float32x3, 1 => Float32x3, 2 => Float32x4,
                    3 => Float32x2, 4 => Float32x2, 5 => Float32x4
                ],
            }],
            false,
        );
        let quad = |vs, fs, msaa| pipeline(device, &quad_layout, &receive, vs, fs, &[], msaa);
        Self {
            parameters,
            image,
            cast,
            horizontal: quad("filter_vertex", "horizontal", false),
            vertical: quad("filter_vertex", "vertical", false),
            receive: quad("floor_vertex", "shadow", true),
        }
    }
}

fn image_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("Floor mask"),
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
    })
}

fn pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    module: &wgpu::ShaderModule,
    vertex: &str,
    fragment: &str,
    buffers: &[wgpu::VertexBufferLayout<'_>],
    receiver: bool,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(fragment),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some(vertex),
            buffers,
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(fragment),
            targets: &[Some(wgpu::ColorTargetState {
                format: if receiver { OUTPUT_FORMAT } else { FORMAT },
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: receiver.then_some(wgpu::DepthStencilState {
            format: DEPTH,
            depth_write_enabled: Some(false),
            depth_compare: Some(wgpu::CompareFunction::Always),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState {
            count: if receiver { SAMPLES } else { 1 },
            ..wgpu::MultisampleState::default()
        },
        multiview_mask: None,
        cache: None,
    })
}
