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

/// A crop is one more effect on every clip that would be stretched. It is
/// measured like the document will be, so the two cannot differ.
fn crop_fan_out(document: &Document, resolution: (u32, u32)) -> Result<(u64, u64), Error> {
    let crop = crate::project_format::largest_crop();
    let owned = crop.measured(capacity::Allocation::ReplaySafe)?;
    let saved = encoded_bytes(&crop)?.saturating_add(1);
    let (mut live, mut encoded) = (0_u64, 0_u64);
    let resize = crate::project_format::Resize::new(document, resolution);
    for clip in crate::project_format::clips_that_grow(document, &resize) {
        // A first effect also gives the list a block of its own.
        let block = if clip.effects.is_empty() { 16 } else { 0 };
        live = (live.saturating_add(array_growth(&clip.effects)))
            .saturating_add(block)
            .saturating_add(owned);
        encoded = encoded.saturating_add(saved);
    }
    Ok((live, encoded))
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

/// Taking away or cutting a clip can point every layer that follows it at
/// another part, whose number is longer.
fn relink_fan_out(timeline: crate::Timeline<'_>) -> u64 {
    const LONGEST_ID: u64 = 20;
    let clips = timeline.tracks.iter().flat_map(|track| &track.clips);
    let links = clips.filter(|clip| clip.parent_clip().is_some()).count();
    LONGEST_ID.saturating_mul(links as u64)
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
    // A split copies clip data only. Keep the project colour maps charged
    // once in the candidate, without multiplying their reserved roots across
    // every clip scratch buffer. The two root charges are fixed even when a
    // map is empty. Leave all additional map nodes in the conservative bound.
    let project_roots = if matches!(operation, O::SplitClip { .. }) {
        crate::ColorManagement::default().heap()?
    } else {
        0
    };
    let scratch = size
        .live
        .checked_sub(project_roots)
        .ok_or(Error::Capacity)?;
    let copied = crate::replay_budget::operation_workspace_bytes(operation, scratch)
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
        // Creation fills the whole parameter map even when the operation
        // carries no effects. Reserve the same defaults replay will add.
        O::AddModelClip { .. } => {
            let controls = vec![crate::model_look::default_effect(crate::EffectId(1))];
            (
                controls.measured(capacity::Allocation::ReplaySafe)?,
                encoded_bytes(&controls)?,
            )
        }
        O::AddParticleClip { preset, .. } => {
            let emitter = vec![preset.emitter(crate::EffectId(1))];
            (
                emitter.measured(capacity::Allocation::ReplaySafe)?,
                encoded_bytes(&emitter)?,
            )
        }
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
        } => crop_fan_out(document, *resolution)?,
        _ => (0, 0),
    };
    let relinked = match operation {
        O::DeleteClip { .. }
        | O::RippleDeleteClip { .. }
        | O::SplitClip { .. }
        | O::OverwriteMove { .. }
        | O::PasteClips { .. }
        | O::ThreePointEdit { .. }
        | O::PatchedThreePointEdit { .. } => relink_fan_out(timeline),
        _ => 0,
    };
    let fan_encoded = fan_encoded.saturating_add(relinked);
    let copied = copied.saturating_add(fan_live);
    let copied_encoded = copied_encoded.saturating_add(fan_encoded);
    let growth = match operation {
        O::SetMotionTrack { .. }
        | O::SetBlenderScene {
            previous_sha256: Some(_),
            ..
        }
        | O::UpdateModelAsset { .. }
        | O::SetModelScreen { .. }
        | O::SetModelCamera { .. }
        | O::SetColorContext { .. }
        | O::SetEffectParam { .. }
        | O::SetEffectKeyframes { .. }
        | O::SetClipEnabledCurve { .. }
        | O::SetClipGainEnvelope { .. }
        | O::SetClipTimeRemap { .. }
        | O::SetTitleParam { .. }
        | O::SetTitleRevealCurve { .. }
        | O::SetTitleAnimation { .. }
        | O::SetMarkerParam { .. }
        | O::SetTemplateFields { .. }
        | O::SetClipParent { .. }
        | O::SetAudioMaster { .. } => DocumentBound {
            encoded: encoded.saturating_mul(4).saturating_add(256),
            // Replacements own their complete new payload. BTreeMap insertion
            // has at most the registered parameter set's small node overhead.
            live: payload.saturating_mul(4).saturating_add(4096),
        },
        O::AddAsset { .. }
        | O::SetBlenderScene {
            previous_sha256: None,
            ..
        }
        | O::AddModelAsset { .. }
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
                O::SetBlenderScene { .. } => array_growth(&document.blender_scenes),
                O::AddModelAsset { .. } => array_growth(&document.model_assets),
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
        O::SwapTracks { .. }
        | O::RemoveTrack { .. }
        | O::DeleteClip { .. }
        | O::RemoveMarker { .. }
        | O::RemoveEffect { .. }
        | O::RemoveBin { .. }
        | O::RemoveStringOut { .. }
        | O::RemoveSyncGroup { .. }
        | O::RemoveAudioBus { .. }
        | O::RemoveModelAsset { .. }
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
        | O::SetShapeKind { .. }
        | O::SetAssetColorDescription { .. }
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
        | O::AddSampleAudio { .. }
        | O::EditSampleAudio { .. }
        | O::AddClip { .. }
        | O::AddTitle { .. }
        | O::SplitClip { .. }
        | O::TrimClip { .. }
        | O::TrimRemappedClip { .. }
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
        | O::AddShapeClip { .. }
        | O::AddModelClip { .. }
        | O::AddParticleClip { .. }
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
    let working = scratch
        .checked_mul(3)
        .and_then(|n| n.checked_add(project_roots))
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

    use crate::{Clip, ClipContent, ClipId, Command, Effect, EffectId, ParamValue, TimeCode};

    #[test]
    fn model_reservation_covers_generated_controls_inside_a_shot() {
        let cases: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/support/history_operation_cases.json"
        ))
        .unwrap();
        let mut doc: Document =
            serde_json::from_value(cases["AddModelClip"]["document"].clone()).unwrap();
        let shot = crate::CompositeId(1);
        O::AddComposite {
            composite: shot,
            name: "Phone".into(),
        }
        .apply(&mut doc)
        .unwrap();
        let track = doc.tracks.remove(0);
        O::AddTrack { track }.inside(shot).apply(&mut doc).unwrap();
        let mut partial = crate::model_look::default_effect(EffectId(42));
        partial.parameters.retain(|name, _| name == "lens_mm");
        for effects in [Vec::new(), vec![partial]] {
            let add = O::AddModelClip {
                model_asset: crate::ModelAssetId(1),
                track: crate::TrackId(1),
                timeline_start: TimeCode::ZERO,
                duration: TimeCode(1),
                effects,
            }
            .inside(shot);
            let size = DocumentBound::charge(&doc).unwrap();
            let mut budget = ReplayBudget::workspace(u64::MAX).unwrap();
            let reserved = reservation(&doc, &add, size, &mut budget).unwrap();
            let mut after = doc.clone();
            add.apply(&mut after).unwrap();
            let grown = DocumentBound::charge(&after).unwrap();
            assert!(size.live + reserved.live >= grown.live);
            assert!(size.encoded + reserved.encoded >= grown.encoded);
        }
    }

    #[test]
    fn particle_reservation_covers_implicit_and_partial_emitters() {
        let mut document = Document::default();
        document.tracks.push(crate::Track {
            id: crate::TrackId(1),
            kind: crate::TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        });
        for preset in crate::ParticlePreset::ALL {
            let mut partial = preset.emitter(EffectId(42));
            partial.parameters.clear();
            partial
                .parameters
                .insert("seed".into(), ParamValue::Integer(i32::MAX.into()));
            for (supplied, effects) in [("implicit", Vec::new()), ("partial", vec![partial])] {
                let add = O::AddParticleClip {
                    track: crate::TrackId(1),
                    timeline_start: TimeCode::ZERO,
                    duration: TimeCode(1),
                    preset,
                    effects,
                };
                let size = DocumentBound::charge(&document).unwrap();
                let mut budget = ReplayBudget::workspace(u64::MAX).unwrap();
                let reserved = reservation(&document, &add, size, &mut budget).unwrap();
                let mut after = document.clone();
                add.apply(&mut after).unwrap();
                let grown = DocumentBound::charge(&after).unwrap();
                assert!(
                    size.live + reserved.live >= grown.live,
                    "{preset:?} {supplied} live"
                );
                assert!(
                    size.encoded + reserved.encoded >= grown.encoded,
                    "{preset:?} {supplied} encoded"
                );
            }
        }
    }

    /// `count` clips of wide footage, 256 on a track, with these effects.
    fn footage(count: u64, effects: &[Effect]) -> Document {
        let cases: serde_json::Value = serde_json::from_str(include_str!(
            "../../tests/support/history_operation_cases.json"
        ))
        .unwrap();
        let mut document: Document =
            serde_json::from_value(cases["SetProjectFormat"]["document"].clone()).unwrap();
        let track = document.tracks[0].clone();
        document.tracks.clear();
        for first in (0..count).step_by(256) {
            let mut track = track.clone();
            track.id = crate::TrackId(first / 256 + 1);
            track.clips = (first..count.min(first + 256))
                .map(|index| {
                    let at = i64::try_from(index % 256).unwrap();
                    let span = TimeCode::ZERO..TimeCode(1);
                    let id = ClipId(index + 1);
                    let mut clip = Clip::showing(id, ClipContent::Media, span, TimeCode(at));
                    clip.asset = crate::AssetId(1);
                    clip.effects = effects.to_vec();
                    clip
                })
                .collect();
            document.tracks.push(track);
        }
        document.recompute_duration().unwrap();
        capacity::padded_baseline(&document)
    }

    fn effect(id: u64, name: &str, parameters: &[(&str, i64)]) -> Effect {
        Effect {
            id: EffectId(id),
            name: name.to_owned(),
            parameters: (parameters.iter())
                .map(|(name, value)| ((*name).to_owned(), ParamValue::Integer(*value)))
                .collect(),
            keyframes: std::collections::BTreeMap::new(),
            enabled: true,
            enabled_curve: None,
        }
    }

    fn portrait() -> O {
        O::SetProjectFormat {
            resolution: (1080, 1920),
            fps: crate::Rational::new(30, 1).unwrap(),
            keep_shapes: true,
        }
    }

    /// What replay measures more of afterwards, in memory and saved.
    fn growth(document: &Document) -> (u64, u64) {
        let size = |document: &Document| {
            let bound = DocumentBound::charge(document).unwrap();
            (bound.live, bound.encoded)
        };
        let mut after = capacity::copy_document(document);
        portrait().apply(&mut after).unwrap();
        let (before, after) = (size(document), size(&after));
        // A crop that takes the new shape can be shorter to save.
        (after.0 - before.0, after.1.saturating_sub(before.1))
    }

    /// Plain clips take exactly what is reserved, so that a crop that grows is
    /// noticed here, and so is a reservation that is too large.
    #[test]
    fn crops_are_reserved_as_replay_measures_them() {
        for count in [1, 128, 2_816] {
            let document = footage(count, &[]);
            let (live, encoded) = crop_fan_out(&document, (1080, 1920)).unwrap();
            let measured = growth(&document);
            assert_eq!(live, measured.0, "{count} clips");
            assert!(
                encoded >= measured.1,
                "{count} clips: {encoded} {measured:?}"
            );
            assert!(
                encoded < measured.1 * 2,
                "{count} clips: {encoded} {measured:?}"
            );
        }
        let blur = |id| effect(id, "opacity", &[("percent", 50)]);
        for (what, effects) in [
            ("room for one more", vec![blur(1)]),
            ("a full list", (1..=4).map(blur).collect()),
            (
                "a crop to change",
                vec![effect(
                    1,
                    "reframe",
                    &[("target_aspect_basis_points", 17_778)],
                )],
            ),
            ("a crop without a shape", vec![effect(1, "reframe", &[])]),
            (
                "a width of its own",
                vec![effect(1, "transform", &[("scale_x_percent", 50)])],
            ),
        ] {
            let document = footage(300, &effects);
            let (live, encoded) = crop_fan_out(&document, (1080, 1920)).unwrap();
            let measured = growth(&document);
            assert!(live >= measured.0, "{what}: {live} {measured:?}");
            assert!(encoded >= measured.1, "{what}: {encoded} {measured:?}");
        }
        // A larger frame of the same shape crops nothing.
        let document = footage(3, &[]);
        assert_eq!(crop_fan_out(&document, (3840, 2160)).unwrap(), (0, 0));
    }

    /// A still that is scaled with the one that shapes it can take two numbers
    /// it did not store.
    #[test]
    fn a_fit_takes_no_more_than_a_crop() {
        let mut document = footage(257, &[]);
        document.media_pool[0].resolution = Some((1200, 900));
        let (x, y, fine) = crate::scale_to_frame_fit((1200, 900), document.resolution);
        let fit = [
            ("scale_x_percent", x),
            ("scale_y_percent", y),
            ("scale_fine_hundredths", fine),
        ];
        document.tracks[0].clips[0].effects = vec![effect(1, "transform", &fit[..1])];
        document.tracks[1].clips[0].effects = vec![effect(1, "transform", &fit)];
        document.tracks[0].clips[0].track_matte = Some(crate::TrackMatte {
            track: crate::TrackId(2),
            channel: crate::MatteChannel::Alpha,
            invert: false,
        });
        document.tracks[0].clips.truncate(1);
        document.tracks[0].clips.shrink_to_fit();
        document.recompute_duration().unwrap();
        let document = capacity::padded_baseline(&document);
        let mut after = document.clone();
        portrait().apply(&mut after).unwrap();
        let stored = |document: &Document| document.tracks[0].clips[0].effects[0].parameters.len();
        assert_eq!((stored(&document), stored(&after)), (1, 3));
        let (live, encoded) = crop_fan_out(&document, (1080, 1920)).unwrap();
        let measured = growth(&document);
        assert!(live >= measured.0 && encoded >= measured.1, "{measured:?}");
    }

    /// The running bound covers the document, and a crop on every clip that
    /// would pass the limit is refused instead of kept and never opened again.
    #[test]
    fn a_new_size_never_leaves_a_document_that_cannot_be_opened() {
        use super::super::{History, RetentionPolicy};
        for (count, fits) in [(1, true), (128, true), (2_816, true), (3_072, false)] {
            let mut history = History::new(
                footage(count, &[]),
                RetentionPolicy::Fold,
                RoleBounds::ORDINARY,
            )
            .unwrap();
            let before = history.document().clone();
            let result = history.execute(Command::Do(portrait()));
            assert_eq!(result.is_ok(), fits, "{count} clips: {:?}", result.err());
            let live = capacity::replay_document_bytes(history.document()).unwrap();
            assert!(history.document_bound().decoded >= live, "{count} clips");
            assert!(live <= RoleBounds::ORDINARY.document_live_bytes);
            assert_eq!(*history.document() == before, !fits);
        }
    }

    /// Deleting one part of a clip points its layers at the other, whose number
    /// can be nineteen digits longer.
    #[test]
    fn a_deletion_reserves_for_every_layer_that_follows_another_part() {
        let mut document = footage(2_000, &[]);
        let part = ClipId(u64::MAX - 1);
        document.tracks[0].clips[1].id = part;
        // The second clip goes on where the first ends, as after a cut.
        document.tracks[0].clips[1].source_range = TimeCode(1)..TimeCode(2);
        for clip in document
            .tracks
            .iter_mut()
            .flat_map(|track| &mut track.clips)
        {
            if clip.id != ClipId(1) && clip.id != part {
                clip.parent = Some(Box::new(crate::ParentLink {
                    clip: Some(ClipId(1)),
                    ..crate::ParentLink::default()
                }));
            }
        }
        let size = DocumentBound::charge(&document).unwrap();
        let delete = O::DeleteClip { clip: ClipId(1) };
        let mut budget = ReplayBudget::workspace(u64::MAX).unwrap();
        let reserved = reservation(&document, &delete, size, &mut budget).unwrap();
        let mut after = capacity::copy_document(&document);
        delete.apply(&mut after).unwrap();
        let grown = DocumentBound::charge(&after).unwrap().encoded - size.encoded;
        assert!(grown > 30_000, "{grown}");
        assert!(reserved.encoded >= grown, "{} {grown}", reserved.encoded);
    }
}
