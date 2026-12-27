use std::{
    num::NonZeroU64,
    sync::{
        Arc, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
};

use kinewright_core::MediaError;

use super::{
    super::{Compositor, FrameResources, HeldTexture, Ledgered, frame_poll},
    geometry::{Geometry, Upload},
    pipeline::{Camera, DEPTH, PICK_FORMAT, STRIDE, Uniform},
};
use crate::model::ModelFrame;

const PICK_READBACK_BYTES: u64 = size_of::<u32>() as u64;

pub(in crate::compositor) struct PickResources {
    geometry: Arc<Geometry>,
    _upload: Option<Upload>,
    _color: HeldTexture,
    _depth: HeldTexture,
    _uniforms: wgpu::BindGroup,
    _uniform_upload: Ledgered<wgpu::Buffer>,
    _uniform_buffer: Ledgered<wgpu::Buffer>,
    readback: Ledgered<wgpu::Buffer>,
}

struct PreparedDraws {
    primitives: Vec<usize>,
    records: Vec<Uniform>,
}

fn prepare_pick_draws(
    model: &ModelFrame,
    size: (u32, u32),
    pixel: (u32, u32),
    max_buffer_size: u64,
) -> Result<Option<PreparedDraws>, MediaError> {
    let camera = Camera::for_pick(model.look, size, pixel);
    let mut primitives = Vec::new();
    let mut records = Vec::new();
    for (slot, draw) in model.draws.iter().enumerate() {
        let Some(primitive) = model.scene.primitives.get(draw.primitive) else {
            return Err(MediaError::Backend("Invalid model primitive index".into()));
        };
        let pick_id = u32::try_from(slot)
            .ok()
            .and_then(|id| id.checked_add(1))
            .ok_or_else(|| MediaError::Backend("Model draw count exceeds picker limit".into()))?;
        if let Some(uniform) =
            camera.pick_uniform(draw.transform, draw.mirrored, &primitive.material, pick_id)
        {
            primitives.push(draw.primitive);
            records.push(uniform);
        }
    }
    if records.is_empty() {
        return Ok(None);
    }
    let bytes = u64::try_from(records.len())
        .ok()
        .and_then(|count| count.checked_mul(STRIDE))
        .filter(|&bytes| {
            bytes <= max_buffer_size && u32::try_from(bytes.saturating_sub(STRIDE)).is_ok()
        })
        .ok_or_else(|| MediaError::Backend("Model draws exceed device limits".into()))?;
    debug_assert_eq!(
        u64::try_from(size_of_val(records.as_slice())).ok(),
        Some(bytes)
    );
    Ok(Some(PreparedDraws {
        primitives,
        records,
    }))
}

fn decode_pick_id(pick_id: u32, draw_count: usize) -> Result<Option<usize>, MediaError> {
    match pick_id {
        0 => Ok(None),
        id => {
            let slot = usize::try_from(id - 1)
                .ok()
                .filter(|&slot| slot < draw_count);
            slot.map(Some).ok_or_else(|| {
                MediaError::Backend(format!(
                    "wgpu pick readback returned out-of-range draw id {id}"
                ))
            })
        }
    }
}

impl Compositor {
    /// Pick the frontmost visible draw slot at `pixel` within a `size` model layer raster.
    ///
    /// Coordinates are in the layer's own raster with origin at the top-left corner,
    /// evaluated at pixel center `(pixel.0 + 0.5, pixel.1 + 0.5)` using the model's posed
    /// draws, camera/lens projection, facing/winding, alpha cutoff and reversed depth.
    /// Returns the original zero-based index into `model.draws` before degenerate or
    /// non-finite draw filtering, or `None` when no visible surface covers the pixel center.
    ///
    /// Intended for worker threads only.
    ///
    /// # Errors
    ///
    /// Returns a media error when `size` or `pixel` is invalid, a draw references an
    /// invalid primitive, the model exceeds device limits, or GPU readback/mapping fails.
    pub fn pick_model_draw(
        &self,
        model: &ModelFrame,
        size: (u32, u32),
        pixel: (u32, u32),
    ) -> Result<Option<usize>, MediaError> {
        let (width, height) = size;
        let limits = self.gpu.device.limits();
        if width.min(height) == 0 || width.max(height) > limits.max_texture_dimension_2d {
            return Err(MediaError::Backend("Invalid model layer size".into()));
        }
        if pixel.0 >= width || pixel.1 >= height {
            return Err(MediaError::Backend("Invalid model pick coordinates".into()));
        }
        if self.gpu.device_lost() {
            return Err(MediaError::Backend("wgpu pick failed: device lost".into()));
        }
        let Some(prepared) = prepare_pick_draws(model, size, pixel, limits.max_buffer_size)? else {
            return Ok(None);
        };
        self.sweep_retired();
        let (pick, command) = self.encode_pick_pass(model, &prepared)?;
        let (index, done) = {
            let mut pool = self
                .texture_pool
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let submitted = self.submit_tracked([command]);
            pool.models.publish_scene(&pick.geometry);
            submitted
        };
        let pick_id = self.read_pick_id(pick, index, done)?;
        decode_pick_id(pick_id, model.draws.len())
    }

    fn resolve_pick_geometry(
        &self,
        model: &ModelFrame,
        material_layout: &wgpu::BindGroupLayout,
    ) -> Result<(Arc<Geometry>, Option<Upload>), MediaError> {
        let cached = {
            let pool = self
                .texture_pool
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            pool.models
                .scenes
                .iter()
                .map(|(_, scene)| scene)
                .find(|scene| scene.matches(&model.scene))
                .cloned()
        };
        if let Some(scene) = cached {
            Ok((scene, None))
        } else {
            let (scene, upload) = Geometry::stage(self, &model.scene, material_layout)?;
            Ok((scene, Some(upload)))
        }
    }

    fn create_pick_uniforms(
        &self,
        records: &[Uniform],
        uniform_layout: &wgpu::BindGroupLayout,
    ) -> (
        Ledgered<wgpu::Buffer>,
        Ledgered<wgpu::Buffer>,
        wgpu::BindGroup,
    ) {
        let device = &self.gpu.device;
        let uniform_bytes = bytemuck::cast_slice::<_, u8>(records);
        let uniform_size = uniform_bytes.len() as u64;
        let upload = self
            .gpu
            .charge_buffer(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Model pick parameters upload"),
                size: uniform_size,
                usage: wgpu::BufferUsages::MAP_WRITE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: true,
            }));
        upload
            .get_mapped_range_mut(..)
            .copy_from_slice(uniform_bytes);
        upload.unmap();
        let buffer = self
            .gpu
            .charge_buffer(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Model pick parameters"),
                size: uniform_size,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Model pick pose"),
            layout: uniform_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &buffer,
                    offset: 0,
                    size: NonZeroU64::new(STRIDE),
                }),
            }],
        });
        (upload, buffer, bind_group)
    }

    fn create_pick_targets(&self) -> (HeldTexture, HeldTexture, Ledgered<wgpu::Buffer>) {
        let device = &self.gpu.device;
        let target_size = wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        };
        let color = self
            .gpu
            .charge_texture(device.create_texture(&wgpu::TextureDescriptor {
                label: Some("Model pick id"),
                size: target_size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: PICK_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            }));
        let depth = self
            .gpu
            .charge_texture(device.create_texture(&wgpu::TextureDescriptor {
                label: Some("Model pick depth"),
                size: target_size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: DEPTH,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            }));
        let readback = self
            .gpu
            .charge_buffer(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Model pick readback"),
                size: PICK_READBACK_BYTES,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            }));
        (color, depth, readback)
    }

    fn encode_pick_pass(
        &self,
        model: &ModelFrame,
        prepared: &PreparedDraws,
    ) -> Result<(PickResources, wgpu::CommandBuffer), MediaError> {
        let device = &self.gpu.device;
        let (pipeline, uniform_layout, material_layout) = self.model_pipelines.pick(device);
        let (geometry, upload) = self.resolve_pick_geometry(model, material_layout)?;
        let (uniform_upload, uniform_buffer, uniforms) =
            self.create_pick_uniforms(&prepared.records, uniform_layout);
        let (color, depth, readback) = self.create_pick_targets();
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("Kinewright model pick"),
        });
        if let Some(upload) = &upload {
            geometry.upload(upload, &mut encoder);
        }
        encoder.copy_buffer_to_buffer(
            &uniform_upload,
            0,
            &uniform_buffer,
            0,
            uniform_buffer.size(),
        );
        {
            let color_view = color.create_view(&wgpu::TextureViewDescriptor::default());
            let depth_view = depth.create_view(&wgpu::TextureViewDescriptor::default());
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Kinewright model pick pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &color_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(0.0),
                        store: wgpu::StoreOp::Discard,
                    }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            pass.set_pipeline(pipeline);
            for (index, &primitive) in prepared.primitives.iter().enumerate() {
                let offset = u32::try_from(index as u64 * STRIDE).expect("validated pick offset");
                pass.set_bind_group(0, &uniforms, &[offset]);
                geometry.draw(&mut pass, primitive);
            }
        }
        encoder.copy_texture_to_buffer(
            color.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: None,
                    rows_per_image: None,
                },
            },
            color.size(),
        );
        let pick = PickResources {
            geometry,
            _upload: upload,
            _color: color,
            _depth: depth,
            _uniforms: uniforms,
            _uniform_upload: uniform_upload,
            _uniform_buffer: uniform_buffer,
            readback,
        };
        Ok((pick, encoder.finish()))
    }

    fn read_pick_id(
        &self,
        pick: PickResources,
        index: wgpu::SubmissionIndex,
        done: Arc<AtomicBool>,
    ) -> Result<u32, MediaError> {
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        let callback = move |result| {
            let _ = sender.send(result);
        };
        #[cfg(test)]
        let callback = super::super::ledger_probes::review4_callback(callback);
        pick.readback
            .slice(..)
            .map_async(wgpu::MapMode::Read, callback);
        let wait = wgpu::PollType::Wait {
            submission_index: Some(index),
            timeout: None,
        };
        let polled = frame_poll(&self.gpu.device, wait);
        let mapped = match polled {
            Ok(wgpu::PollStatus::WaitSucceeded | wgpu::PollStatus::QueueEmpty) => {
                receiver.recv().ok()
            }
            _ => receiver.try_recv().ok(),
        };
        let Some(mapped) = mapped else {
            self.finish_pick(done, pick);
            return Err(MediaError::Backend(match polled {
                Err(error) => format!("wgpu pick readback poll failed: {error}"),
                Ok(_) => "wgpu pick readback callback stopped".to_owned(),
            }));
        };
        if let Err(error) = mapped {
            self.finish_pick(done, pick);
            return Err(MediaError::Backend(format!(
                "wgpu pick readback map failed: {error}"
            )));
        }
        if self.gpu.device_lost() {
            self.finish_pick(done, pick);
            return Err(MediaError::Backend(
                "wgpu pick readback failed: device lost".to_owned(),
            ));
        }
        let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let view = pick.readback.slice(..4).get_mapped_range();
            let bytes: [u8; 4] = view[..4].try_into().expect("four-byte pick readback");
            u32::from_le_bytes(bytes)
        }));
        let pick_id = match read {
            Ok(id) => {
                pick.readback.unmap();
                id
            }
            Err(_) if self.gpu.poll_device_loss() => {
                self.finish_pick(done, pick);
                return Err(MediaError::Backend(
                    "wgpu pick readback failed: device lost".to_owned(),
                ));
            }
            Err(panic) => {
                self.finish_pick(done, pick);
                std::panic::resume_unwind(panic);
            }
        };
        self.finish_pick(done, pick);
        Ok(pick_id)
    }

    fn finish_pick(&self, done: Arc<AtomicBool>, pick: PickResources) {
        if !done.load(Ordering::Acquire) {
            self.retain(
                done,
                FrameResources {
                    _pick: Some(pick),
                    ..FrameResources::default()
                },
            );
        }
        self.sweep_retired();
    }
}
