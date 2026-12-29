//! Reach one layer inside a composite shot in a staged frame, so version
//! review can render the frame without it, uncover it, or put it back where
//! the document does not have it.
//!
//! A layer holds its own copy of what shapes it, so taking it out takes that
//! along and leaves a layer shaped by the same track as it was. What only
//! shapes a layer is not a layer here: it covers nothing and is never reached.
use kinewright_core::{ClipId, DeliveryLane, Document, MediaError, TimeCode, WorkingSpace};

use super::{
    DecodeStrategy, DecodedLayer, DeliveryFrame, FrameRenderer, RenderScale, StagedClipLayer,
    StagedDeliveryLayers, Video, attribute_layer_refs, clip_track_order,
    compositor_layers_from_refs, layer_effects_and_transition_mut, merge_boundary_placement,
    validate_managed_context,
};
use crate::timeline::{TimelineVisualLayer, placement_layers_at, visual_layers_at};

/// One output target shared by the full frame and every overlay reference.
#[derive(Clone, Copy)]
pub(crate) struct FrameTarget<'a> {
    pub(crate) document: &'a Document,
    pub(crate) at: TimeCode,
    pub(crate) resolution: (u32, u32),
    pub(crate) lane: Option<DeliveryLane>,
}

impl<'a> FrameTarget<'a> {
    pub(crate) fn sdr(document: &'a Document, at: TimeCode, resolution: (u32, u32)) -> Self {
        let space = document.color_context.management.working_reference.space;
        Self {
            document,
            at,
            resolution,
            lane: (space == WorkingSpace::Hdr2020).then_some(DeliveryLane::SdrFromHdr),
        }
    }
}

/// A layer taken out of a staged frame and the place it goes back to.
struct Taken {
    parents: Vec<usize>,
    index: usize,
    order: usize,
    layer: DecodedLayer,
}

impl StagedDeliveryLayers {
    /// The index of each clip of `path` among its siblings.
    fn locate(&self, path: &[ClipId]) -> Option<Vec<usize>> {
        let (main, inside) = path.split_first()?;
        let index = (self.layers.iter()).position(|(_, layer)| layer.clip == *main)?;
        let mut layer = &self.layers[index].1;
        let mut indexes = vec![index];
        for clip in inside {
            let siblings = &layer.shot.as_ref()?.layers;
            let index = siblings.iter().position(|layer| layer.clip == *clip)?;
            layer = &siblings[index];
            indexes.push(index);
        }
        Some(indexes)
    }

    fn siblings(&mut self, parents: &[usize]) -> Option<&mut Vec<DecodedLayer>> {
        let (main, inside) = parents.split_first()?;
        let mut layers = &mut self.layers.get_mut(*main)?.1.shot.as_mut()?.layers;
        for index in inside {
            layers = &mut layers.get_mut(*index)?.shot.as_mut()?.layers;
        }
        Some(layers)
    }

    fn take(&mut self, parents: &[usize], index: usize) -> Option<Taken> {
        let (order, layer) = if parents.is_empty() {
            self.layers.remove(index)
        } else {
            (0, self.siblings(parents)?.remove(index))
        };
        Some(Taken {
            parents: parents.to_vec(),
            index,
            order,
            layer,
        })
    }

    /// A matte track can show as a picture in its own right just outside
    /// the cue. The probe consumes it, including inside a shot that stays
    /// on screen. Follow the one staged path so repeated shots stay intact.
    fn take_probe_mattes(&mut self, document: &Document, mut layer: &DecodedLayer) -> Vec<Taken> {
        let mut taken = Vec::new();
        let mut path = Vec::new();
        loop {
            // A shape can itself have a matte. Every source lives on
            // this same timeline, even inside a repeated shot.
            let sources =
                std::iter::successors(Some(layer), |item| item.matte.as_ref()?.source.as_deref());
            for item in sources {
                // An inverted empty matte disappears from the rendered
                // layer but the clip still consumes its track.
                let track_id = item.matte.as_ref().map(|matte| matte.track).or_else(|| {
                    document
                        .every_clip()
                        .find(|clip| clip.id == item.clip)?
                        .track_matte
                        .map(|matte| matte.track)
                });
                let Some(track) =
                    track_id.and_then(|id| document.every_track().find(|track| track.id == id))
                else {
                    continue;
                };
                for source in &track.clips {
                    path.push(source.id);
                    if let Some(indices) = self.locate(&path)
                        && let Some((&index, parents)) = indices.split_last()
                    {
                        taken.extend(self.take(parents, index));
                    }
                    path.pop();
                }
            }
            let Some(child) = layer.shot.as_ref().and_then(|shot| shot.layers.first()) else {
                return taken;
            };
            path.push(layer.clip);
            layer = child;
        }
    }

