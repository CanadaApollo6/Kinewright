//! Resolve a pose into a shared scratch raster, then add one eighth of its
//! working light to this occurrence's output. Both rasters are frame snapshots.
use super::{Compositor, OUTPUT_FORMAT};

pub(super) struct Accumulation {
    pub(super) first: bool,
    pub(super) samples: u32,
    pub(super) target: wgpu::TextureView,
    pub(super) source: wgpu::BindGroup,
}

impl Compositor {
    fn shutter_pipeline(&self) -> &wgpu::RenderPipeline {
        self.model_pipelines.shutter.get_or_init(|| {
            let device = &self.gpu.device;
            let module = device.create_shader_module(wgpu::include_wgsl!("shutter.wgsl"));
            let add = wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            };
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("Model shutter"),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("triangle"),
                    buffers: &[],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("integrate"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: OUTPUT_FORMAT,
                        blend: Some(wgpu::BlendState {
                            color: add,
                            alpha: add,
                        }),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        })
    }

    pub(super) fn shutter_source(&self, source: &wgpu::TextureView) -> wgpu::BindGroup {
        let pipeline = self.shutter_pipeline();
        self.gpu
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Model exposure sample"),
                layout: &pipeline.get_bind_group_layout(0),
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(source),
                }],
            })
    }

    pub(super) fn integrate_pose(&self, encoder: &mut wgpu::CommandEncoder, step: &Accumulation) {
        let load = if step.first {
            wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
        } else {
            wgpu::LoadOp::Load
        };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("Accumulate model pose"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &step.target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..wgpu::RenderPassDescriptor::default()
        });
        pass.set_pipeline(self.shutter_pipeline());
        pass.set_bind_group(0, &step.source, &[]);
        // Repeated centre samples at a cut share the resolved image. Keep
        // the same order and half-float additions as eight separate passes.
        pass.draw(0..3, 0..step.samples);
    }
}
