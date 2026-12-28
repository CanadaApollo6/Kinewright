//! Head-scoped feedback mapping. Core and the checkpoint publisher own lineage.
#![allow(clippy::missing_errors_doc)]

use crate::{
    bundle::{BundleError, ProjectBundle},
    bundle_records::{BranchCheckpoint, ObjectRef, OccurrenceId},
    studio_records::{
        CommentResolution, FeedbackRevision, ResolveFeedback, SpatialStatus, TemporalStatus,
    },
};
use kinewright_core::{
    Clip, ClipContent, ClipId, CompositeId, Document, MAIN_TIMELINE, Rational, TimeCode, Timeline,
    TrackKind,
};
use kinewright_media::{
    TimelineVideoLayer, TimelineVisualLayer, video_layers_at, visual_layers_at,
};
use std::{collections::BTreeSet, ops::Range};

/// The most places one comment may map to before the answer is refused.
const MAX_CANDIDATES: usize = 512;

/// A script owner supplies mappings for one exact request, after validating its beat map.
/// A replacement take can map meaning while leaving spatial resolution unresolved.
pub trait FeedbackBeatOwner {
    fn candidates(
        &self,
        request: &ResolveFeedback,
        original: &FeedbackRevision,
        candidate: &BranchCheckpoint,
    ) -> Result<Vec<MappedFrame>, BundleError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappedFrame {
    pub clip: ClipId,
    pub frame: i64,
}

/// The marked source frame maps once in the candidate. Both cuts place
/// that use of the recording directly on a main timeline video track.
/// A split gives each piece a new identity. Speed curves can skip frames
/// between identical source bounds, so neither cut may use one here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetainedPlacement {
    pub clip: ClipId,
    /// Compares source in and out points only. Speed, effects and visibility can differ.
    pub same_source_range: bool,
}

pub struct MappedFeedback {
    pub resolution: CommentResolution,
    pub candidates: Vec<MappedFrame>,
    pub original_frame: i64,
    pub original_frame_proof: ObjectRef,
    /// A proposal only. The saved strokes and frame proof remain untouched.
    pub proposed_points: Option<Vec<[f64; 2]>>,
    same_placement: Option<RetainedPlacement>,
    _pin: crate::store::StorePin,
}

impl MappedFeedback {
    /// Evidence about the selected use of the recording. Grants no edit rights.
    #[must_use]
    pub fn same_placement(&self) -> Option<RetainedPlacement> {
        self.same_placement
    }
}

