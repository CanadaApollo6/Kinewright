use super::{Error, RoleBounds, capacity, capacity::Heap, encoded_bytes, metrics};
use crate::Operation as O;
use crate::operation::{overwrite, paste};
use crate::{Document, Operation, replay_budget::ReplayBudget};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct DocumentBound {
    pub encoded: u64,
    pub live: u64,
}
impl DocumentBound {
    pub fn measure(document: &Document, bounds: RoleBounds) -> Result<Self, Error> {
        let result = Self::charge(document)?;
        result.check(bounds)?;
        Ok(result)
    }
    pub fn charge(document: &Document) -> Result<Self, Error> {
        let encoded = encoded_bytes(document)?;
        metrics::exact(encoded);
        Ok(Self {
            encoded,
            live: capacity::replay_document_bytes(document)?,
        })
    }
    pub fn check(self, bounds: RoleBounds) -> Result<(), Error> {
        if self.encoded > bounds.document_bytes || self.live > bounds.document_live_bytes {
            Err(Error::DocumentCapacity)
        } else {
            Ok(())
        }
    }
    pub fn grow(
        &mut self,
        growth: Self,
        document: &Document,
        bounds: RoleBounds,
    ) -> Result<(), Error> {
        self.encoded = self.encoded.saturating_add(growth.encoded);
        self.live = self.live.saturating_add(growth.live);
        if self.check(bounds).is_err() {
            *self = Self::measure(document, bounds)?;
        }
        Ok(())
    }
}

fn array_growth<T>(values: &Vec<T>) -> u64 {
    let minimum = if std::mem::size_of::<T>() == 1 {
        8
    } else if std::mem::size_of::<T>() <= 1024 {
        4
    } else {
        1
    };
    let next_len = values.len().saturating_add(1);
    let actual = if values.len() < values.capacity() {
        0
    } else {
        values
            .capacity()
            .saturating_mul(2)
            .max(next_len)
            .max(minimum)
            .saturating_sub(values.capacity())
    };
    let canonical = |len: usize| {
        if len == 0 {
            0
        } else {
            len.checked_next_power_of_two()
                .unwrap_or(usize::MAX)
                .max(minimum)
        }
    };
    let replay = canonical(next_len).saturating_sub(canonical(values.len()));
    // Bound both possible array geometries without copying either one.
    actual.max(replay).saturating_mul(std::mem::size_of::<T>()) as u64
}

/// Separated destinations can cut one heavily automated clip many times.
/// Reserve for both split boundaries, including pieces discarded at the end.
fn overwrite_fan_out(
    timeline: crate::Timeline<'_>,
    covered: Result<overwrite::Covered, crate::OpError>,
) -> Result<(u64, u64), Error> {
    let Ok(covered) = covered else {
        // Core will reject the edit before making any copies.
        return Ok((0, 0));
    };
    let (mut live, mut encoded) = (0_u64, 0_u64);
    for clip in timeline.tracks.iter().flat_map(|track| &track.clips) {
        let Some(ranges) = covered.get(&clip.id) else {
            continue;
        };
        let copies = (ranges.len() as u64).saturating_mul(2);
        let bytes = clip
            .heap()?
            .saturating_add(std::mem::size_of::<crate::Clip>() as u64);
        live = live.saturating_add(bytes.saturating_mul(2).saturating_mul(copies));
        encoded = encoded.saturating_add(
            encoded_bytes(clip)?
                .saturating_add(256)
                .saturating_mul(copies),
        );
    }
    Ok((live, encoded))
}

/// A crop is one more effect on every clip that would be stretched.
fn crop_fan_out(document: &Document, resolution: (u32, u32)) -> (u64, u64) {
    let stretched = crate::size_change(document, resolution, true).stretched;
    let clips: std::collections::HashSet<_> = stretched.into_iter().map(|(_, id)| id).collect();
    let arrays: u64 = document
        .every_clip()
        .filter(|clip| clips.contains(&clip.id))
        .map(|clip| array_growth(&clip.effects).saturating_add(1024))
        .fold(0, u64::saturating_add);
    (arrays, (clips.len() as u64).saturating_mul(512))
}

/// Breaking a shot apart gives every track it lands on the mix of the track
/// that played it, automation and all.
fn break_fan_out(
    document: &Document,
    tracks: &[crate::Track],
    mix: &crate::AudioMix,
    clips: &[crate::ClipId],
) -> Result<(u64, u64), Error> {
    let (mut live, mut encoded) = (0_u64, 0_u64);
    for track in tracks {
        for clip in track.clips.iter().filter(|clip| clips.contains(&clip.id)) {
            let crate::ClipContent::Composite(id) = clip.content else {
                continue;
            };
            let Some(shot) = document.composite(id) else {
                continue;
            };
            let landing = shot.tracks.len() as u64;
            for entry in mix.tracks.iter().filter(|entry| entry.track == track.id) {
                let owned = entry.heap()?.saturating_mul(2);
                live = live.saturating_add(owned.saturating_mul(landing));
                encoded = encoded.saturating_add(encoded_bytes(entry)?.saturating_mul(landing));
            }
        }
    }
    Ok((live, encoded))
}

