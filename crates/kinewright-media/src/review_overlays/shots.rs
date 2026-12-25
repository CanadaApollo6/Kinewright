//! Checking a caption, title or card drawn inside a composite shot.
//!
//! The comparison is the main timeline's own: the exported frame against the
//! frame with and without the graphic. What differs is how the graphic is
//! found, since one clip may be on screen through several clips.
use std::ops::Range;

use kinewright_core::{
    Clip, ClipContent, ClipId, Document, MediaError, TimeCode, TrackKind,
    output_review::{ReviewExpectations, ReviewOverlay},
};

use crate::{
    compositor::params_for,
    render::{FrameRenderer, FrameTarget, StagedDeliveryLayers},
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
            let ClipContent::Composite(shot) = clip.content else {
                return None;
            };
            tracks = &(document.composites.iter())
                .find(|it| it.id == shot)?
                .tracks;
        }
        found = Some(clip);
    }
    found
}

/// How much of itself the graphic shows on one project frame, through every
/// clip around it. Nothing when it is not on screen.
pub(super) fn visibility_score(
    document: &Document,
    through: &[ClipId],
    element: ClipId,
    at: TimeCode,
) -> Result<f32, String> {
    let layers = visual_layers_at(document, at)
        .map_err(|error| format!("overlay visibility evaluation failed: {error}"))?;
    let mut siblings = layers.as_slice();
    let mut score = 1.0;
    for clip in through.iter().chain([&element]) {
        let Some(layer) = siblings.iter().find(|layer| layer.clip() == *clip) else {
            return Ok(0.0);
        };
        let transition = match layer {
            TimelineVisualLayer::Video(layer) => layer.transition,
            TimelineVisualLayer::Title(layer) => layer.transition,
            TimelineVisualLayer::Solid(layer) => layer.transition,
            TimelineVisualLayer::Adjustment(layer) => layer.transition,
            TimelineVisualLayer::Composite(layer) => layer.transition,
        };
        score *= super::params_visibility(&params_for(layer.effects(), transition));
        siblings = match layer {
            TimelineVisualLayer::Composite(shot) => &shot.layers,
            _ => &[],
        };
    }
    Ok(score)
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
    /// the export with a frame that has the graphic and one that has not.
    pub(super) fn look(
        &mut self,
        renderer: &mut FrameRenderer,
        target: FrameTarget<'_>,
        staged: &mut StagedDeliveryLayers,
        path: &[ClipId],
        measurable: impl Fn(&[u8], &[u8]) -> bool,
    ) -> Result<(), MediaError> {
        let over = staged.layers_over(path);
        let Some(topmost) = over.first() else {
            return Ok(());
        };
        let [with, without] = renderer.render_uncovered(target, staged, path, None)?;
        if !measurable(&with.rgba64le, &without.rgba64le) {
            return Ok(());
        }
        self.frames = self.frames.saturating_add(1);
        if self.by.is_empty() {
            for layer in &over {
                let [with, without] =
                    renderer.render_uncovered(target, staged, path, Some(layer))?;
                if !measurable(&with.rgba64le, &without.rgba64le) {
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