impl ProjectBundle {
    /// Read both immutable checkpoints, never the current Core or selected UI version.
    #[allow(
        clippy::too_many_lines,
        reason = "Temporal and spatial outcomes share one pinned pair of checkpoints"
    )]
    pub fn resolve_feedback(
        &self,
        request: &ResolveFeedback,
        beats: Option<&dyn FeedbackBeatOwner>,
    ) -> Result<MappedFeedback, BundleError> {
        let original = self.read_feedback(&request.comment_revision_ref)?;
        let revision = &original.revision;
        let snapshot = self.read_snapshot(&revision.anchor.snapshot)?;
        let pin = self.store().pin(&[
            request.comment_revision_ref.clone(),
            snapshot.descriptor.checkpoint_ref.clone(),
            request.candidate_checkpoint_ref.clone(),
        ])?;
        let checkpoint = self
            .store()
            .read_record::<BranchCheckpoint>(&request.candidate_checkpoint_ref)?;
        let origin = self
            .store()
            .read_record::<Document>(&snapshot.descriptor.document_ref)?;
        let candidate = self
            .store()
            .read_record::<Document>(&checkpoint.document_ref)?;
        let original_checkpoint = self
            .store()
            .read_record::<BranchCheckpoint>(&snapshot.descriptor.checkpoint_ref)?;
        let old_reader = original_checkpoint
            .open(self.store(), self.history_pool())?
            .into_reader()?;
        let depth = old_reader.history().undo().len();
        let old_boundary = old_reader.into_boundary(depth)?;
        let old_lineage = old_boundary.lineage();
        let old_matches = revision.anchor.target.as_ref().is_some_and(|target| {
            old_lineage.occurrences.get(&target.local_clip_id) == target.occurrence_id.as_ref()
                && target.occurrence_id.is_some()
        });
        // Mapping needs only the target's ancestor identities from the old
        // checkpoint, and which clips stood beside it, not its whole
        // document/history while the new one opens.
        // Each copied identity has two validated 32-byte IDs. 512 bytes per
        // slot covers its typed value, owned strings and allocation slack.
        let slots = old_lineage.split_ancestry.len() + 1;
        let bytes = u64::try_from(slots + old_lineage.occurrences.len())
            .ok()
            .and_then(|n| n.checked_mul(512))
            .ok_or(BundleError::Capacity("feedback ancestor proof"))?;
        let charge = self.store().reserve_read(0, bytes, false)?;
        let mut ancestors = Vec::with_capacity(slots);
        if let Some(mut next) = revision
            .anchor
            .target
            .as_ref()
            .and_then(|t| t.occurrence_id.as_ref())
        {
            for _ in 0..slots {
                ancestors.push(next.clone());
                let Some((_, parent, _)) = old_lineage
                    .split_ancestry
                    .iter()
                    .find(|(child, _, _)| child == next)
                else {
                    break;
                };
                next = parent;
            }
        }
        let beside: BTreeSet<_> = old_lineage.occurrences.values().cloned().collect();
        let old = charge.hold((ancestors, beside));
        let (old_ancestors, beside) = &*old;
        drop(old_boundary);
        let new_reader = checkpoint
            .open(self.store(), self.history_pool())?
            .into_reader()?;
        let future = revision
            .anchor
            .target
            .as_ref()
            .and_then(|target| target.occurrence_id.as_ref())
            .is_some_and(|occurrence| new_reader.occurrence_in_redo(occurrence));
        let broke_shots = new_reader.broke_shots();
        let depth = new_reader.history().undo().len();
        let new_boundary = new_reader.into_boundary(depth)?;
        let new_lineage = new_boundary.lineage();
        let mut result = MappedFeedback {
            resolution: CommentResolution {
                original_ref: request.comment_revision_ref.clone(),
                candidate_head: checkpoint.head_id.clone(),
                temporal: TemporalStatus::Unresolved,
                spatial: SpatialStatus::Unresolved,
                evidence_refs: vec![
                    revision.frame_proof_ref.clone(),
                    snapshot.descriptor.checkpoint_ref.clone(),
                    request.candidate_checkpoint_ref.clone(),
                ],
            },
            candidates: vec![],
            original_frame: revision.anchor.frame,
            original_frame_proof: revision.frame_proof_ref.clone(),
            proposed_points: None,
            same_placement: None,
            _pin: pin,
        };
        let Some(target) = &revision.anchor.target else {
            return Ok(result);
        };
        let Some(occurrence) = &target.occurrence_id else {
            return Ok(result);
        };
        if !old_matches
            || revision.anchor.snapshot.document_hash != snapshot.descriptor.document_ref.sha256
            || revision.anchor.fps.numerator != origin.fps.numerator()
            || revision.anchor.fps.denominator != origin.fps.denominator()
        {
            return Ok(result);
        }
        let old_layers = shown_footage(&origin, TimeCode(revision.anchor.frame))?;
        let Some(old_layer) = old_layers
            .iter()
            .find(|l| l.source.clip == target.local_clip_id)
        else {
            return Ok(result);
        };
        if target
            .local_frame
            .is_some_and(|f| f != old_layer.source.source_at.0)
        {
            return Ok(result);
        }
        let Some(old_asset) = origin.asset(old_layer.source.asset) else {
            return Ok(result);
        };
        let old_inputs = self
            .store()
            .read_input_manifest(&snapshot.descriptor.input_manifest_ref)?;
        let new_inputs = self
            .store()
            .read_input_manifest(&checkpoint.input_manifest_ref)?;
        let old_entries: Vec<_> = old_inputs
            .entries
            .iter()
            .filter(|entry| entry.matches_media_asset(old_asset))
            .collect();
        let [old_entry] = old_entries.as_slice() else {
            return Ok(result);
        };
        if old_asset.source_fingerprint.content_sha256.is_none()
            || old_asset.source_fingerprint.byte_len.is_none()
            || revision.anchor.source_ref.as_ref().is_some_and(|r| {
                Some(&r.sha256) != old_asset.source_fingerprint.content_sha256.as_ref()
                    || Some(r.byte_length) != old_asset.source_fingerprint.byte_len
            })
        {
            return Ok(result);
        }
        // Undo can leave the occurrence only in redo; absent ancestry cannot prove removal.
        let mut removal_proven = !future;
        let any_shot = !(origin.composites.is_empty() && candidate.composites.is_empty());
        // A clip moved into a composite shot is still in the film wherever that
        // shot is shown, so every timeline is searched and mapped back.
        for timeline in candidate.timelines() {
            let clips = timeline
                .tracks
                .iter()
                .flat_map(|track| track.clips.iter().map(move |clip| (track.kind, clip)));
            for (kind, clip) in clips {
                let Some(current) = new_lineage.occurrences.get(&clip.id) else {
                    removal_proven = false;
                    continue;
                };
                let Some(asset) = candidate.asset(clip.asset) else {
                    continue;
                };
                if !descends_from(current, occurrence, new_lineage)
                    && !old_ancestors.iter().any(|ancestor| ancestor == current)
                {
                    // Breaking a shot apart leaves copies with no recorded
                    // parent. A clip that came later and shows the same frame
                    // is one if the command that made it did that. When that
                    // command is out of the undo window, it may be one.
                    let made = (
                        current.branch_origin.clone(),
                        current.creation_batch_id.clone(),
                    );
                    if removal_proven
                        && kind == TrackKind::Video
                        && !beside.contains(current)
                        && asset.source_fingerprint == old_asset.source_fingerprint
                        && clip.source_range.contains(&old_layer.source.source_at)
                        && broke_shots.get(&made).copied().unwrap_or(any_shot)
                    {
                        removal_proven = false;
                    }
                    continue;
                }
                if asset.source_fingerprint != old_asset.source_fingerprint
                    || !new_inputs
                        .entries
                        .iter()
                        .any(|entry| entry == *old_entry && entry.matches_media_asset(asset))
                {
                    continue;
                }
                // The shot survives even if a trim, a disabled layer or a
                // composite hides the frame on which the note was made.
                removal_proven = false;
                let at = old_layer.source.source_at;
                if !clip.source_range.contains(&at) {
                    continue;
                }
                let wanted = at..TimeCode(at.0.saturating_add(1));
                let shown = shown_frames(clip, &wanted, asset.fps, timeline.fps)?;
                let frames = main_frames(&candidate, timeline, shown)?;
                for frame in frames {
                    let layers = shown_footage(&candidate, frame)?;
                    if layers.iter().any(|l| {
                        l.source.clip == clip.id && l.source.source_at == old_layer.source.source_at
                    }) {
                        if result.candidates.len() >= MAX_CANDIDATES {
                            return Err(BundleError::Capacity("feedback mapping candidates"));
                        }
                        result.candidates.push(MappedFrame {
                            clip: clip.id,
                            frame: frame.0,
                        });
                    }
                }
            }
        }
        let source_mapping = !result.candidates.is_empty();
        if !source_mapping
            && request.beat_map_ref.is_some()
            && revision.anchor.script_beat_id.is_some()
            && let Some(beats) = beats
        {
            result.candidates = beats.candidates(request, revision, &checkpoint)?;
            if result.candidates.len() > MAX_CANDIDATES {
                return Err(BundleError::Capacity("feedback beat candidates"));
            }
            result.candidates.retain(|c| {
                c.frame >= 0
                    && c.frame < candidate.duration.0
                    && shown_footage(&candidate, TimeCode(c.frame))
                        .is_ok_and(|layers| layers.iter().any(|l| l.source.clip == c.clip))
            });
        }
        result.candidates.sort_by_key(|c| (c.frame, c.clip));
        result.candidates.dedup();
        result.resolution.temporal = match result.candidates.as_slice() {
            [] if !removal_proven => TemporalStatus::Unresolved,
            [] if request.beat_map_ref.is_some() && beats.is_none() => TemporalStatus::Unresolved,
            [] => TemporalStatus::Removed,
            [one] if source_mapping && one.frame == revision.anchor.frame => TemporalStatus::Exact,
            [_] => TemporalStatus::Mapped,
            _ => TemporalStatus::Ambiguous,
        };
        if source_mapping
            && let [one] = result.candidates.as_slice()
            && new_lineage.occurrences.get(&one.clip) == Some(occurrence)
            && let Some(before) = main_video_clip(&origin, target.local_clip_id)
            && let Some(after) = main_video_clip(&candidate, one.clip)
            && before.time_remap.is_none()
            && after.time_remap.is_none()
        {
            result.same_placement = Some(RetainedPlacement {
                clip: one.clip,
                same_source_range: before.source_range == after.source_range,
            });
        }
        if result.resolution.temporal == TemporalStatus::Removed {
            result.resolution.spatial = SpatialStatus::Removed;
        } else if source_mapping && let [one] = result.candidates.as_slice() {
            let new_layers = video_layers_at(&candidate, TimeCode(one.frame))
                .map_err(|e| BundleError::Corrupt(e.to_string()))?;
            if let [new_layer] = new_layers.as_slice()
                // The clip itself must be the whole picture: a shot around it
                // adds a transform these points are not mapped through, and a
                // track matte can leave the point out of the picture.
                && visual_layers_at(&origin, TimeCode(revision.anchor.frame))
                    .is_ok_and(|layers| matches!(layers.as_slice(), [TimelineVisualLayer::Video(_)]))
                && visual_layers_at(&candidate, TimeCode(one.frame))
                    .is_ok_and(|layers| matches!(layers.as_slice(), [TimelineVisualLayer::Video(_)]))
                && origin.resolution == candidate.resolution
                && revision.anchor.raster_size == [origin.resolution.0, origin.resolution.1]
                && revision.anchor.orientation == crate::studio_records::Orientation::Upright
                && old_layer.transition == new_layer.transition
                && old_layer.transition == kinewright_media::TransitionRenderParams::default()
                && old_layer.blend_mode == new_layer.blend_mode
                && old_layer.blend_mode == kinewright_core::BlendMode::Normal
                && candidate.asset(new_layer.source.asset) == Some(old_asset)
            {
                let original_points = self.store().read_evidence(&revision.strokes_ref)?;
                let points = drawn_points(&original_points)?;
                if let Some(mapped) = kinewright_media::map_feedback_geometry(
                    &old_layer.effects,
                    &new_layer.effects,
                    revision.anchor.raster_size,
                    &points,
                ) {
                    result.resolution.spatial = if old_layer.effects == new_layer.effects {
                        SpatialStatus::Exact
                    } else {
                        SpatialStatus::Transformed
                    };
                    result.proposed_points = Some(mapped);
                }
            }
        }
        Ok(result)
    }
}

