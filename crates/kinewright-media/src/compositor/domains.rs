//! CC8 R16. One small counter buffer per graded draw, including draws in
//! shots. The first word is still the draw's sticky validity flag. Both it
//! and the ordinary flags are checked on the same map as the proof image.

use super::{
    BTreeMap, ClipId, ColorNodeKind, CompositorInput, CompositorLayer, EffectId, GpuContext,
    Ledgered, MediaError, NodeDomainReport, active_grade_nodes,
};
use kinewright_core::NodeDomainStage;

const STAGE_BYTES: usize = 4 * size_of::<u32>();
const NODE_BYTES: usize = 2 * STAGE_BYTES;
const _: () = assert!(
    4 + NODE_BYTES * super::COLOR_NODE_LIMIT_PER_LAYER
        <= super::COMPOSITOR_REQUIRED_STORAGE_BUFFER_BINDING_SIZE as usize
);

struct Draw {
    layer: usize,
    clip: ClipId,
    nodes: Vec<(EffectId, ColorNodeKind)>,
    buffer: Ledgered<wgpu::Buffer>,
}

#[derive(Default)]
pub(super) struct Measurements {
    draws: Vec<Draw>,
    pub(super) bytes: u64,
    pub(super) rows: Vec<NodeDomainReport>,
}

impl Measurements {
    pub(super) fn stage<F: CompositorInput>(
        &mut self,
        gpu: &GpuContext,
        layer: usize,
        input: &CompositorLayer<'_, F>,
    ) -> Result<Option<wgpu::Buffer>, MediaError> {
        let nodes: Vec<_> = active_grade_nodes(input.effects)
            .map(|(effect, kind)| (effect.id, kind))
            .take(super::COLOR_NODE_LIMIT_PER_LAYER + 1)
            .collect();
        if nodes.is_empty() {
            return Ok(None);
        }
        if nodes.len() > super::COLOR_NODE_LIMIT_PER_LAYER {
            return Err(MediaError::Backend(
                "too_many_color_nodes: HDR proof".into(),
            ));
        }
        let clip = input
            .frame
            .proof_clip()
            .ok_or_else(|| MediaError::Backend("HDR proof layer has no clip identity".into()))?;
        let size = (4 + NODE_BYTES * nodes.len()) as u64;
        self.bytes = self.bytes.checked_add(size).ok_or_else(overflow)?;
        let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Kinewright HDR grade input counters"),
            size,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        self.draws.push(Draw {
            layer,
            clip,
            nodes,
            buffer: gpu.charge_buffer(buffer.clone()),
        });
        Ok(Some(buffer))
    }

    pub(super) fn copy_to(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::Buffer,
        mut offset: u64,
    ) {
        for draw in &self.draws {
            let size = draw.buffer.size();
            encoder.copy_buffer_to_buffer(&draw.buffer, 0, target, offset, size);
            offset += size;
        }
    }

    pub(super) fn read(
        &mut self,
        project_frame: i64,
        mut bytes: &[u8],
        mut invalid: Option<usize>,
    ) -> Result<Option<usize>, MediaError> {
        let mut indices = BTreeMap::new();
        for draw in &self.draws {
            let (slot, rest) = bytes.split_at(4 + NODE_BYTES * draw.nodes.len());
            bytes = rest;
            if slot[..4] != [0; 4] {
                invalid = Some(invalid.map_or(draw.layer, |first| first.min(draw.layer)));
                continue;
            }
            let counts = slot[4..].chunks_exact(NODE_BYTES);
            for (&(effect, kind), counts) in draw.nodes.iter().zip(counts) {
                let (qualifier, transform) = counts.split_at(STAGE_BYTES);
                let mut record = |stage, bins: &[u8]| {
                    let [inside, low, high, both] = std::array::from_fn(|i| {
                        let word = bins.as_chunks::<4>().0[i];
                        u64::from(u32::from_le_bytes(word))
                    });
                    let outside = low + high + both;
                    let total = inside + outside;
                    if total == 0 {
                        return Ok(());
                    }
                    let index = indices
                        .entry((draw.clip, effect, stage))
                        .or_insert_with(|| {
                            self.rows.push(NodeDomainReport {
                                clip: draw.clip,
                                effect,
                                project_frame,
                                stage,
                                evaluated_pixels: 0,
                                below_pixels: 0,
                                above_pixels: 0,
                                outside_pixels: 0,
                            });
                            self.rows.len() - 1
                        });
                    let row = &mut self.rows[*index];
                    // Each other count is a subset of this checked sum.
                    row.evaluated_pixels = row
                        .evaluated_pixels
                        .checked_add(total)
                        .ok_or_else(overflow)?;
                    row.below_pixels += low + both;
                    row.above_pixels += high + both;
                    row.outside_pixels += outside;
                    Ok::<_, MediaError>(())
                };
                record(NodeDomainStage::Qualifier, qualifier)?;
                let stage = match kind {
                    ColorNodeKind::Curves => NodeDomainStage::Curves,
                    ColorNodeKind::Wheels => NodeDomainStage::Wheels,
                    ColorNodeKind::Primary => NodeDomainStage::PrimaryTonal,
                    ColorNodeKind::TechnicalLut | ColorNodeKind::CreativeLook => continue,
                };
                record(stage, transform)?;
            }
        }
        Ok(invalid)
    }
}

pub(super) fn overflow() -> MediaError {
    MediaError::Backend("HDR domain measurement exceeds counter capacity".into())
}
