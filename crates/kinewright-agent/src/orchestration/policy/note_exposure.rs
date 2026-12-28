//! A single exposure proposal on a previously ungraded shot. The writer
//! verifies the note and checkpoint before issuing this restricted scope.
use super::{
    BranchBinding, ClipId, Document, EffectId, MAIN_TIMELINE, Operation, Role, TaskPolicy,
    TaskScope, TrackKind,
};
use kinewright_core::ParamValue;

// Deliberately outside OPERATION_NAMES. A Director's general operation list
// cannot confer this grant, even if the project already has colour effects.
pub(crate) const NOTE_EXPOSURE: &str = "note_exposure";

pub(crate) fn exposure_scope(
    document: &Document,
    base: &BranchBinding,
    id: ClipId,
) -> Option<TaskScope> {
    if document.timeline_id() != MAIN_TIMELINE {
        return None;
    }
    let video = || {
        document
            .tracks
            .iter()
            .filter(|t| t.kind == TrackKind::Video)
    };
    let (track, clip) =
        video().find_map(|t| t.clips.iter().find(|c| c.id == id).map(|c| (t, c)))?;
    if !clip.content.is_media()
        || !clip.plays_in_real_time()
        || !clip.effects.is_empty()
        || !clip.enabled
        || clip.enabled_curve.is_some()
        || clip.transition_in.is_some()
        || clip.track_matte.is_some()
        || !clip.blend_mode.is_normal()
        || clip.parent.is_some()
    {
        return None;
    }
    // Require a single picture throughout the shot, including frames away
    // from the note. This also excludes a layer used by another as its matte.
    let end = clip
        .timeline_start
        .checked_add(document.clip_duration(clip).ok()?)?;
    for other in video().flat_map(|t| &t.clips) {
        if other.id != id
            && other.timeline_start < end
            && other
                .timeline_start
                .checked_add(document.clip_duration(other).ok()?)?
                > clip.timeline_start
        {
            return None;
        }
    }
    let key = format!("track:{}", track.id);
    Some(TaskScope {
        operations: [NOTE_EXPOSURE.to_owned()].into(),
        objects: [
            key.clone(),
            format!("clip:{id}"),
            format!("asset:{}", clip.asset),
            format!("effect:{id}:1"),
        ]
        .into(),
        fields: [
            "clip.effects",
            "effect.id",
            "effect.name",
            "effect.parameters.exposure_milli_stops",
        ]
        .map(str::to_owned)
        .into(),
        tracks: [key].into(),
        bus_sidechain_closure: std::collections::BTreeSet::new(),
        asset_roots: vec![],
        base: base.clone(),
        consent_refs: vec![],
    })
}

impl TaskPolicy {
    pub(super) fn validate_note_exposure(
        &self,
        document: &Document,
        operations: &[Operation],
    ) -> Result<(), String> {
        let refused = || "expected one static exposure correction on the submitted shot".to_owned();
        let [Operation::AddEffect { clip, effect }] = operations else {
            return Err(refused());
        };
        if self.role != Role::Colour
            || exposure_scope(document, &self.scope.base, *clip).as_ref() != Some(&self.scope)
            || effect.id != EffectId(1)
            || effect.name != "primary_correction"
            || !effect.enabled
            || effect.enabled_curve.is_some()
            || !effect.keyframes.is_empty()
            || effect.parameters.len() != 1
            || !matches!(effect.parameters.get("exposure_milli_stops"), Some(ParamValue::Integer(value)) if *value != 0)
        {
            return Err(refused());
        }
        Ok(())
    }
}