fn main_video_clip(document: &Document, clip: ClipId) -> Option<&Clip> {
    document
        .timelines()
        .find(|timeline| timeline.id == MAIN_TIMELINE)?
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Video)
        .flat_map(|track| &track.clips)
        .find(|each| each.id == clip)
}

/// The footage in the picture at a main-timeline frame, bottom to top, with
/// what composite shots show there after it.
fn shown_footage(
    document: &Document,
    at: TimeCode,
) -> Result<Vec<TimelineVideoLayer>, BundleError> {
    let corrupt = |error: kinewright_core::MediaError| BundleError::Corrupt(error.to_string());
    let mut footage = video_layers_at(document, at).map_err(corrupt)?;
    if document.composites.is_empty() {
        return Ok(footage);
    }
    // Held frames are left out, as `video_layers_at` leaves them out.
    let held: BTreeSet<_> = document
        .every_clip()
        .filter(|clip| matches!(clip.content, ClipContent::Freeze(_)))
        .map(|clip| clip.id)
        .collect();
    let mut shots: Vec<_> = visual_layers_at(document, at)
        .map_err(corrupt)?
        .into_iter()
        .filter(|layer| {
            matches!(
                layer,
                TimelineVisualLayer::Composite(_) | TimelineVisualLayer::Matted(_)
            )
        })
        .collect();
    while let Some(layer) = shots.pop() {
        match layer {
            TimelineVisualLayer::Composite(shot) => shots.extend(shot.layers),
            // Footage that only shapes another clip still counts as there.
            TimelineVisualLayer::Matted(matted) => {
                shots.push(*matted.layer);
                shots.extend(matted.matte.source.map(|source| *source));
            }
            TimelineVisualLayer::Video(layer) if !held.contains(&layer.source.clip) => {
                footage.push(layer);
            }
            _ => {}
        }
    }
    Ok(footage)
}

