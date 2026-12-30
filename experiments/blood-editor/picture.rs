use std::sync::Arc;

use kinewright_core::{FrameStamp, PreviewFrame, TimeCode};
use kinewright_media::{DisplayConfig, DisplayFrame, GpuContext};
use wgpu::{TextureFormat, TextureUsages};

pub struct Picture {
    pub view: wgpu::TextureView,
    lease: Option<DisplayFrame>,
    pub stamp: FrameStamp,
    pub at: TimeCode,
    pub pending: bool,
}

impl Picture {
    pub fn direct(frame: DisplayFrame) -> Self {
        let view = frame
            .view
            .texture()
            .create_view(&wgpu::TextureViewDescriptor {
                label: Some("Blood program"),
                format: Some(TextureFormat::Rgba8UnormSrgb),
                usage: Some(TextureUsages::TEXTURE_BINDING),
                ..Default::default()
            });
        Self {
            view,
            stamp: frame.stamp,
            at: frame.at,
            pending: true,
            lease: Some(frame),
        }
    }

    pub fn upload(gpu: &GpuContext, frame: PreviewFrame, previous: Option<Self>) -> Self {
        let size = wgpu::Extent3d {
            width: frame.texture.width,
            height: frame.texture.height,
            depth_or_array_layers: 1,
        };
        let view = previous
            .filter(|p| p.lease.is_none() && p.view.texture().size() == size)
            .map(|p| p.view)
            .unwrap_or_else(|| {
                gpu.device
                    .create_texture(&wgpu::TextureDescriptor {
                        label: Some("Blood CPU fallback"),
                        size,
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: TextureFormat::Rgba8UnormSrgb,
                        usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
                        view_formats: &[],
                    })
                    .create_view(&Default::default())
            });
        gpu.queue.write_texture(
            view.texture().as_image_copy(),
            &frame.texture.rgba,
            wgpu::TexelCopyBufferLayout {
                bytes_per_row: Some(size.width * 4),
                ..Default::default()
            },
            size,
        );
        Self {
            view,
            stamp: frame.stamp,
            at: frame.at,
            pending: true,
            lease: None,
        }
    }

    pub fn slot(&self) -> Option<usize> {
        self.lease.as_ref().map(|f| f.allocation_id)
    }
}

pub fn display_config() -> DisplayConfig {
    let mut straight_alpha = Box::new([0; 65536]);
    for (i, entry) in straight_alpha.iter_mut().enumerate() {
        *entry = (i & 255) as u8;
    }
    DisplayConfig {
        premultiply: straight_alpha,
        repaint: Arc::new(|| {}),
    }
}