    /// Undo a list of takes, last one first.
    fn put_back(&mut self, taken: Vec<Taken>) {
        for Taken {
            parents,
            index,
            order,
            layer,
        } in taken.into_iter().rev()
        {
            if parents.is_empty() {
                self.layers.insert(index, (order, layer));
            } else if let Some(siblings) = self.siblings(&parents) {
                siblings.insert(index, layer);
            }
        }
    }

    /// Take out every layer over the graphic, in its shot and around it. One
    /// layer may stay, named by its own path.
    fn uncover(&mut self, path: &[usize], keep: Option<&[ClipId]>) -> Vec<Taken> {
        let kept = keep.and_then(|clips| self.locate(clips));
        let mut taken = Vec::new();
        for depth in 0..path.len() {
            let (parents, at) = (&path[..depth], path[depth]);
            let count = if depth == 0 {
                self.layers.len()
            } else {
                self.siblings(parents).map_or(0, |layers| layers.len())
            };
            for index in (at + 1..count).rev() {
                let stays = (kept.as_deref())
                    .and_then(<[usize]>::split_last)
                    .is_some_and(|(last, around)| around == parents && *last == index);
                if !stays {
                    taken.extend(self.take(parents, index));
                }
            }
        }
        taken
    }

    /// The path of every layer over the graphic, topmost first.
    pub(crate) fn layers_over(&self, path: &[ClipId]) -> Vec<Vec<ClipId>> {
        let Some(indexes) = self.locate(path) else {
            return Vec::new();
        };
        let mut over = Vec::new();
        let mut siblings: Vec<&DecodedLayer> = self.layers.iter().map(|(_, it)| it).collect();
        for (depth, index) in indexes.into_iter().enumerate() {
            over.extend((siblings.iter().skip(index + 1).rev()).map(|layer| {
                let around = path[..depth].iter().copied();
                around.chain([layer.clip]).collect::<Vec<_>>()
            }));
            siblings = (siblings[index].shot.iter())
                .flat_map(|shot| &shot.layers)
                .collect();
        }
        over
    }
}

impl FrameRenderer {
    /// Render the frame without the layer at the end of `path`.
    pub(crate) fn render_without_shot_layer(
        &mut self,
        target: FrameTarget<'_>,
        staged: &mut StagedDeliveryLayers,
        path: &[ClipId],
    ) -> Result<DeliveryFrame, MediaError> {
        let indexes = staged.locate(path).ok_or_else(|| not_drawn(path))?;
        self.render_less(target, staged, &indexes)
    }

    /// Render the frame with and without the graphic once nothing covers it,
    /// except the layer `keep` names.
    pub(crate) fn render_uncovered(
        &mut self,
        target: FrameTarget<'_>,
        staged: &mut StagedDeliveryLayers,
        path: &[ClipId],
        keep: Option<&[ClipId]>,
    ) -> Result<[DeliveryFrame; 2], MediaError> {
        let indexes = staged.locate(path).ok_or_else(|| not_drawn(path))?;
        let taken = staged.uncover(&indexes, keep);
        let with = self.render_all(target, staged);
        let without = self.render_less(target, staged, &indexes);
        staged.put_back(taken);
        Ok([with?, without?])
    }

    /// Stage the graphic alone, inside the clips that show it, as its most
    /// visible frame draws it and where another frame places it.
    pub(crate) fn stage_shot_layer_for_boundary(
        &mut self,
        document: &Document,
        path: &[ClipId],
        (visibility_at, placement_at): (TimeCode, TimeCode),
        resolution: (u32, u32),
    ) -> Result<Option<StagedClipLayer>, MediaError> {
        if let Some(inputs) = &self.inputs {
            inputs.check_read_authority()?;
        }
        let _access = crate::locator::enter_retained(self.legacy_media.as_ref())?;
        validate_managed_context(document)?;
        let Some(mut layer) = boundary_layer(document, path, (visibility_at, placement_at))? else {
            return Ok(None);
        };
        without_fade_colour(&mut layer);
        let layer = self.stage_one_layer(
            document,
            layer,
            (document.resolution, resolution),
            RenderScale::FullResolution,
            Video::Decode(DecodeStrategy::Seek),
            &mut std::iter::repeat(0),
            1,
            None,
        )?;
        Ok(Some(StagedClipLayer {
            track_order: clip_track_order(document, layer.clip),
            layer,
        }))
    }

    /// Render the early or lingering graphic at its track position. When
    /// it consumes a visible matte, also render the picture behind the ink
    /// so the matte disappearing cannot supply the probe's contrast.
    pub(crate) fn render_staged_delivery_with_injected(
        &mut self,
        target: FrameTarget<'_>,
        staged: &mut StagedDeliveryLayers,
        injected: &StagedClipLayer,
    ) -> Result<(DeliveryFrame, Option<DeliveryFrame>), MediaError> {
        let taken = staged.take_probe_mattes(target.document, &injected.layer);
        let mut combined = Vec::with_capacity(staged.layers.len() + 1);
        let mut insert_at = None;
        for (order, layer) in &staged.layers {
            if *order > injected.track_order {
                insert_at.get_or_insert(combined.len());
            }
            // A shot can outlast the graphic. Keep its other layers.
            if injected.layer.shot.is_some() || layer.clip != injected.layer.clip {
                combined.push(layer);
            }
        }
        let backdrop = (!taken.is_empty())
            .then(|| self.render_refs(target, &combined))
            .transpose();
        let result = backdrop.and_then(|backdrop| {
            combined.insert(insert_at.unwrap_or(combined.len()), &injected.layer);
            self.render_refs(target, &combined)
                .map(|with| (with, backdrop))
        });
        staged.put_back(taken);
        result
    }

