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
        let view = upload_rgba(
            gpu,
            frame.texture.width,
            frame.texture.height,
            &frame.texture.rgba,
            previous.filter(|p| p.lease.is_none()).map(|p| p.view),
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

pub(super) fn upload_rgba(
    gpu: &GpuContext,
    width: u32,
    height: u32,
    pixels: &[u8],
    previous: Option<wgpu::TextureView>,
) -> wgpu::TextureView {
    let size = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    let view = previous
        .filter(|p| p.texture().size() == size)
        .unwrap_or_else(|| {
            gpu.device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some("Blood image"),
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
        pixels,
        wgpu::TexelCopyBufferLayout {
            bytes_per_row: Some(size.width * 4),
            ..Default::default()
        },
        size,
    );
    view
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