/// Every run of frames of its own timeline on which a clip shows the `wanted`
/// frames of its source. One that never changes speed has a single run, empty
/// when it skips them. One that does can show them more than once.
fn shown_frames(
    clip: &Clip,
    wanted: &Range<TimeCode>,
    from: Rational,
    to: Rational,
) -> Result<Vec<Range<TimeCode>>, BundleError> {
    let runs = kinewright_core::clip_time_map(from, clip)
        .and_then(|map| map.showing(&clip.source_range, wanted, to))
        .map_err(|error| BundleError::Corrupt(error.to_string()))?;
    let at = |local| clip.timeline_start.checked_add(local);
    Ok(runs
        .into_iter()
        .filter_map(|run| Some(at(run.start)?..at(run.end)?))
        .collect())
}

/// The first main timeline frame of every place some frames of a timeline are
/// shown: themselves there, or wherever the shot is, through any in between.
fn main_frames(
    document: &Document,
    timeline: Timeline<'_>,
    shown: Vec<Range<TimeCode>>,
) -> Result<Vec<TimeCode>, BundleError> {
    let mut seen: BTreeSet<(CompositeId, TimeCode, TimeCode)> = (shown.iter())
        .map(|shown| (timeline.id, shown.start, shown.end))
        .collect();
    let mut next = (shown.into_iter().rev())
        .map(|shown| (timeline.id, timeline.fps, shown))
        .collect::<Vec<_>>();
    let mut frames = Vec::new();
    while let Some((id, fps, shown)) = next.pop() {
        if id == MAIN_TIMELINE {
            frames.push(shown.start);
            continue;
        }
        for outer in document.timelines() {
            for clip in outer.tracks.iter().flat_map(|track| &track.clips) {
                // A shot can be trimmed to begin part-way through the frames.
                let start = shown.start.max(clip.source_range.start);
                let end = shown.end.min(clip.source_range.end);
                if clip.content != ClipContent::Composite(id) || start >= end {
                    continue;
                }
                for shown in shown_frames(clip, &(start..end), fps, outer.fps)? {
                    if !shown.is_empty() && seen.insert((outer.id, shown.start, shown.end)) {
                        if seen.len() > MAX_CANDIDATES {
                            return Err(BundleError::Capacity("feedback mapping candidates"));
                        }
                        next.push((outer.id, outer.fps, shown));
                    }
                }
            }
        }
    }
    Ok(frames)
}

