//! Checking a caption, title or card drawn inside a composite shot.
//!
//! The comparison is the main timeline's own: the exported frame against the
//! frame with and without the graphic. What differs is how the graphic is
//! found, since one clip may be on screen through several clips.
use std::ops::Range;

use kinewright_core::{
    Clip, ClipId, Document, ExportCancellation, MediaError, TimeCode, TrackKind,
    output_review::{ReviewExpectations, ReviewOverlay},
};

use super::Shown;
use crate::{
    render::{FrameRenderer, FrameTarget, StagedDeliveryLayers, shot_raster},
    review_shot_bounds::drawn_params,
    timeline::{TimelineVisualLayer, visual_layers_at},
};

/// The clip at the end of a path, if each clip before it shows the next.
pub(super) fn clip_on_path<'a>(document: &'a Document, path: &[ClipId]) -> Option<&'a Clip> {
    let mut tracks = &document.tracks;
    let mut found = None;
    for (depth, id) in path.iter().enumerate() {
        let clip = (tracks.iter())
            .filter(|track| track.kind == TrackKind::Video)
            .flat_map(|track| &track.clips)
            .find(|clip| clip.id == *id)?;
        if depth + 1 < path.len() {
            tracks = &document.composite(clip.content.pictured_shot()?)?.tracks;
        }
        found = Some(clip);
    }
    found
}

/// How much of itself the graphic shows on one project frame, through every
/// clip around it. The timing probe keeps the matte from the chosen frame.
pub(super) fn shown(
    document: &Document,
    through: &[ClipId],
    element: ClipId,
    at: TimeCode,
    raster: (u32, u32),
) -> Result<Shown, String> {
    let layers = visual_layers_at(document, at)
        .map_err(|error| format!("overlay visibility evaluation failed: {error}"))?;
    let mut siblings = layers.as_slice();
    let (mut authored, mut drawn) = (document.resolution, raster);
    let mut whole = Shown {
        score: 1.0,
        moving: false,
        mask_area: 1.0,
    };
    for clip in through.iter().chain([&element]) {
        let Some(layer) = siblings.iter().find(|layer| layer.clip() == *clip) else {
            whole.score = 0.0;
            return Ok(whole);
        };
        // A fade from a colour hides what the layer shows behind that colour.
        let shown = 1.0 - layer.transition().fade_mix.clamp(0.0, 1.0);
        let params = drawn_params(layer);
        whole.score *= shown * super::params_visibility(&params);
        whole.mask_area *= params.mask_area_for_timing(layer.effects(), None);
        // Prefer an open frame of a matte wipe. This is a ranking hint,
        // never evidence of visible ink. Inversion reverses the opening,
        // so stop at that point and let the rendered comparison decide.
        let mut shaped = layer;
        while let TimelineVisualLayer::Matted(wrapper) = shaped {
            if wrapper.matte.invert {
                break;
            }
            let Some(source) = wrapper.matte.source.as_deref() else {
                whole.mask_area = 0.0;
                break;
            };
            let shape = drawn_params(source);
            whole.mask_area *= shape.mask_area_for_timing(source.effects(), None)
                * super::params_visibility(&shape);
            shaped = source;
        }
        siblings = match layer.unmatted() {
            TimelineVisualLayer::Composite(shot) => {
                drawn = shot_raster(shot.resolution, authored, drawn);
                authored = shot.resolution;
                &shot.layers
            }
            TimelineVisualLayer::Title(title) => {
                let letters = Shown::of(&title.title, drawn);
                whole.score *= letters.score;
                whole.moving = letters.moving;
                &[]
            }
            _ => &[],
        };
    }
    Ok(whole)
}

/// The output frames an overlay is expected on, from the first to past the
/// last, whether or not its place on them is known.
pub(super) fn expected_frames(
    overlay: &ReviewOverlay,
    expectations: &ReviewExpectations,
    total_frames: u64,
) -> Range<u64> {
    let mut frames = (overlay.visible.iter()).filter_map(|run| {
        super::output_span_to_frames(&run.output, expectations.output_fps, total_frames)
    });
    let Some(first) = frames.next() else {
        return 0..0;
    };
    frames.fold(first, |all, run| {
        all.start.min(run.start)..all.end.max(run.end)
    })
}

/// Whether the reviewed version draws something over a graphic. A frame on
/// which the graphic changes nothing may be faint or covered: only one that
/// can be measured once nothing is over it was covered.
#[derive(Default)]
pub(super) struct Cover {
    frames: u64,
    by: Vec<ClipId>,
}

impl Cover {
    /// Look at one frame that could not be measured. `measurable` compares
    /// the export with a frame that has the graphic and one that has not. Each
    /// layer over the graphic may take two more renders, so a stop is noticed
    /// before every pair.
    pub(super) fn look(
        &mut self,
        renderer: &mut FrameRenderer,
        target: FrameTarget<'_>,
        staged: &mut StagedDeliveryLayers,
        path: &[ClipId],
        cancellation: &ExportCancellation,
        measurable: impl Fn(&[u8], &[u8]) -> bool,
    ) -> Result<(), MediaError> {
        let over = staged.layers_over(path);
        let Some(topmost) = over.first() else {
            return Ok(());
        };
        let mut measurable_with = |keep: Option<&[ClipId]>| {
            if cancellation.is_cancelled() {
                return Err(MediaError::Cancelled);
            }
            let [with, without] = renderer.render_uncovered(target, staged, path, keep)?;
            Ok(measurable(&with.rgba64le, &without.rgba64le))
        };
        if !measurable_with(None)? {
            return Ok(());
        }
        self.frames = self.frames.saturating_add(1);
        if self.by.is_empty() {
            for layer in &over {
                if !measurable_with(Some(layer))? {
                    self.by.clone_from(layer);
                    return Ok(());
                }
            }
            // Only together do they hide it. Any of them is a place to start.
            self.by.clone_from(topmost);
        }
        Ok(())
    }

    pub(super) const fn frames(&self) -> u64 {
        self.frames
    }

    /// The layer to blame when covered frames are most of the lost ones.
    pub(super) fn explains(&self, unmeasurable: u64) -> Option<Vec<ClipId>> {
        (self.frames > 0 && self.frames.saturating_mul(2) >= unmeasurable).then(|| self.by.clone())
    }
}