#[allow(
    clippy::too_many_lines,
    reason = "exhaustive growth classification for all operation kinds"
)]
pub(super) fn reservation(
    document: &Document,
    operation: &Operation,
    size: DocumentBound,
    budget: &mut ReplayBudget,
) -> Result<DocumentBound, Error> {
    metrics::reservation();
    let copied = crate::replay_budget::operation_workspace_bytes(operation, size.live)
        .map_err(|_| Error::Capacity)?;
    let copied_encoded = crate::replay_budget::operation_workspace_bytes(operation, size.encoded)
        .map_err(|_| Error::Capacity)?;
    let payload = operation.heap()?;
    let encoded = encoded_bytes(operation)?;
    // An edit inside a shot grows that shot's lists instead of the document's.
    let shot = match operation {
        O::InComposite { composite, .. } => document.composite(*composite),
        _ => None,
    };
    let tracks = shot.map_or(&document.tracks, |shot| &shot.tracks);
    let markers = shot.map_or(&document.markers, |shot| &shot.markers);
    let mix = shot.map_or(&document.audio_mix, |shot| &shot.audio_mix);
    let timeline = shot
        .and_then(|shot| document.composite_timeline(shot.id))
        .unwrap_or_else(|| document.timeline());
    let operation = operation.edit();
    let (fan_live, fan_encoded) = match operation {
        O::BreakComposite { clips } => break_fan_out(document, tracks, mix, clips)?,
        O::OverwriteMove { moves } => {
            overwrite_fan_out(timeline, overwrite::coverage(timeline, moves))?
        }
        O::PasteClips {
            mode: crate::ThreePointMode::Overwrite,
            clips,
            remove,
        } => overwrite_fan_out(timeline, paste::coverage(timeline, clips, remove))?,
        O::SetProjectFormat {
            resolution,
            keep_shapes: true,
            ..
        } => crop_fan_out(document, *resolution),
        _ => (0, 0),
    };
    let copied = copied.saturating_add(fan_live);
    let copied_encoded = copied_encoded.saturating_add(fan_encoded);
    let growth = match operation {
        O::SetMotionTrack { .. }
        | O::SetEffectParam { .. }
        | O::SetEffectKeyframes { .. }
        | O::SetClipEnabledCurve { .. }
        | O::SetClipGainEnvelope { .. }
        | O::SetTitleParam { .. }
        | O::SetTitleRevealCurve { .. }
        | O::SetMarkerParam { .. }
        | O::SetTemplateFields { .. }
        | O::SetAudioMaster { .. } => DocumentBound {
            encoded: encoded.saturating_mul(4).saturating_add(256),
            // Replacements own their complete new payload. BTreeMap insertion
            // has at most the registered parameter set's small node overhead.
            live: payload.saturating_mul(4).saturating_add(4096),
        },
        O::AddAsset { .. }
        | O::AddLutAsset { .. }
        | O::AddMarker { .. }
        | O::AddTrack { .. }
        | O::UpsertBin { .. }
        | O::UpsertStringOut { .. }
        | O::UpsertSyncGroup { .. }
        | O::UpsertAudioBus { .. }
        | O::SetTrackMix { .. }
        | O::SetTrackAutomation { .. } => {
            let arrays = match operation {
                O::AddAsset { .. } => array_growth(&document.media_pool),
                O::AddLutAsset { .. } => array_growth(&document.lut_assets),
                O::AddMarker { .. } => array_growth(markers),
                O::AddTrack { .. } => array_growth(tracks),
                O::UpsertBin { .. } => array_growth(&document.catalog.bins),
                O::UpsertStringOut { .. } => array_growth(&document.catalog.string_outs),
                O::UpsertSyncGroup { .. } => array_growth(&document.catalog.sync_groups),
                O::UpsertAudioBus { .. } => array_growth(&mix.buses),
                O::SetTrackMix { .. } | O::SetTrackAutomation { .. } => array_growth(&mix.tracks),
                _ => unreachable!(),
            };
            DocumentBound {
                encoded: encoded.saturating_mul(4).saturating_add(256),
                live: arrays
                    .saturating_add(payload.saturating_mul(4))
                    .saturating_add(4096),
            }
        }

        O::SetTrackSyncLock { .. } | O::SetEffectEnabled { .. } | O::SetClipEnabled { .. } => {
            DocumentBound {
                encoded: 20,
                live: 0,
            }
        }
        O::RemoveTrack { .. }
        | O::DeleteClip { .. }
        | O::RemoveMarker { .. }
        | O::RemoveEffect { .. }
        | O::RemoveBin { .. }
        | O::RemoveStringOut { .. }
        | O::RemoveSyncGroup { .. }
        | O::RemoveAudioBus { .. }
        | O::RemoveLutAsset { .. }
        | O::RemoveComposite { .. }
        | O::ClearEffectKeyframes { .. }
        | O::RemoveTransition { .. }
        | O::UnlinkClips { .. }
        | O::MoveMarker { .. }
        | O::SetClipAudio { .. }
        | O::SetClipSpeed { .. }
        | O::SetClipBlendMode { .. }
        | O::SetClipTrackMatte { .. }
        | O::SetSolidColor { .. }
        | O::SetAssetColorDescription { .. }
        | O::SetColorContext { .. }
        | O::SetPanLaw { .. } => DocumentBound {
            encoded: encoded
                .saturating_mul(4)
                .saturating_add(copied_encoded)
                .saturating_add(256),
            live: 0,
        },
        // Keep this conservative fallback until growth observations include
        // enclosing Vec capacities and implicit clip/automation fan-out. A
        // touched-clip payload alone misses an allocation when a full track's
        // clip array doubles. Looking up every affected clip here would add a
        // document walk. The transition-capacity guards cover the fallback;
        // smaller growth terms need maintained maxima or kernel observations.
        O::RelinkAsset { .. }
        | O::SetAssetBin { .. }
        | O::AddClip { .. }
        | O::AddTitle { .. }
        | O::SplitClip { .. }
        | O::TrimClip { .. }
        | O::MoveClip { .. }
        | O::OverwriteMove { .. }
        | O::PasteClips { .. }
        | O::SetProjectFormat { .. }
        | O::ThreePointEdit { .. }
        | O::PatchedThreePointEdit { .. }
        | O::SlipClip { .. }
        | O::RollEdit { .. }
        | O::SlideClip { .. }
        | O::ReplaceClip { .. }
        | O::FitToFill { .. }
        | O::RippleDeleteClip { .. }
        | O::RippleInsertGap { .. }
        | O::LinkClips { .. }
        | O::AddEffect { .. }
        | O::InsertEffect { .. }
        | O::UpsertEffectKeyframe { .. }
        | O::RemoveEffectKeyframe { .. }
        | O::CopyClipAttributes { .. }
        | O::ConvertLegacyLook { .. }
        | O::AddTransition { .. }
        | O::AddFreezeFrame { .. }
        | O::AddAdjustmentClip { .. }
        | O::AddSolidClip { .. }
        | O::AddComposite { .. }
        | O::RenameComposite { .. }
        | O::AddCompositeClip { .. }
        | O::MakeComposite { .. }
        | O::BreakComposite { .. }
        | O::InComposite { .. } => DocumentBound {
            encoded: encoded
                .saturating_mul(4)
                .saturating_add(copied_encoded)
                .saturating_add(256),
            // The existing table reserves source copies; this also covers a
            // touched array's geometric reallocation and its new owned payload.
            live: size
                .live
                .saturating_add(payload.saturating_mul(4))
                .saturating_add(copied)
                .saturating_add(4096),
        },
    };
    let working = size
        .live
        .checked_mul(3)
        .and_then(|n| n.checked_add(copied))
        .and_then(|n| n.checked_add(payload.saturating_mul(4)))
        .ok_or(Error::Capacity)?;
    budget.check_known(working).map_err(|_| Error::Capacity)?;
    Ok(growth)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn touched_clip_payload_misses_full_track_array_growth() {
        let cases: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/support/history_operation_cases.json"
        ))
        .unwrap();
        let mut document: Document =
            serde_json::from_value(cases["SplitClip"]["document"].clone()).unwrap();
        let mut template = document.tracks[0].clips[0].clone();
        template.effects.clear();
        document.tracks[0].clips = (0..4)
            .map(|index| {
                let mut clip = template.clone();
                clip.id = crate::ClipId(index + 1);
                clip.timeline_start = crate::TimeCode(i64::try_from(index).unwrap() * 100);
                clip
            })
            .collect();
        document.tracks[0].clips.shrink_to_fit();
        document.recompute_duration().unwrap();
        let before = capacity::document_bytes(&document).unwrap();
        let clip_payload = document.tracks[0].clips[0].heap().unwrap();
        let enclosing_growth = array_growth(&document.tracks[0].clips);
        O::SplitClip {
            clip: crate::ClipId(1),
            at: crate::TimeCode(20),
        }
        .apply(&mut document)
        .unwrap();
        let after = capacity::document_bytes(&document).unwrap();
        assert!(after - before >= enclosing_growth);
        assert!(
            after - before > 2 * clip_payload,
            "TOUCHED_PAYLOAD_MISSES_ENCLOSING_ARRAY"
        );
        assert!(
            enclosing_growth >= 4 * std::mem::size_of::<crate::Clip>() as u64,
            "FULL_TRACK_ARRAY_GROWTH"
        );
    }
}