    fn render_all(
        &mut self,
        target: FrameTarget<'_>,
        staged: &StagedDeliveryLayers,
    ) -> Result<DeliveryFrame, MediaError> {
        let layers: Vec<_> = staged.layers.iter().map(|(_, layer)| layer).collect();
        self.render_refs(target, &layers)
    }

    fn render_less(
        &mut self,
        target: FrameTarget<'_>,
        staged: &mut StagedDeliveryLayers,
        path: &[usize],
    ) -> Result<DeliveryFrame, MediaError> {
        let taken = (path.split_last()).and_then(|(last, parents)| staged.take(parents, *last));
        let frame = self.render_all(target, staged);
        staged.put_back(taken.into_iter().collect());
        frame
    }

    pub(super) fn render_refs(
        &self,
        target: FrameTarget<'_>,
        layers: &[&DecodedLayer],
    ) -> Result<DeliveryFrame, MediaError> {
        self.composite_delivery(target, &compositor_layers_from_refs(layers))
            .map_err(|error| attribute_layer_refs(layers, target.at, error))
    }
}

fn not_drawn(path: &[ClipId]) -> MediaError {
    let clip = path.last().map_or(0, |clip| clip.0);
    MediaError::Backend(format!("clip {clip} is not drawn on this frame"))
}

/// The same visible letters and spatial placement for measuring a boundary
/// probe and for drawing it, including the shots that contain the title.
pub(crate) fn boundary_layer(
    document: &Document,
    path: &[ClipId],
    (visibility_at, placement_at): (TimeCode, TimeCode),
) -> Result<Option<TimelineVisualLayer>, MediaError> {
    let Some(mut layer) = only(visual_layers_at(document, visibility_at)?, path) else {
        return Ok(None);
    };
    if placement_at != visibility_at {
        let Some(placement) = only(placement_layers_at(document, placement_at, path)?, path) else {
            return Ok(None);
        };
        place_like(&mut layer, &placement);
    }
    Ok(Some(layer))
}

/// Keep only the path to the graphic and the mattes that shape it.
/// A letter hidden by a matte cannot establish contrast at a cue edge.
fn only(layers: Vec<TimelineVisualLayer>, path: &[ClipId]) -> Option<TimelineVisualLayer> {
    let (clip, inside) = path.split_first()?;
    let mut layer = layers.into_iter().find(|layer| layer.clip() == *clip)?;
    if !inside.is_empty() {
        let TimelineVisualLayer::Composite(shot) = layer.unmatted_mut() else {
            return None;
        };
        shot.layers = vec![only(std::mem::take(&mut shot.layers), inside)?];
    }
    Some(layer)
}

/// Show the layer, and each one inside it, as clearly as a fade from a colour
/// lets it be seen, but without that colour. A fading layer is drawn whole, so
/// the colour would cover everything around the graphic.
fn without_fade_colour(layer: &mut TimelineVisualLayer) {
    let (effects, transition) = layer_effects_and_transition_mut(layer);
    if transition.fade_mix > 0.0 {
        effects.retain(|effect| effect.name != "opacity");
        transition.alpha = 1.0 - transition.fade_mix.min(1.0);
        transition.fade_mix = 0.0;
    }
    if let TimelineVisualLayer::Composite(shot) = layer.unmatted_mut() {
        shot.layers.iter_mut().for_each(without_fade_colour);
    }
}

/// Move the layer, and each one inside it, to where `placement` has it.
fn place_like(layer: &mut TimelineVisualLayer, placement: &TimelineVisualLayer) {
    // Follow a moving shape along with the letters, but never apply a
    // different source clip's transforms across a cut on the matte track.
    if let (TimelineVisualLayer::Matted(visible), TimelineVisualLayer::Matted(at_edge)) =
        (&mut *layer, placement)
        && let (Some(shape), Some(target)) = (&mut visible.matte.source, &at_edge.matte.source)
        && shape.clip() == target.clip()
    {
        place_like(shape, target);
    }
    merge_boundary_placement(layer, placement);
    if let (TimelineVisualLayer::Composite(layer), TimelineVisualLayer::Composite(placement)) =
        (layer.unmatted_mut(), placement.unmatted())
    {
        for child in &mut layer.layers {
            if let Some(target) = placement
                .layers
                .iter()
                .find(|item| item.clip() == child.clip())
            {
                place_like(child, target);
            }
        }
    }
}