/// Every point of a strokes evidence, in order. Admission accepts flat point
/// pairs and the Studio's list of strokes alike (`validate_strokes`).
fn drawn_points(bytes: &[u8]) -> Result<Vec<[f64; 2]>, BundleError> {
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Drawn {
        Points(Vec<[f64; 2]>),
        Strokes(Vec<Vec<[f64; 2]>>),
    }
    match serde_json::from_slice(bytes).map_err(|e| BundleError::Corrupt(e.to_string()))? {
        Drawn::Points(points) => Ok(points),
        Drawn::Strokes(strokes) => Ok(strokes.concat()),
    }
}

fn descends_from(
    current: &OccurrenceId,
    origin: &OccurrenceId,
    lineage: &crate::operation_history::Lineage,
) -> bool {
    let mut next = current;
    // The persisted, bounded ancestry owns the edges. The bound also refuses cycles.
    for _ in 0..=lineage.split_ancestry.len() {
        if next == origin {
            return true;
        }
        let Some((_, parent, _)) = lineage
            .split_ancestry
            .iter()
            .find(|(child, _, _)| child == next)
        else {
            return false;
        };
        next = parent;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Studio drawings are lists of strokes; older evidence is flat points.
    #[test]
    fn c10_drawn_points_reads_points_and_strokes() {
        assert_eq!(
            drawn_points(b"[[0.25,0.75]]").unwrap(),
            vec![[0.25, 0.75]],
            "C10_FLAT_POINTS"
        );
        assert_eq!(
            drawn_points(b"[[[0.25,0.25],[0.5,0.4]],[[0.75,0.6]]]").unwrap(),
            vec![[0.25, 0.25], [0.5, 0.4], [0.75, 0.6]],
            "C10_STUDIO_STROKES"
        );
        assert!(drawn_points(b"[0.25]").is_err(), "C10_NOT_POINTS");
    }
}
