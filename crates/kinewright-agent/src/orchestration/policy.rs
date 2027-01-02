//! Pure operation policy. This is scope validation, not an H3 authorization grant.
//! Original Kinewright implementation; no upstream source was translated.
//!
//! Scope strings are exact, with no wildcards. Objects use `track:1`, `clip:2`,
//! `effect:2:3` (clip then effect), `asset:4`, `bus:5`, `mix:1`, `marker:6`,
//! `bin:7`, `string_out:8`, `sync_group:9`, `lut:10`, `composite:11`, `model:12`, or
//! `document`. An edit inside a composite shot needs that shot's
//! `composite:11` and everything the same edit needs outside one. An edit that
//! moves a clip needs every layer that follows it. Tracks use
//! `track:1`; the routing closure uses `track:1` and `bus:5`. Fields use model
//! names such as `clip.audio_gain_tenth_db`, `track.clips`, `mix.gain_tenth_db`,
//! `effect.parameters.percent`, and `effect.keyframes.percent`. Collection
//! membership is a field too, for example `document.tracks` or `document.buses`.
//! Creation/deletion requires the object's persisted fields and its membership
//! field. Generated clip/effect identities must be explicitly admitted; a run's
//! top scope admits a few new clips, tracks and shots (`director_scope`).

mod note_exposure;
pub(crate) use note_exposure::{NOTE_EXPOSURE, exposure_scope};

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

use kinewright_core::{
    AudioBusId, CarriedLayers, Clip, ClipId, ColorNodeKind, CompositeId, CompositeShot, Document,
    Effect, EffectId, MAIN_TIMELINE, Operation, Track, TrackId, TrackKind, apply_batch,
    effect_compatibility_stage, effect_descriptor, is_audio_effect,
};
use serde::Serialize;
use serde_json::{Map, Value};

use super::orchestration_records::{BranchBinding, Role, TaskScope};

#[derive(Debug, Clone)]
pub struct TaskPolicy {
    pub role: Role,
    pub scope: TaskScope,
}

macro_rules! operation_names {
    ($($variant:ident => $name:literal),+ $(,)?) => {
        pub(crate) const OPERATION_NAMES: &[&str] = &[$($name),+];

        /// Return the compact schema name, exhaustively covering Core operations.
        #[must_use]
        pub fn operation_name(operation: &Operation) -> &'static str {
            match operation {
                Operation::OverwriteMove { .. } => "overwrite_move",
                Operation::SetMotionTrack { .. } => "set_motion_track",
                Operation::SwapTracks { .. } => "swap_tracks",
                Operation::PasteClips { .. } => "paste_clips",
                Operation::AddModelAsset { .. } => "add_model_asset",
                Operation::UpdateModelAsset { .. } => "update_model_asset",
                Operation::RemoveModelAsset { .. } => "remove_model_asset",
                Operation::SetBlenderScene { .. } => "set_blender_scene",
                Operation::AddSampleAudio { .. } => "add_sample_audio",
                Operation::EditSampleAudio { .. } => "edit_sample_audio",
                $(Operation::$variant { .. } => $name),+
            }
        }
    };
}

operation_names! {
    AddAsset => "add_asset", RelinkAsset => "relink_asset",
    SetAssetColorDescription => "set_asset_color_description",
    SetColorContext => "set_color_context", UpsertBin => "upsert_bin",
    RemoveBin => "remove_bin", SetAssetBin => "set_asset_bin",
    UpsertStringOut => "upsert_string_out", RemoveStringOut => "remove_string_out",
    UpsertSyncGroup => "upsert_sync_group", RemoveSyncGroup => "remove_sync_group",
    UpsertAudioBus => "upsert_audio_bus", RemoveAudioBus => "remove_audio_bus",
    SetAudioMaster => "set_audio_master", SetPanLaw => "set_pan_law",
    AddTrack => "add_track", RemoveTrack => "remove_track",
    SetTrackSyncLock => "set_track_sync_lock", SetTrackMix => "set_track_mix",
    SetTrackAutomation => "set_track_automation", AddClip => "add_clip",
    AddTitle => "add_title", SplitClip => "split_clip", TrimClip => "trim_clip",
    MoveClip => "move_clip", ThreePointEdit => "three_point_edit",
    PatchedThreePointEdit => "patched_three_point_edit", SlipClip => "slip_clip",
    RollEdit => "roll_edit", SlideClip => "slide_clip", ReplaceClip => "replace_clip",
    FitToFill => "fit_to_fill", DeleteClip => "delete_clip",
    RippleDeleteClip => "ripple_delete_clip", RippleInsertGap => "ripple_insert_gap",
    LinkClips => "link_clips", UnlinkClips => "unlink_clips", AddMarker => "add_marker",
    RemoveMarker => "remove_marker", MoveMarker => "move_marker",
    AddEffect => "add_effect", InsertEffect => "insert_effect",
    RemoveEffect => "remove_effect", SetEffectParam => "set_effect_param",
    SetEffectKeyframes => "set_effect_keyframes", ClearEffectKeyframes => "clear_effect_keyframes",
    UpsertEffectKeyframe => "upsert_effect_keyframe", RemoveEffectKeyframe => "remove_effect_keyframe",
    SetEffectEnabled => "set_effect_enabled", SetClipEnabled => "set_clip_enabled",
    SetClipEnabledCurve => "set_clip_enabled_curve", CopyClipAttributes => "copy_clip_attributes",
    ConvertLegacyLook => "convert_legacy_look", AddLutAsset => "add_lut_asset",
    RemoveLutAsset => "remove_lut_asset", SetTitleParam => "set_title_param",
    SetTitleRevealCurve => "set_title_reveal_curve", SetTitleAnimation => "set_title_animation",
    SetClipAudio => "set_clip_audio", SetClipGainEnvelope => "set_clip_gain_envelope",
    AddTransition => "add_transition", RemoveTransition => "remove_transition",
    SetMarkerParam => "set_marker_param", AddFreezeFrame => "add_freeze_frame",
    SetClipSpeed => "set_clip_speed", SetClipBlendMode => "set_clip_blend_mode",
    AddAdjustmentClip => "add_adjustment_clip", AddSolidClip => "add_solid_clip",
    SetSolidColor => "set_solid_color",
    AddComposite => "add_composite", RenameComposite => "rename_composite",
    SetTemplateFields => "set_template_fields",
    RemoveComposite => "remove_composite", AddCompositeClip => "add_composite_clip",
    MakeComposite => "make_composite", BreakComposite => "break_composite",
    InComposite => "in_composite", SetClipTrackMatte => "set_clip_track_matte",
    SetProjectFormat => "set_project_format",
    SetClipTimeRemap => "set_clip_time_remap", TrimRemappedClip => "trim_remapped_clip",
    SetClipParent => "set_clip_parent",
    AddShapeClip => "add_shape_clip", SetShapeKind => "set_shape_kind",
    AddModelClip => "add_model_clip", SetModelScreen => "set_model_screen",
    SetModelCamera => "set_model_camera",
    AddParticleClip => "add_particle_clip",
}

#[derive(Clone, Copy)]
enum Domain {
    Editorial,
    Motion,
    Audio,
    Colour,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum TaskBatchError {
    #[error("{0}")]
    Refused(String),
    #[error("operation {number} ({name}): {error}")]
    Core {
        number: usize,
        name: &'static str,
        error: kinewright_core::BatchError,
    },
}

impl TaskPolicy {
    /// Validate every declared target and every intermediate Core effect on a
    /// private document. The supplied document is never mutated, even on success.
    /// Callers must repeat this check at commit/replay/merge against the bound cut.
    /// Base identity, credentials, expiry, and input leases remain host checks.
    ///
    /// # Errors
    /// Refuses empty batches, unknown scope vocabulary, role/scope escapes,
    /// unsupported input acquisition, and invalid Core operations.
    pub fn validate_batch(
        &self,
        document: &Document,
        operations: &[Operation],
    ) -> Result<(), String> {
        self.validate_batch_typed(document, operations)
            .map_err(|error| error.to_string())
    }

    pub(crate) fn validate_batch_typed(
        &self,
        document: &Document,
        operations: &[Operation],
    ) -> Result<(), TaskBatchError> {
        use TaskBatchError::Refused;
        self.validate_scope().map_err(Refused)?;
        if operations.is_empty() {
            return Err(Refused("empty operation batch".into()));
        }
        if self.role == Role::Reviewer {
            return Err(Refused("reviewer is mutation-free".into()));
        }
        let exposure = self.scope.operations.contains(NOTE_EXPOSURE);
        if exposure {
            self.validate_note_exposure(document, operations)
                .map_err(Refused)?;
        }
        let mut private = document.clone();
        for (index, operation) in operations.iter().enumerate() {
            let number = index + 1;
            let name = operation_name(operation);
            let refused =
                |reason: String| Refused(format!("operation {number} ({name}): {reason}"));
            // An edit inside a shot needs the grant for that edit, so
            // `in_composite` alone allows nothing.
            let edit = operation_name(operation.edit());
            if !(self.scope.operations.contains(edit) || (exposure && edit == "add_effect")) {
                return Err(refused(format!("operation outside scope: {edit}")));
            }
            let mut tracks = BTreeSet::new();
            self.validate_operation(&private, operation, &mut tracks)
                .map_err(refused)?;
            let before = private.clone();
            apply_batch(&mut private, std::slice::from_ref(operation)).map_err(|error| {
                TaskBatchError::Core {
                    number,
                    name,
                    error,
                }
            })?;
            self.validate_changes(&before, &private, &mut tracks)
                .map_err(refused)?;
            let audio_operation = matches!(
                operation.edit(),
                Operation::UpsertAudioBus { .. }
                    | Operation::RemoveAudioBus { .. }
                    | Operation::SetAudioMaster { .. }
                    | Operation::SetPanLaw { .. }
                    | Operation::SetTrackMix { .. }
                    | Operation::SetTrackAutomation { .. }
                    | Operation::SetClipAudio { .. }
                    | Operation::SetClipGainEnvelope { .. }
            );
            let edited = audio_operation.then(|| operation.timeline(before.timeline_id()));
            self.validate_sound(&before, &private, &tracks, edited)
                .map_err(refused)?;
        }
        Ok(())
    }

    pub(crate) fn validate_history_change(
        &self,
        before: &Document,
        after: &Document,
    ) -> Result<(), String> {
        self.validate_scope()?;
        if self.role == Role::Reviewer {
            return Err("reviewer is mutation-free".into());
        }
        let mut tracks = BTreeSet::new();
        self.validate_changes(before, after, &mut tracks)?;
        self.validate_sound(before, after, &tracks, None)
    }
    fn validate_scope(&self) -> Result<(), String> {
        for operation in &self.scope.operations {
            let restricted_colour = operation == NOTE_EXPOSURE
                && self.role == Role::Colour
                && self.scope.operations.len() == 1;
            if !restricted_colour && !OPERATION_NAMES.contains(&operation.as_str()) {
                return Err(format!("unknown operation scope: {operation}"));
            }
        }
        for object in &self.scope.objects {
            if !known_object(object) {
                return Err(format!("unknown object scope: {object}"));
            }
        }
        for field in &self.scope.fields {
            if !known_field(field) {
                return Err(format!("unknown field scope: {field}"));
            }
        }
        for track in &self.scope.tracks {
            if !numbered(track, "track") {
                return Err(format!("unknown track scope: {track}"));
            }
        }
        for member in &self.scope.bus_sidechain_closure {
            if !numbered(member, "track") && !numbered(member, "bus") {
                return Err(format!("unknown routing scope: {member}"));
            }
        }
        Ok(())
    }

    fn allow(&self, domain: Domain) -> Result<(), String> {
        let allowed = match self.role {
            Role::Director => true,
            Role::Editor => matches!(domain, Domain::Editorial),
            Role::Motion => matches!(domain, Domain::Motion),
            Role::Audio => matches!(domain, Domain::Audio),
            Role::Colour => matches!(domain, Domain::Colour),
            Role::Reviewer => false,
        };
        if allowed {
            Ok(())
        } else {
            Err("operation outside role domain".into())
        }
    }

    fn object(&self, object: &str) -> Result<(), String> {
        if self.scope.objects.contains(object) {
            Ok(())
        } else {
            Err(format!("object outside scope: {object}"))
        }
    }

    fn fields(&self, fields: &[&str]) -> Result<(), String> {
        for field in fields {
            if !known_field(field) || !self.scope.fields.contains(*field) {
                return Err(format!("field outside scope: {field}"));
            }
        }
        Ok(())
    }

    fn track(
        &self,
        document: &Document,
        id: TrackId,
        tracks: &mut BTreeSet<TrackId>,
    ) -> Result<(), String> {
        let track = document
            .tracks
            .iter()
            .find(|track| track.id == id)
            .ok_or_else(|| format!("missing track: {id}"))?;
        self.track_value(track, tracks)
    }

    fn track_value(&self, track: &Track, tracks: &mut BTreeSet<TrackId>) -> Result<(), String> {
        let key = format!("track:{}", track.id);
        self.object(&key)?;
        if !self.scope.tracks.contains(&key) {
            return Err(format!("track outside scope: {key}"));
        }
        let kind_allowed = match self.role {
            Role::Audio => track.kind == TrackKind::Audio,
            Role::Motion | Role::Colour => track.kind == TrackKind::Video,
            Role::Director | Role::Editor => true,
            Role::Reviewer => false,
        };
        if !kind_allowed {
            return Err(format!("track kind outside role: {key}"));
        }
        tracks.insert(track.id);
        Ok(())
    }

    fn track_clips(&self, document: &Document, id: TrackId) -> Result<(), String> {
        if let Some(track) = document.tracks.iter().find(|track| track.id == id) {
            for clip in &track.clips {
                self.object(&format!("clip:{}", clip.id))?;
            }
        }
        Ok(())
    }

    fn clip<'a>(
        &self,
        document: &'a Document,
        id: ClipId,
        tracks: &mut BTreeSet<TrackId>,
    ) -> Result<&'a Clip, String> {
        self.object(&format!("clip:{id}"))?;
        let (track, clip) = document
            .tracks
            .iter()
            .find_map(|track| {
                track
                    .clips
                    .iter()
                    .find(|clip| clip.id == id)
                    .map(|clip| (track, clip))
            })
            .ok_or_else(|| format!("missing clip: {id}"))?;
        self.track_value(track, tracks)?;
        match &clip.content {
            kinewright_core::ClipContent::Adjustment => {
                self.adjustment_targets(document, track.id, tracks)?;
            }
            kinewright_core::ClipContent::Model(model) => {
                self.object(&format!("model:{}", model.asset()))?;
            }
            _ => {}
        }
        Ok(clip)
    }

    fn adjustment_targets(
        &self,
        document: &Document,
        owner: TrackId,
        tracks: &mut BTreeSet<TrackId>,
    ) -> Result<(), String> {
        for track in document.tracks.iter().take_while(|track| track.id != owner) {
            if track.kind == TrackKind::Video {
                self.track_value(track, tracks)?;
                for clip in &track.clips {
                    self.object(&format!("clip:{}", clip.id))?;
                }
            }
        }
        Ok(())
    }

    fn effect<'a>(
        &self,
        document: &'a Document,
        clip: ClipId,
        id: EffectId,
        tracks: &mut BTreeSet<TrackId>,
    ) -> Result<&'a Effect, String> {
        self.object(&format!("effect:{clip}:{id}"))?;
        let effect = self
            .clip(document, clip, tracks)?
            .effects
            .iter()
            .find(|effect| effect.id == id)
            .ok_or_else(|| format!("missing effect: {clip}:{id}"))?;
        self.allow(effect_domain(&effect.name)?)?;
        Ok(effect)
    }

    fn effect_value(&self, effect: &Effect) -> Result<(), String> {
        self.allow(effect_domain(&effect.name)?)?;
        self.effect_contents(effect)
    }

    fn effect_contents(&self, effect: &Effect) -> Result<(), String> {
        effect_domain(&effect.name)?;
        if effect.name == "cube_lut" {
            return Err("file-backed cube_lut requires input authority".into());
        }
        for name in effect.parameters.keys().chain(effect.keyframes.keys()) {
            Self::effect_parameter(effect, name)?;
        }
        if let Some(kinewright_core::ParamValue::Integer(id)) =
            effect.parameters.get("lut_asset_id")
        {
            self.object(&format!("lut:{id}"))?;
        }
        if let Some(curve) = effect.keyframes.get("lut_asset_id") {
            for key in &curve.keyframes {
                self.object(&format!("lut:{}", key.value))?;
            }
        }
        Ok(())
    }

    fn effect_parameter(effect: &Effect, name: &str) -> Result<(), String> {
        if name != "enabled"
            && effect_descriptor(&effect.name)
                .and_then(|descriptor| descriptor.parameter(name))
                .is_none()
        {
            return Err(format!("unknown effect parameter: {}.{name}", effect.name));
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    fn validate_operation(
        &self,
        document: &Document,
        operation: &Operation,
        tracks: &mut BTreeSet<TrackId>,
    ) -> Result<(), String> {
        match operation {
            Operation::AddAsset { .. }
            | Operation::RelinkAsset { .. }
            | Operation::AddModelAsset { .. }
            | Operation::UpdateModelAsset { .. }
            | Operation::RemoveModelAsset { .. }
            | Operation::SetBlenderScene { .. }
            | Operation::AddLutAsset { .. } => {
                return Err("import/relink requires host input authority".into());
            }
            Operation::SetAssetColorDescription { asset, .. } => {
                self.allow(Domain::Colour)?;
                self.object(&format!("asset:{asset}"))?;
                self.fields(&["asset.color_description", "asset.assumed_from"])?;
                // The asset looks different everywhere it is used, shots
                // included.
                for id in timeline_ids(document) {
                    let view = opened(document, id)?;
                    for clip in view.tracks.iter().flat_map(|track| &track.clips) {
                        if clip.content.references_asset() && clip.asset == *asset {
                            self.shot(id)?;
                            self.clip(&view, clip.id, tracks)?;
                        }
                    }
                }
            }
            Operation::SetColorContext { .. } => {
                self.allow(Domain::Colour)?;
                self.object("document")?;
                self.fields(&["document.color_context"])?;
                for timeline in document.timelines() {
                    for track in timeline.tracks {
                        if track.kind == TrackKind::Video {
                            self.shot(timeline.id)?;
                            self.track_value(track, tracks)?;
                            for clip in &track.clips {
                                self.object(&format!("clip:{}", clip.id))?;
                            }
                        }
                    }
                }
            }
            Operation::UpsertBin { bin } => {
                self.allow(Domain::Editorial)?;
                self.object(&format!("bin:{}", bin.id))?;
                self.fields(&["bin.name", "bin.parent", "bin.assets"])?;
                if let Some(parent) = bin.parent {
                    self.object(&format!("bin:{parent}"))?;
                }
                for asset in &bin.assets {
                    self.object(&format!("asset:{asset}"))?;
                }
            }
            Operation::RemoveBin { bin } => {
                self.allow(Domain::Editorial)?;
                self.object(&format!("bin:{bin}"))?;
                self.fields(&["document.bins"])?;
            }
            Operation::SetAssetBin { asset, bin } => {
                self.allow(Domain::Editorial)?;
                self.object(&format!("asset:{asset}"))?;
                self.fields(&["bin.assets"])?;
                if let Some(bin) = bin {
                    self.object(&format!("bin:{bin}"))?;
                }
            }
            Operation::UpsertStringOut { string_out } => {
                self.allow(Domain::Editorial)?;
                self.object(&format!("string_out:{}", string_out.id))?;
                self.fields(&["string_out.name", "string_out.selects"])?;
                for select in &string_out.selects {
                    self.object(&format!("asset:{}", select.asset))?;
                }
            }
            Operation::RemoveStringOut { string_out } => {
                self.allow(Domain::Editorial)?;
                self.object(&format!("string_out:{string_out}"))?;
                self.fields(&["document.string_outs"])?;
            }
            Operation::UpsertSyncGroup { sync_group } => {
                self.allow(Domain::Editorial)?;
                self.object(&format!("sync_group:{}", sync_group.id))?;
                self.fields(&["sync_group.name", "sync_group.members"])?;
                for member in &sync_group.members {
                    self.object(&format!("asset:{}", member.asset))?;
                }
            }
            Operation::RemoveSyncGroup { sync_group } => {
                self.allow(Domain::Editorial)?;
                self.object(&format!("sync_group:{sync_group}"))?;
                self.fields(&["document.sync_groups"])?;
            }
            Operation::UpsertAudioBus { bus } => {
                self.allow(Domain::Audio)?;
                self.object(&format!("bus:{}", bus.id))?;
                self.fields(&[
                    "bus.name",
                    "bus.tracks",
                    "bus.gain_tenth_db",
                    "bus.gain_curve",
                    "bus.effects",
                    "bus.ducking_sidechain_tracks",
                ])?;
                for id in bus.tracks.iter().chain(&bus.ducking_sidechain_tracks) {
                    self.track(document, *id, tracks)?;
                }
                if let Some(old) = document.audio_mix.buses.iter().find(|old| old.id == bus.id) {
                    for id in old.tracks.iter().chain(&old.ducking_sidechain_tracks) {
                        self.track(document, *id, tracks)?;
                    }
                }
                for effect in &bus.effects {
                    self.effect_value(effect)?;
                }
                self.routing_member(&format!("bus:{}", bus.id))?;
            }
            Operation::RemoveAudioBus { bus } => {
                self.allow(Domain::Audio)?;
                self.object(&format!("bus:{bus}"))?;
                self.fields(&["document.buses"])?;
                let bus = document
                    .audio_mix
                    .buses
                    .iter()
                    .find(|value| value.id == *bus)
                    .ok_or_else(|| format!("missing bus: {bus}"))?;
                for id in bus.tracks.iter().chain(&bus.ducking_sidechain_tracks) {
                    self.track(document, *id, tracks)?;
                }
                for effect in &bus.effects {
                    self.allow(effect_domain(&effect.name)?)?;
                }
                self.routing_member(&format!("bus:{}", bus.id))?;
            }
            Operation::SetAudioMaster { master } => {
                self.allow(Domain::Audio)?;
                self.object("document")?;
                self.fields(&["document.master"])?;
                for effect in &master.effects {
                    self.effect_value(effect)?;
                }
                for track in &document.tracks {
                    self.track_value(track, tracks)?;
                    self.track_clips(document, track.id)?;
                }
            }
            Operation::SetPanLaw { .. } => {
                self.allow(Domain::Audio)?;
                self.object("document")?;
                self.fields(&["document.pan_law"])?;
                for track in &document.tracks {
                    self.track_value(track, tracks)?;
                    self.track_clips(document, track.id)?;
                }
            }
            Operation::AddTrack { track } => {
                self.allow(Domain::Editorial)?;
                self.track_value(track, tracks)?;
                self.fields(&["document.tracks"])?;
            }
            Operation::RemoveTrack { track } => {
                self.allow(Domain::Editorial)?;
                self.track(document, *track, tracks)?;
                self.fields(&["document.tracks"])?;
            }
            Operation::SetTrackSyncLock { track, .. } => {
                self.allow(Domain::Editorial)?;
                self.track(document, *track, tracks)?;
                self.fields(&["track.sync_lock"])?;
            }
            Operation::SetTrackMix { track, solo, .. } => {
                self.allow(Domain::Audio)?;
                self.track(document, *track, tracks)?;
                self.track_clips(document, *track)?;
                self.object(&format!("mix:{track}"))?;
                self.fields(&[
                    "mix.gain_tenth_db",
                    "mix.pan_percent",
                    "mix.mute",
                    "mix.solo",
                ])?;
                if *solo || document.track_mix(*track).solo {
                    for track in &document.tracks {
                        self.track_value(track, tracks)?;
                        self.track_clips(document, track.id)?;
                    }
                }
            }
            Operation::SetTrackAutomation {
                track, parameter, ..
            } => {
                self.allow(Domain::Audio)?;
                self.track(document, *track, tracks)?;
                self.track_clips(document, *track)?;
                self.object(&format!("mix:{track}"))?;
                let field = match parameter.as_str() {
                    "gain_tenth_db" => "mix.gain_curve",
                    "pan_percent" => "mix.pan_curve",
                    _ => return Err(format!("unknown track automation: {parameter}")),
                };
                self.fields(&[field])?;
            }
            Operation::AddClip { track, asset, .. }
            | Operation::ThreePointEdit { track, asset, .. }
            | Operation::AddFreezeFrame { track, asset, .. } => {
                self.allow(Domain::Editorial)?;
                self.track(document, *track, tracks)?;
                self.object(&format!("asset:{asset}"))?;
                self.fields(&["track.clips"])?;
            }
            Operation::PatchedThreePointEdit {
                asset,
                video_track,
                audio_track,
                ..
            } => {
                self.allow(Domain::Editorial)?;
                self.object(&format!("asset:{asset}"))?;
                if video_track.is_none() && audio_track.is_none() {
                    return Err("no source-patch route".into());
                }
                for track in video_track.iter().chain(audio_track) {
                    self.track(document, *track, tracks)?;
                }
                self.fields(&["track.clips"])?;
            }
            Operation::AddTitle { track, .. } | Operation::AddSolidClip { track, .. } => {
                self.allow(Domain::Motion)?;
                self.track(document, *track, tracks)?;
                self.fields(&["track.clips"])?;
            }
            Operation::AddShapeClip { track, effects, .. }
            | Operation::AddModelClip { track, effects, .. }
            | Operation::AddParticleClip { track, effects, .. } => {
                self.allow(Domain::Motion)?;
                self.track(document, *track, tracks)?;
                self.fields(&["track.clips"])?;
                for effect in effects {
                    self.effect_value(effect)?;
                }
            }
            Operation::AddAdjustmentClip { track, effects, .. } => {
                if effects.is_empty() {
                    return Err("adjustment has no classified effects".into());
                }
                self.track(document, *track, tracks)?;
                self.adjustment_targets(document, *track, tracks)?;
                self.fields(&["track.clips"])?;
                for effect in effects {
                    self.effect_value(effect)?;
                }
            }
            Operation::SetMotionTrack { .. } => {
                return Err("Shared motion tracks require project-wide editing access.".into());
            }
            Operation::OverwriteMove { .. } => {
                return Err("overwrite drops require the timeline editor".into());
            }
            Operation::AddSampleAudio { .. } | Operation::EditSampleAudio { .. } => {
                return Err("Sample edits require a measured recording.".into());
            }
            Operation::SwapTracks { .. } => {
                return Err("Reordering tracks requires the timeline editor.".into());
            }
            Operation::PasteClips { .. } => {
                return Err("Pasting whole clips requires project-wide editing access.".into());
            }
            Operation::SetProjectFormat { .. } => {
                return Err("The project's format requires project-wide editing access.".into());
            }
            Operation::MoveClip { clip, to_track, .. } => {
                self.allow(Domain::Editorial)?;
                self.clip(document, *clip, tracks)?;
                self.track(document, *to_track, tracks)?;
                self.fields(&["clip.timeline_start", "track.clips"])?;
            }
            Operation::SplitClip { clip, .. }
            | Operation::DeleteClip { clip }
            | Operation::RippleDeleteClip { clip } => {
                self.allow(Domain::Editorial)?;
                self.clip(document, *clip, tracks)?;
                self.fields(&["track.clips"])?;
            }
            Operation::TrimClip { clip, .. } | Operation::SlipClip { clip, .. } => {
                self.allow(Domain::Editorial)?;
                self.clip(document, *clip, tracks)?;
                self.fields(&["clip.source_range"])?;
            }
            Operation::SlideClip { clip, .. } => {
                self.allow(Domain::Editorial)?;
                self.clip(document, *clip, tracks)?;
                self.fields(&["clip.timeline_start", "clip.source_range"])?;
            }
            Operation::TrimRemappedClip { clip, .. } => {
                self.allow(Domain::Editorial)?;
                self.clip(document, *clip, tracks)?;
                self.fields(&[
                    "clip.timeline_start",
                    "clip.time_remap",
                    "clip.source_range",
                ])?;
            }
            Operation::RollEdit {
                left_clip,
                right_clip,
                ..
            } => {
                self.allow(Domain::Editorial)?;
                self.clip(document, *left_clip, tracks)?;
                self.clip(document, *right_clip, tracks)?;
                self.fields(&["clip.source_range", "clip.timeline_start"])?;
            }
            Operation::ReplaceClip { clip, asset, .. }
            | Operation::FitToFill { clip, asset, .. } => {
                self.allow(Domain::Editorial)?;
                self.clip(document, *clip, tracks)?;
                self.object(&format!("asset:{asset}"))?;
                self.fields(&["clip.asset", "clip.source_range"])?;
            }
            Operation::RippleInsertGap { track, .. } => {
                self.allow(Domain::Editorial)?;
                self.track(document, *track, tracks)?;
                self.fields(&["clip.timeline_start", "marker.position"])?;
            }
            Operation::LinkClips { clips } | Operation::UnlinkClips { clips } => {
                self.allow(Domain::Editorial)?;
                if clips.is_empty() {
                    return Err("empty clip selection".into());
                }
                for clip in clips {
                    self.clip(document, *clip, tracks)?;
                }
                self.fields(&["clip.link"])?;
            }
            Operation::AddMarker { marker } => {
                self.allow(Domain::Editorial)?;
                self.object(&format!("marker:{}", marker.id))?;
                self.fields(&["document.markers"])?;
            }
            Operation::RemoveMarker { marker } => {
                self.allow(Domain::Editorial)?;
                self.object(&format!("marker:{marker}"))?;
                self.fields(&["document.markers"])?;
            }
            Operation::MoveMarker { marker, .. } => {
                self.allow(Domain::Editorial)?;
                self.object(&format!("marker:{marker}"))?;
                self.fields(&["marker.position"])?;
            }
            Operation::SetMarkerParam { marker, name, .. } => {
                self.allow(Domain::Editorial)?;
                self.object(&format!("marker:{marker}"))?;
                self.fields(&[&format!("marker.{name}")])?;
            }
            Operation::AddEffect { clip, effect }
            | Operation::InsertEffect { clip, effect, .. } => {
                self.clip(document, *clip, tracks)?;
                self.object(&format!("effect:{clip}:{}", effect.id))?;
                self.effect_value(effect)?;
                self.fields(&["clip.effects"])?;
            }
            Operation::RemoveEffect { clip, effect } => {
                self.effect(document, *clip, *effect, tracks)?;
                self.fields(&["clip.effects"])?;
            }
            Operation::SetEffectParam {
                clip,
                effect,
                name,
                value,
            } => {
                let effect = self.effect(document, *clip, *effect, tracks)?;
                self.effect_value(effect)?;
                Self::effect_parameter(effect, name)?;
                self.fields(&[&format!("effect.parameters.{name}")])?;
                if name == "lut_asset_id" {
                    let kinewright_core::ParamValue::Integer(id) = value else {
                        return Err("invalid LUT identity".into());
                    };
                    self.object(&format!("lut:{id}"))?;
                }
            }
            Operation::SetEffectKeyframes {
                clip, effect, name, ..
            }
            | Operation::ClearEffectKeyframes { clip, effect, name }
            | Operation::UpsertEffectKeyframe {
                clip, effect, name, ..
            }
            | Operation::RemoveEffectKeyframe {
                clip, effect, name, ..
            } => {
                let effect = self.effect(document, *clip, *effect, tracks)?;
                self.effect_value(effect)?;
                Self::effect_parameter(effect, name)?;
                if name == "enabled" {
                    self.fields(&["effect.enabled", "effect.enabled_curve"])?;
                } else {
                    self.fields(&[
                        &format!("effect.keyframes.{name}"),
                        &format!("effect.parameters.{name}"),
                    ])?;
                }
            }
            Operation::SetEffectEnabled { clip, effect, .. } => {
                let effect = self.effect(document, *clip, *effect, tracks)?;
                self.effect_value(effect)?;
                self.fields(&["effect.enabled"])?;
            }
            Operation::SetClipEnabled { clip, .. }
            | Operation::SetClipEnabledCurve { clip, .. } => {
                self.allow(Domain::Motion)?;
                self.clip(document, *clip, tracks)?;
                self.fields(&[if matches!(operation, Operation::SetClipEnabled { .. }) {
                    "clip.enabled"
                } else {
                    "clip.enabled_curve"
                }])?;
            }
            Operation::CopyClipAttributes {
                from_clip,
                to_clip,
                names,
                include_keyframes,
            } => {
                let source = self.clip(document, *from_clip, tracks)?;
                let target = self.clip(document, *to_clip, tracks)?;
                self.fields(&["clip.effects"])?;
                if let Some(names) = names {
                    if names.is_empty() {
                        return Err("empty effect selection".into());
                    }
                    for name in names {
                        self.allow(effect_domain(name)?)?;
                    }
                }
                let mut selected = false;
                for effect in &source.effects {
                    let in_scope = match names {
                        Some(names) => names.contains(&effect.name),
                        None => match effect.name.as_str() {
                            kinewright_core::SHAPE_EFFECT => {
                                matches!(target.content, kinewright_core::ClipContent::Shape(_))
                            }
                            kinewright_core::MODEL_EFFECT
                            | kinewright_core::MODEL_FLOOR_EFFECT
                            | kinewright_core::MODEL_SHUTTER_EFFECT => {
                                matches!(target.content, kinewright_core::ClipContent::Model(_))
                            }
                            kinewright_core::PARTICLE_EFFECT => {
                                matches!(target.content, kinewright_core::ClipContent::Particles(_))
                            }
                            _ => true,
                        },
                    };
                    if in_scope {
                        selected = true;
                        self.effect(document, *from_clip, effect.id, tracks)?;
                        self.effect_value(effect)?;
                        self.fields(&["effect.name", "effect.enabled", "effect.enabled_curve"])?;
                        for name in effect.parameters.keys() {
                            self.fields(&[&format!("effect.parameters.{name}")])?;
                        }
                        if *include_keyframes {
                            for name in effect.keyframes.keys() {
                                self.fields(&[&format!("effect.keyframes.{name}")])?;
                            }
                        }
                        for existing in &target.effects {
                            if existing.name == effect.name {
                                self.effect(document, *to_clip, existing.id, tracks)?;
                            }
                        }
                    }
                }
                if !selected {
                    return Err("no classified source effects".into());
                }
            }
            Operation::ConvertLegacyLook {
                clip,
                effect,
                lut_asset,
                ..
            } => {
                self.allow(Domain::Colour)?;
                self.effect(document, *clip, *effect, tracks)?;
                self.object(&format!("lut:{lut_asset}"))?;
                self.fields(&[
                    "effect.name",
                    "effect.parameters.lut_asset_id",
                    "effect.parameters.mix_basis_points",
                ])?;
            }
            Operation::RemoveLutAsset { lut_asset } => {
                self.allow(Domain::Colour)?;
                self.object(&format!("lut:{lut_asset}"))?;
                self.fields(&["document.lut_assets"])?;
            }
            Operation::SetTitleParam { clip, .. }
            | Operation::SetTitleRevealCurve { clip, .. }
            | Operation::SetTitleAnimation { clip, .. }
            | Operation::SetSolidColor { clip, .. }
            | Operation::SetShapeKind { clip, .. }
            | Operation::SetModelCamera { clip, .. } => {
                self.allow(Domain::Motion)?;
                self.clip(document, *clip, tracks)?;
                self.fields(&["clip.content"])?;
            }
            Operation::SetModelScreen { clip, screen } => {
                self.allow(Domain::Motion)?;
                let before = self.clip(document, *clip, tracks)?.content.model_screen();
                for screen in before.into_iter().chain(screen) {
                    self.shot(screen.shot)?;
                }
                self.fields(&["clip.content"])?;
            }
            Operation::SetClipAudio { clip, .. } => {
                self.allow(Domain::Audio)?;
                self.clip(document, *clip, tracks)?;
                self.fields(&[
                    "clip.audio_gain_tenth_db",
                    "clip.audio_fade_in_frames",
                    "clip.audio_fade_out_frames",
                ])?;
            }
            Operation::SetClipGainEnvelope { clip, .. } => {
                self.allow(Domain::Audio)?;
                self.clip(document, *clip, tracks)?;
                self.fields(&["clip.audio_gain_curve"])?;
            }
            Operation::AddTransition { clip, .. } | Operation::RemoveTransition { clip } => {
                self.allow(Domain::Motion)?;
                self.clip(document, *clip, tracks)?;
                self.fields(&["clip.transition_in"])?;
            }
            Operation::SetClipSpeed { clip, .. } => {
                self.allow(Domain::Editorial)?;
                self.clip(document, *clip, tracks)?;
                self.fields(&["clip.speed_percent"])?;
            }
            Operation::SetClipTimeRemap { clip, .. } => {
                self.allow(Domain::Editorial)?;
                self.clip(document, *clip, tracks)?;
                self.fields(&["clip.time_remap", "clip.source_range"])?;
            }
            Operation::SetClipBlendMode { clip, .. } => {
                self.allow(Domain::Motion)?;
                self.clip(document, *clip, tracks)?;
                self.fields(&["clip.blend_mode"])?;
            }
            Operation::AddComposite { composite, .. }
            | Operation::RemoveComposite { composite } => {
                self.allow(Domain::Editorial)?;
                self.object(&format!("composite:{composite}"))?;
                self.fields(&["document.composites", "composite.name"])?;
            }
            Operation::RenameComposite { composite, .. } => {
                self.allow(Domain::Editorial)?;
                self.object(&format!("composite:{composite}"))?;
                self.fields(&["composite.name"])?;
            }
            Operation::SetTemplateFields { composite, .. } => {
                self.allow(Domain::Editorial)?;
                self.object(&format!("composite:{composite}"))?;
                self.fields(&["composite.template_fields"])?;
            }
            Operation::AddCompositeClip {
                track, composite, ..
            } => {
                self.allow(Domain::Editorial)?;
                self.track(document, *track, tracks)?;
                self.object(&format!("composite:{composite}"))?;
                self.fields(&["track.clips"])?;
            }
            Operation::MakeComposite {
                composite, clips, ..
            } => {
                self.allow(Domain::Editorial)?;
                self.object(&format!("composite:{composite}"))?;
                self.clip_selection(document, clips, tracks)?;
                self.fields(&["document.composites", "composite.name", "track.clips"])?;
            }
            Operation::BreakComposite { clips } => {
                self.allow(Domain::Editorial)?;
                self.clip_selection(document, clips, tracks)?;
                self.fields(&["track.clips"])?;
            }
            // A matte also decides whether its track is drawn, so both the one
            // taken up and the one given up are named.
            Operation::SetClipTrackMatte { clip, matte } => {
                self.allow(Domain::Motion)?;
                let used = self.clip(document, *clip, tracks)?.track_matte;
                for matte in used.iter().chain(matte) {
                    self.track(document, matte.track, tracks)?;
                }
                self.fields(&["clip.track_matte"])?;
            }
            // The parent does not change, and a clip that was followed may be
            // let go of by whoever may change the clip that follows it.
            Operation::SetClipParent { clip, parent, .. } => {
                self.allow(Domain::Motion)?;
                self.clip(document, *clip, tracks)?;
                if let Some(parent) = parent {
                    self.clip(document, *parent, tracks)?;
                }
                self.fields(&["clip.parent"])?;
            }
            // Judged as the edit it wraps, on the shot's own timeline. Naming
            // the shot is required on top, never instead.
            Operation::InComposite {
                composite,
                operation,
            } => {
                if matches!(**operation, Operation::InComposite { .. }) {
                    return Err(kinewright_core::OpError::NestedInComposite.to_string());
                }
                self.object(&format!("composite:{composite}"))?;
                let shot = document
                    .opened_at(*composite)
                    .filter(|_| *composite != MAIN_TIMELINE)
                    .ok_or_else(|| format!("missing composite shot: {composite}"))?;
                self.validate_operation(&shot, operation, tracks)?;
            }
        }
        Ok(())
    }

    /// The grant to touch a shot. The main timeline needs none of its own.
    fn shot(&self, id: CompositeId) -> Result<(), String> {
        if id == MAIN_TIMELINE {
            return Ok(());
        }
        self.object(&format!("composite:{id}"))
    }

    /// Every clip an edit names, with the shots those clips show.
    fn clip_selection(
        &self,
        document: &Document,
        clips: &[ClipId],
        tracks: &mut BTreeSet<TrackId>,
    ) -> Result<(), String> {
        if clips.is_empty() {
            return Err("empty clip selection".into());
        }
        for id in clips {
            if let Some(shot) = self.clip(document, *id, tracks)?.content.pictured_shot() {
                self.object(&format!("composite:{shot}"))?;
            }
        }
        Ok(())
    }

    /// Check what changed on the main timeline and then in every shot that
    /// differs, each compared open, as strictly as the main timeline is.
    fn validate_changes(
        &self,
        before: &Document,
        after: &Document,
        tracks: &mut BTreeSet<TrackId>,
    ) -> Result<(), String> {
        let layers = CarriedLayers::between(before, after);
        let shots = changed_shots(before, after);
        let carried = if shots.is_empty() {
            BTreeSet::new()
        } else {
            carried_effects(before, after)
        };
        let repointed = &layers.repointed;
        self.validate_timeline_changes(before, after, tracks, &carried, repointed)?;
        for id in shots {
            self.shot(id)?;
            let (before, after) = shot_pair(before, after, id)?;
            self.validate_timeline_changes(&before, &after, tracks, &carried, repointed)?;
        }
        self.validate_carried(after, &layers.moved)?;
        self.validate_showing(before, after)
    }

    /// An edit that moves a clip takes along everything that follows it, so it
    /// needs each of those layers and their tracks as well.
    fn validate_carried(&self, after: &Document, moved: &[ClipId]) -> Result<(), String> {
        let mut left: BTreeSet<_> = moved.iter().copied().collect();
        for id in timeline_ids(after) {
            if left.is_empty() {
                break;
            }
            let view = opened(after, id)?;
            for clip in view.timeline().video_clips() {
                if left.remove(&clip.id) {
                    self.clip(&view, clip.id, &mut BTreeSet::new())?;
                }
            }
        }
        Ok(())
    }

    /// An edit inside a shot changes every clip that shows it, through any shots
    /// in between, so it needs each of those clips and their tracks as well.
    fn validate_showing(&self, before: &Document, after: &Document) -> Result<(), String> {
        // A single trim can change both. Carry each change independently:
        // an audio placement cannot forward a picture, nor a screen sound.
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
        enum Change {
            Picture,
            Sound,
        }
        let mut next = Vec::new();
        for id in changed_shots(before, after) {
            // A shot only one side has is shown by clips that changed too.
            let (Some(left), Some(right)) = (before.composite(id), after.composite(id)) else {
                continue;
            };
            // Its name and template fields are in no picture.
            let relabelled = CompositeShot {
                name: right.name.clone(),
                template_fields: right.template_fields.clone(),
                ..left.clone()
            };
            if relabelled != *right {
                let (left, right) = shot_pair(before, after, id)?;
                let sound = audio_changed(&left, &right);
                if sound {
                    next.push((id, Change::Sound));
                }
                if !sound || picture_changed(&left, &right) {
                    next.push((id, Change::Picture));
                }
            }
        }
        let mut seen: BTreeSet<_> = next.iter().copied().collect();
        while let Some((shot, change)) = next.pop() {
            for document in [before, after] {
                for timeline in document.timelines() {
                    let mut affected = false;
                    for track in timeline.tracks {
                        if change == Change::Picture && track.kind == TrackKind::Audio {
                            continue;
                        }
                        for clip in &track.clips {
                            let source = match change {
                                Change::Picture => clip.content.pictured_shot(),
                                Change::Sound => clip.content.composite(),
                            };
                            if source != Some(shot) {
                                continue;
                            }
                            affected = true;
                            self.object(&format!("clip:{}", clip.id))?;
                            let key = format!("track:{}", track.id);
                            self.object(&key)?;
                            if !self.scope.tracks.contains(&key) {
                                return Err(format!("track outside scope: {key}"));
                            }
                        }
                    }
                    if affected {
                        self.shot(timeline.id)?;
                        if seen.insert((timeline.id, change)) {
                            next.push((timeline.id, change));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Check who else hears an edit, on every timeline whose sound changed and
    /// on every timeline playing such a shot. `edited` is the timeline of an
    /// operation that is about sound even when it changes nothing.
    fn validate_sound(
        &self,
        before: &Document,
        after: &Document,
        tracks: &BTreeSet<TrackId>,
        edited: Option<CompositeId>,
    ) -> Result<(), String> {
        let mut heard = BTreeSet::new();
        let mut changed = changed_shots(before, after);
        changed.extend(edited);
        changed.insert(MAIN_TIMELINE);
        for id in changed {
            let (left, right) = shot_pair(before, after, id)?;
            if edited == Some(id) || audio_changed(&left, &right) {
                let own = left
                    .tracks
                    .iter()
                    .chain(&right.tracks)
                    .map(|track| track.id)
                    .filter(|id| tracks.contains(id))
                    .collect();
                self.validate_routing(&left, &right, own)?;
                heard.insert(id);
            }
        }
        let mut next: Vec<_> = heard.iter().copied().collect();
        while let Some(shot) = next.pop() {
            if shot == MAIN_TIMELINE {
                continue;
            }
            for id in timeline_ids(before)
                .into_iter()
                .chain(timeline_ids(after))
                .collect::<BTreeSet<_>>()
            {
                let (left, right) = shot_pair(before, after, id)?;
                let playing: BTreeSet<_> = left
                    .tracks
                    .iter()
                    .chain(&right.tracks)
                    // On a video track too: there the clip plays the sound of
                    // the shot's own video tracks.
                    .filter(|track| {
                        track
                            .clips
                            .iter()
                            .any(|clip| clip.content.composite() == Some(shot))
                    })
                    .map(|track| track.id)
                    .collect();
                if playing.is_empty() {
                    continue;
                }
                // Alone on its track, the shot's sound reaches nothing else.
                let shared: BTreeSet<_> = playing
                    .into_iter()
                    .filter(|track| {
                        shares_processing(&left, *track) || shares_processing(&right, *track)
                    })
                    .collect();
                if !shared.is_empty() {
                    self.shot(id)?;
                    self.validate_routing(&left, &right, shared)?;
                }
                if heard.insert(id) {
                    next.push(id);
                }
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines, reason = "one closed model footprint check")]
    fn validate_timeline_changes(
        &self,
        before: &Document,
        after: &Document,
        tracks: &mut BTreeSet<TrackId>,
        carried: &BTreeSet<String>,
        repointed: &[ClipId],
    ) -> Result<(), String> {
        let mut old = timeline_objects(before)?;
        let mut new = timeline_objects(after)?;
        // A cut gave these another part of the clip they followed, which leaves
        // them where they were.
        for clip in repointed {
            for objects in [&mut old, &mut new] {
                if let Some(clip) = objects.get_mut(&format!("clip:{clip}")) {
                    clip.remove("parent");
                }
            }
        }
        for key in old.keys().chain(new.keys()).collect::<BTreeSet<_>>() {
            let left = old.get(key);
            let right = new.get(key);
            if left == right {
                continue;
            }
            self.object(key)?;
            let kind = key.split(':').next().ok_or("missing object kind")?;
            let fields: BTreeSet<_> = left.into_iter().chain(right).flat_map(Map::keys).collect();
            for field in fields {
                if left.and_then(|value| value.get(field))
                    != right.and_then(|value| value.get(field))
                {
                    if carried.contains(key)
                        && (field.starts_with("parameters.") || field.starts_with("keyframes."))
                    {
                        continue;
                    }
                    let field = format!("{kind}.{field}");
                    if self.role == Role::Audio && !audio_field(&field) {
                        return Err(format!("non-audio collateral: {field}"));
                    }
                    self.fields(&[&field])?;
                }
            }
            for (is_after, document) in [(false, before), (true, after)] {
                for track in &document.tracks {
                    if key == &format!("track:{}", track.id) || key == &format!("mix:{}", track.id)
                    {
                        self.track_value(track, tracks)?;
                    }
                    for clip in &track.clips {
                        if key == &format!("clip:{}", clip.id)
                            || key.starts_with(&format!("effect:{}:", clip.id))
                        {
                            self.clip(document, clip.id, tracks)?;
                            if clip.content.references_asset() {
                                self.object(&format!("asset:{}", clip.asset))?;
                            }
                            if let Some(shot) = clip.content.pictured_shot() {
                                self.shot(shot)?;
                            }
                        }
                        for effect in &clip.effects {
                            if key == &format!("effect:{}:{}", clip.id, effect.id) {
                                self.indirect_effect(effect, is_after)?;
                            }
                        }
                    }
                }
                for bus in &document.audio_mix.buses {
                    if key == &format!("bus:{}", bus.id) {
                        self.routing_member(key)?;
                        for id in bus.tracks.iter().chain(&bus.ducking_sidechain_tracks) {
                            self.track(document, *id, tracks)?;
                        }
                        for effect in &bus.effects {
                            self.indirect_effect(effect, is_after)?;
                        }
                    }
                }
                for bin in &document.catalog.bins {
                    if key == &format!("bin:{}", bin.id) {
                        if let Some(parent) = bin.parent {
                            self.object(&format!("bin:{parent}"))?;
                        }
                        for asset in &bin.assets {
                            self.object(&format!("asset:{asset}"))?;
                        }
                    }
                }
                for item in &document.catalog.string_outs {
                    if key == &format!("string_out:{}", item.id) {
                        for select in &item.selects {
                            self.object(&format!("asset:{}", select.asset))?;
                        }
                    }
                }
                for group in &document.catalog.sync_groups {
                    if key == &format!("sync_group:{}", group.id) {
                        for member in &group.members {
                            self.object(&format!("asset:{}", member.asset))?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    // Direct operations have already passed validate_operation. An Editor's
    // remaining effect changes are Core's preservation/rebasing for that edit.
    fn indirect_effect(&self, effect: &Effect, is_after: bool) -> Result<(), String> {
        let domain = effect_domain(&effect.name)?;
        if self.role != Role::Editor {
            self.allow(domain)?;
        }
        if is_after {
            self.effect_contents(effect)?;
        }
        Ok(())
    }

    fn routing_member(&self, key: &str) -> Result<(), String> {
        self.object(key)?;
        if !self.scope.bus_sidechain_closure.contains(key) {
            return Err(format!("routing closure outside scope: {key}"));
        }
        Ok(())
    }

    fn validate_routing(
        &self,
        before: &Document,
        after: &Document,
        mut tracks: BTreeSet<TrackId>,
    ) -> Result<(), String> {
        let mut audibility = BTreeSet::new();
        for track in &after.tracks {
            if before.tracks.iter().any(|old| old.id == track.id)
                && before.track_audible(track.id) != after.track_audible(track.id)
            {
                audibility.insert(track.id);
            }
        }
        for id in &audibility {
            for document in [before, after] {
                self.track(document, *id, &mut tracks)?;
                self.track_clips(document, *id)?;
            }
        }
        let mut buses = BTreeSet::<AudioBusId>::new();
        let shared_master = !tracks.is_empty()
            && (!before.audio_mix.master.effects.is_empty()
                || !after.audio_mix.master.effects.is_empty());
        if shared_master {
            self.object("document")?;
            tracks.extend(
                before
                    .tracks
                    .iter()
                    .chain(&after.tracks)
                    .map(|track| track.id),
            );
        }
        loop {
            let previous = (tracks.len(), buses.len());
            for document in [before, after] {
                for bus in &document.audio_mix.buses {
                    if buses.contains(&bus.id)
                        || bus
                            .tracks
                            .iter()
                            .chain(&bus.ducking_sidechain_tracks)
                            .any(|id| tracks.contains(id))
                    {
                        buses.insert(bus.id);
                        tracks.extend(
                            bus.tracks
                                .iter()
                                .chain(&bus.ducking_sidechain_tracks)
                                .copied(),
                        );
                    }
                }
            }
            if previous == (tracks.len(), buses.len()) {
                break;
            }
        }
        for bus in &buses {
            self.routing_member(&format!("bus:{bus}"))?;
        }
        for id in &tracks {
            let key = format!("track:{id}");
            self.routing_member(&key)?;
            for document in [before, after] {
                if let Some(track) = document.tracks.iter().find(|track| track.id == *id) {
                    self.track_value(track, &mut BTreeSet::new())?;
                    if shared_master || !buses.is_empty() {
                        self.track_clips(document, track.id)?;
                    }
                }
            }
        }
        Ok(())
    }
}

/// The main timeline and every shot, by id.
fn timeline_ids(document: &Document) -> BTreeSet<CompositeId> {
    document.timelines().map(|timeline| timeline.id).collect()
}

fn opened(document: &Document, id: CompositeId) -> Result<Cow<'_, Document>, String> {
    if document.timeline_id() == id {
        return Ok(Cow::Borrowed(document));
    }
    document
        .opened_at(id)
        .map(Cow::Owned)
        .ok_or_else(|| format!("missing composite shot: {id}"))
}

/// A clip moving between timelines appears as a deletion and an addition in
/// two local comparisons. It needs permission for both locations and for the
/// effect itself. Unchanged parameters need no separate tuning permission.
fn carried_effects(before: &Document, after: &Document) -> BTreeSet<String> {
    let mut old = BTreeMap::new();
    for timeline in before.timelines() {
        for clip in timeline.tracks.iter().flat_map(|track| &track.clips) {
            for effect in &clip.effects {
                old.insert((clip.id, effect.id), (timeline.id, effect));
            }
        }
    }
    let mut carried = BTreeSet::new();
    for timeline in after.timelines() {
        for clip in timeline.tracks.iter().flat_map(|track| &track.clips) {
            for effect in &clip.effects {
                if let Some(&(from, original)) = old.get(&(clip.id, effect.id))
                    && from != timeline.id
                    && original == effect
                {
                    carried.insert(format!("effect:{}:{}", clip.id, effect.id));
                }
            }
        }
    }
    carried
}

/// The shots an edit made, removed, renamed or changed inside.
fn changed_shots(before: &Document, after: &Document) -> BTreeSet<CompositeId> {
    before
        .composites
        .iter()
        .chain(&after.composites)
        .map(|shot| shot.id)
        .filter(|id| before.composite(*id) != after.composite(*id))
        .collect()
}

/// Both versions of one timeline, open. A shot only one side has is compared
/// with an empty one, so everything in it counts as added or removed.
fn shot_pair<'a>(
    before: &'a Document,
    after: &'a Document,
    id: CompositeId,
) -> Result<(Cow<'a, Document>, Cow<'a, Document>), String> {
    let emptied = |view: &Document| {
        let mut empty = view.clone();
        empty.tracks.clear();
        empty.markers.clear();
        empty.audio_mix = kinewright_core::AudioMix::default();
        empty.duration = kinewright_core::TimeCode::ZERO;
        Cow::Owned(empty)
    };
    match (opened(before, id), opened(after, id)) {
        (Ok(before), Ok(after)) => Ok((before, after)),
        (Ok(before), Err(_)) => {
            let empty = emptied(&before);
            Ok((before, empty))
        }
        (Err(_), Ok(after)) => {
            let empty = emptied(&after);
            Ok((empty, after))
        }
        (Err(error), Err(_)) => Err(error),
    }
}

/// Whether a track is processed together with others: on a bus, or by a master
/// chain.
fn shares_processing(document: &Document, track: TrackId) -> bool {
    !document.audio_mix.master.effects.is_empty()
        || document.audio_mix.buses.iter().any(|bus| {
            bus.tracks
                .iter()
                .chain(&bus.ducking_sidechain_tracks)
                .any(|id| *id == track)
        })
}

/// Whether a shot holds anything audible, however deep.
pub(crate) fn shot_has_sound(document: &Document, id: CompositeId) -> bool {
    let mut seen = BTreeSet::from([id]);
    let mut next = vec![id];
    while let Some(id) = next.pop() {
        let Some(shot) = document.composite_timeline(id) else {
            continue;
        };
        for clip in shot.tracks.iter().flat_map(|track| &track.clips) {
            if let Some(inner) = clip.content.composite() {
                if seen.insert(inner) {
                    next.push(inner);
                }
            } else if document.clip_plays_media(clip) {
                return true;
            }
        }
    }
    false
}

fn audio_clips(document: &Document) -> BTreeMap<ClipId, (TrackId, &Clip)> {
    document
        .tracks
        .iter()
        .flat_map(|track| track.clips.iter().map(move |clip| (track.id, clip)))
        .filter(|(_, clip)| match clip.content.composite() {
            Some(shot) => shot_has_sound(document, shot),
            None => document.clip_plays_media(clip),
        })
        .map(|(track, clip)| (clip.id, (track, clip)))
        .collect()
}

/// Compare video layers in stacking order, ignoring sound changes on
/// clips that carry both. New clip fields affect the picture by default.
fn picture_changed(before: &Document, after: &Document) -> bool {
    fn video(view: &Document) -> impl Iterator<Item = (TrackId, &Clip)> {
        view.tracks
            .iter()
            .filter(|track| track.kind == TrackKind::Video)
            .flat_map(|track| track.clips.iter().map(move |clip| (track.id, clip)))
    }

    fn picture(clip: &Clip) -> Clip {
        let mut layer = clip.clone();
        layer.audio_gain_tenth_db = 0;
        layer.audio_gain_curve = None;
        layer.audio_fade_in_frames = kinewright_core::TimeCode::ZERO;
        layer.audio_fade_out_frames = kinewright_core::TimeCode::ZERO;
        layer
            .effects
            .retain(|effect| !is_audio_effect(&effect.name));
        layer
    }

    if before.fps != after.fps
        || before.resolution != after.resolution
        || before.duration != after.duration
    {
        return true;
    }
    let mut new = video(after);
    for (track, left) in video(before) {
        let Some((other, right)) = new.next() else {
            return true;
        };
        if track != other || (left != right && picture(left) != picture(right)) {
            return true;
        }
    }
    new.next().is_some()
}

fn audio_changed(before: &Document, after: &Document) -> bool {
    fn audio_effects(clip: &Clip) -> impl Iterator<Item = &Effect> {
        clip.effects
            .iter()
            .filter(|effect| is_audio_effect(&effect.name))
    }

    if before.audio_mix != after.audio_mix || before.fps != after.fps {
        return true;
    }
    let old = audio_clips(before);
    let new = audio_clips(after);
    old.keys().chain(new.keys()).any(|id| {
        let (Some((old_track, left)), Some((new_track, right))) = (old.get(id), new.get(id)) else {
            return true;
        };
        old_track != new_track
            || left.asset != right.asset
            || left.content.composite() != right.content.composite()
            || left.source_range != right.source_range
            || left.timeline_start != right.timeline_start
            || left.transition_in != right.transition_in
            || left.audio_gain_tenth_db != right.audio_gain_tenth_db
            || left.audio_fade_in_frames != right.audio_fade_in_frames
            || left.audio_fade_out_frames != right.audio_fade_out_frames
            || left.audio_gain_curve != right.audio_gain_curve
            || audio_effects(left).ne(audio_effects(right))
            || left.speed_percent != right.speed_percent
            || left.time_remap != right.time_remap
            || left.enabled != right.enabled
            || left.enabled_curve != right.enabled_curve
    })
}

fn effect_domain(name: &str) -> Result<Domain, String> {
    if effect_descriptor(name).is_none() {
        return Err(format!("unregistered effect: {name}"));
    }
    if is_audio_effect(name) {
        return Ok(Domain::Audio);
    }
    if ColorNodeKind::from_effect_name(name).is_some() || effect_compatibility_stage(name).is_some()
    {
        return Ok(Domain::Colour);
    }
    match name {
        "opacity"
        | "transform"
        | "corner_pin"
        | "crop"
        | "reframe"
        | "mask"
        | "chroma_key"
        | "gaussian_blur"
        | "glow"
        | "drop_shadow"
        | kinewright_core::SHAPE_EFFECT
        | kinewright_core::MODEL_EFFECT
        | kinewright_core::MODEL_FLOOR_EFFECT
        | kinewright_core::MODEL_SHUTTER_EFFECT
        | kinewright_core::PARTICLE_EFFECT => Ok(Domain::Motion),
        _ => Err(format!("unclassified effect: {name}")),
    }
}

fn canonical_id(id: &str) -> bool {
    id.parse::<u64>().is_ok_and(|value| value.to_string() == id)
}

fn numbered(key: &str, kind: &str) -> bool {
    key.strip_prefix(kind)
        .and_then(|tail| tail.strip_prefix(':'))
        .is_some_and(canonical_id)
}

fn known_object(key: &str) -> bool {
    key == "document"
        || [
            "track",
            "clip",
            "asset",
            "bus",
            "mix",
            "marker",
            "bin",
            "string_out",
            "sync_group",
            "lut",
            "model",
            "composite",
        ]
        .iter()
        .any(|kind| numbered(key, kind))
        || key
            .strip_prefix("effect:")
            .and_then(|tail| tail.split_once(':'))
            .is_some_and(|(clip, effect)| canonical_id(clip) && canonical_id(effect))
}

const FIELDS: &[(&str, &[&str])] = &[
    (
        "document",
        &[
            "tracks",
            "media_pool",
            "markers",
            "bins",
            "string_outs",
            "sync_groups",
            "buses",
            "mixes",
            "master",
            "pan_law",
            "color_context",
            "lut_assets",
            "composites",
            "investigator",
            "fps",
            "resolution",
            "duration",
        ],
    ),
    ("track", &["id", "kind", "name", "sync_lock", "clips"]),
    (
        "clip",
        &[
            "id",
            "asset",
            "source_range",
            "content",
            "timeline_start",
            "effects",
            "transition_in",
            "link",
            "audio_gain_tenth_db",
            "audio_fade_in_frames",
            "audio_fade_out_frames",
            "audio_gain_curve",
            "speed_percent",
            "enabled",
            "enabled_curve",
            "blend_mode",
            "picture_only",
            "track_matte",
            "time_remap",
            "parent",
        ],
    ),
    ("effect", &["id", "name", "enabled", "enabled_curve"]),
    (
        "asset",
        &[
            "id",
            "path",
            "name",
            "duration",
            "fps",
            "kind",
            "resolution",
            "source_fingerprint",
            "color_description",
            "assumed_from",
        ],
    ),
    ("composite", &["id", "name", "template_fields"]),
    ("marker", &["id", "position", "label", "color_token"]),
    ("bin", &["id", "name", "parent", "assets"]),
    ("string_out", &["id", "name", "selects"]),
    ("sync_group", &["id", "name", "members"]),
    (
        "bus",
        &[
            "id",
            "name",
            "tracks",
            "gain_tenth_db",
            "gain_curve",
            "effects",
            "ducking_sidechain_tracks",
        ],
    ),
    (
        "mix",
        &[
            "track",
            "gain_tenth_db",
            "pan_percent",
            "gain_curve",
            "pan_curve",
            "mute",
            "solo",
        ],
    ),
    (
        "lut",
        &[
            "id",
            "sha256",
            "title",
            "kind",
            "size",
            "byte_len",
            "domain_min_millionths",
            "domain_max_millionths",
            "source",
        ],
    ),
];

fn known_field(field: &str) -> bool {
    let Some((kind, name)) = field.split_once('.') else {
        return false;
    };
    if FIELDS
        .iter()
        .any(|(owner, fields)| *owner == kind && fields.contains(&name))
    {
        return true;
    }
    if kind != "effect" {
        return false;
    }
    let Some((container, parameter)) = name.split_once('.') else {
        return false;
    };
    (container == "parameters" && parameter == "path")
        || (matches!(container, "parameters" | "keyframes")
            && kinewright_core::EFFECT_DESCRIPTORS
                .iter()
                .any(|effect| effect.parameter(parameter).is_some()))
}

fn audio_field(field: &str) -> bool {
    field.starts_with("bus.")
        || field.starts_with("mix.")
        || matches!(
            field,
            "clip.audio_gain_tenth_db"
                | "clip.audio_fade_in_frames"
                | "clip.audio_fade_out_frames"
                | "clip.audio_gain_curve"
                | "document.buses"
                | "document.mixes"
                | "document.master"
                | "document.pan_law"
        )
}

type Objects = BTreeMap<String, Map<String, Value>>;

fn record(value: &impl Serialize) -> Result<Map<String, Value>, String> {
    let Value::Object(value) = serde_json::to_value(value).map_err(|error| error.to_string())?
    else {
        return Err("expected model object".into());
    };
    Ok(value)
}

fn put(objects: &mut Objects, key: String, value: Map<String, Value>) -> Result<(), String> {
    let kind = key.split(':').next().ok_or("missing model kind")?;
    for field in value.keys() {
        // Compare import provenance, but never offer it as a writable field.
        let read_only = matches!(
            (kind, field.as_str()),
            (
                "document",
                "imported_from" | "motion_tracks" | "model_assets" | "blender_scenes"
            ) | ("asset", "remote_locator")
        );
        if !read_only && !known_field(&format!("{kind}.{field}")) {
            return Err(format!("unclassified model field: {kind}.{field}"));
        }
    }
    if objects.insert(key, value).is_some() {
        return Err("duplicate model identity".into());
    }
    Ok(())
}

fn ids(values: impl Iterator<Item = u64>) -> Value {
    Value::Array(values.map(Value::from).collect())
}

#[allow(
    clippy::too_many_lines,
    reason = "explicit model ownership and closed field vocabulary"
)]
fn timeline_objects(document: &Document) -> Result<Objects, String> {
    let mut objects = Objects::new();
    let mut root = record(document)?;
    root.insert(
        "tracks".into(),
        ids(document.tracks.iter().map(|track| track.id.0)),
    );
    root.insert(
        "media_pool".into(),
        ids(document.media_pool.iter().map(|asset| asset.id.0)),
    );
    root.insert(
        "markers".into(),
        ids(document.markers.iter().map(|marker| marker.id.0)),
    );
    root.insert(
        "lut_assets".into(),
        ids(document.lut_assets.iter().map(|asset| asset.id.0)),
    );
    let catalog = record(&document.catalog)?;
    if catalog
        .keys()
        .any(|field| !["bins", "string_outs", "sync_groups"].contains(&field.as_str()))
    {
        return Err("unclassified catalog field".into());
    }
    root.remove("catalog");
    root.insert(
        "bins".into(),
        ids(document.catalog.bins.iter().map(|bin| bin.id.0)),
    );
    root.insert(
        "string_outs".into(),
        ids(document.catalog.string_outs.iter().map(|item| item.id.0)),
    );
    root.insert(
        "sync_groups".into(),
        ids(document.catalog.sync_groups.iter().map(|item| item.id.0)),
    );
    let mix = record(&document.audio_mix)?;
    if mix
        .keys()
        .any(|field| !["buses", "tracks", "master", "pan_law"].contains(&field.as_str()))
    {
        return Err("unclassified audio mix field".into());
    }
    root.remove("audio_mix");
    root.insert(
        "buses".into(),
        ids(document.audio_mix.buses.iter().map(|bus| bus.id.0)),
    );
    root.insert(
        "mixes".into(),
        ids(document.audio_mix.tracks.iter().map(|mix| mix.track.0)),
    );
    root.insert(
        "master".into(),
        serde_json::to_value(&document.audio_mix.master).map_err(|error| error.to_string())?,
    );
    root.insert(
        "pan_law".into(),
        serde_json::to_value(document.audio_mix.pan_law).map_err(|error| error.to_string())?,
    );
    // Every shot is named here, whichever timeline is open. What is inside one
    // is compared with that shot open.
    let shots: BTreeMap<_, _> = timeline_ids(document)
        .into_iter()
        .filter(|id| *id != MAIN_TIMELINE)
        .map(|id| (id, document.composite_name(id)))
        .collect();
    root.insert("composites".into(), ids(shots.keys().map(|id| id.0)));
    for (id, name) in shots {
        let mut value = Map::from_iter([
            ("id".to_owned(), Value::from(id.0)),
            ("name".to_owned(), Value::from(name)),
        ]);
        if let Some(fields @ kinewright_core::TemplateFields::Selected(_)) =
            document.composite_template_fields(id)
        {
            value.insert(
                "template_fields".to_owned(),
                serde_json::to_value(fields).map_err(|error| error.to_string())?,
            );
        }
        put(&mut objects, format!("composite:{id}"), value)?;
    }
    put(&mut objects, "document".into(), root)?;
    for track in &document.tracks {
        let mut value = record(track)?;
        value.insert(
            "clips".into(),
            ids(track.clips.iter().map(|clip| clip.id.0)),
        );
        put(&mut objects, format!("track:{}", track.id), value)?;
        for clip in &track.clips {
            let mut value = record(clip)?;
            value.insert(
                "effects".into(),
                ids(clip.effects.iter().map(|effect| effect.id.0)),
            );
            put(&mut objects, format!("clip:{}", clip.id), value)?;
            for effect in &clip.effects {
                let mut value = record(effect)?;
                value.remove("parameters");
                value.remove("keyframes");
                for (name, parameter) in &effect.parameters {
                    value.insert(
                        format!("parameters.{name}"),
                        serde_json::to_value(parameter).map_err(|error| error.to_string())?,
                    );
                }
                for (name, curve) in &effect.keyframes {
                    value.insert(
                        format!("keyframes.{name}"),
                        serde_json::to_value(curve).map_err(|error| error.to_string())?,
                    );
                }
                put(
                    &mut objects,
                    format!("effect:{}:{}", clip.id, effect.id),
                    value,
                )?;
            }
        }
    }
    for asset in &document.media_pool {
        put(&mut objects, format!("asset:{}", asset.id), record(asset)?)?;
    }
    for marker in &document.markers {
        put(
            &mut objects,
            format!("marker:{}", marker.id),
            record(marker)?,
        )?;
    }
    for bin in &document.catalog.bins {
        put(&mut objects, format!("bin:{}", bin.id), record(bin)?)?;
    }
    for item in &document.catalog.string_outs {
        put(
            &mut objects,
            format!("string_out:{}", item.id),
            record(item)?,
        )?;
    }
    for item in &document.catalog.sync_groups {
        put(
            &mut objects,
            format!("sync_group:{}", item.id),
            record(item)?,
        )?;
    }
    for bus in &document.audio_mix.buses {
        put(&mut objects, format!("bus:{}", bus.id), record(bus)?)?;
    }
    for mix in &document.audio_mix.tracks {
        put(&mut objects, format!("mix:{}", mix.track), record(mix)?)?;
    }
    for lut in &document.lut_assets {
        put(&mut objects, format!("lut:{}", lut.id), record(lut)?)?;
    }
    Ok(objects)
}

/// The scope S4 admits for a Revise cut Director: every operation, every base
/// model field, and every object, track and routing member of the document at
/// `base`. Exact names only. Per-effect parameter fields are not included: the
/// whole vocabulary is larger than one scope list may name, so effect tuning needs
/// its own narrower task scope.
///
/// It also names a few identities the document does not have yet, so a run can
/// make composite shots, split clips and add tracks. See [`reserve_new_ids`].
/// Effects made later are not included.
///
/// # Errors
/// The document has a field outside the closed vocabulary, or more objects,
/// tracks or routing members than one scope may name.
pub fn director_scope(document: &Document, base: BranchBinding) -> Result<TaskScope, String> {
    let limit = super::orchestration_records::ITEM_LIMIT;
    let too_many = || {
        format!(
            "This project has more than {limit} clips, tracks and other parts, more than one revised-cut run can work on yet. Your notes are saved."
        )
    };
    // Counted first: listing a timeline's objects names every shot again.
    if document.composites.len() > limit {
        return Err(too_many());
    }
    let fields: BTreeSet<String> = FIELDS
        .iter()
        .flat_map(|(kind, fields)| fields.iter().map(move |field| format!("{kind}.{field}")))
        .filter(|field| known_field(field))
        .collect();
    let mut objects: BTreeSet<_> = document
        .model_assets
        .iter()
        .map(|asset| format!("model:{}", asset.id))
        .collect();
    for id in timeline_ids(document) {
        objects.extend(timeline_objects(opened(document, id)?.as_ref())?.into_keys());
        if objects.len() > limit {
            return Err(too_many());
        }
    }
    let mut tracks: BTreeSet<String> = document
        .every_track()
        .map(|track| format!("track:{}", track.id))
        .collect();
    reserve_new_ids(document, &mut objects, &mut tracks, limit);
    let mut closure = tracks.clone();
    closure.extend(document.timelines().flat_map(|timeline| {
        timeline
            .audio_mix
            .buses
            .iter()
            .map(|bus| format!("bus:{}", bus.id))
    }));
    if objects.len() > limit || closure.len() > limit || fields.len() > limit {
        return Err(too_many());
    }
    Ok(TaskScope {
        operations: OPERATION_NAMES.iter().map(|name| (*name).into()).collect(),
        objects,
        fields,
        tracks,
        bus_sidechain_closure: closure,
        asset_roots: vec![],
        base,
        consent_refs: vec![],
    })
}

/// What one run may create: enough for a round of notes, and few enough that a
/// Director can still write the scope out for its Editor.
const NEW_SHOTS: usize = 8;
const NEW_TRACKS: usize = 16;
const NEW_CLIPS: usize = 64;

/// Name the ids Core will give to what a run makes: those right after the
/// highest in use. A document close to the scope limit gets as many as fit.
fn reserve_new_ids(
    document: &Document,
    objects: &mut BTreeSet<String>,
    tracks: &mut BTreeSet<String>,
    limit: usize,
) {
    let after = |first: Option<u64>, count| {
        std::iter::successors(first, |id| id.checked_add(1)).take(count)
    };
    let shots = after(document.next_composite_id().ok().map(|id| id.0), NEW_SHOTS);
    let new_tracks = after(document.next_track_id().ok().map(|id| id.0), NEW_TRACKS);
    let clips = after(document.next_clip_id().ok().map(|id| id.0), NEW_CLIPS);
    let groups = shots
        .map(|id| vec![format!("composite:{id}")])
        .chain(new_tracks.map(|id| vec![format!("track:{id}"), format!("mix:{id}")]))
        .chain(clips.map(|id| vec![format!("clip:{id}")]));
    for group in groups {
        if objects.len() + group.len() > limit {
            break;
        }
        tracks.extend(group.iter().filter(|id| id.starts_with("track:")).cloned());
        objects.extend(group);
    }
}

#[cfg(test)]
mod tests {
    use super::super::orchestration_records::BranchBinding;
    use super::*;
    use kinewright_core::{
        AssetId, AudioBus, ColorDescription, MediaAsset, MediaKind, MediaSourceFingerprint,
        ParamValue, Rational, TemplateFields, TimeCode,
    };
    use kinewright_project::bundle_records::{ObjectRef, RecordKind};

    fn fixture() -> Document {
        let mut document = Document::default();
        let track = |id, kind| Track {
            id: TrackId(id),
            kind,
            name: None,
            sync_lock: true,
            clips: vec![],
        };
        apply_batch(
            &mut document,
            &[
                Operation::AddAsset {
                    asset: MediaAsset {
                        remote_locator: None,
                        id: AssetId(1),
                        path: "fixture.mp4".into(),
                        name: "fixture".into(),
                        duration: TimeCode(600),
                        fps: Rational::new(30, 1).unwrap(),
                        kind: MediaKind::AudioVideo,
                        resolution: Some((1920, 1080)),
                        source_fingerprint: MediaSourceFingerprint::default(),
                        color_description: ColorDescription::default(),
                        hdr_source_metadata: Vec::new(),
                        assumed_from: None,
                    },
                },
                Operation::AddTrack {
                    track: track(1, TrackKind::Video),
                },
                Operation::AddTrack {
                    track: track(2, TrackKind::Audio),
                },
                Operation::AddTrack {
                    track: track(3, TrackKind::Audio),
                },
                Operation::AddClip {
                    track: TrackId(1),
                    asset: AssetId(1),
                    at: TimeCode(120),
                    source: TimeCode(0)..TimeCode(60),
                },
                Operation::AddClip {
                    track: TrackId(2),
                    asset: AssetId(1),
                    at: TimeCode(0),
                    source: TimeCode(0)..TimeCode(60),
                },
                Operation::AddClip {
                    track: TrackId(3),
                    asset: AssetId(1),
                    at: TimeCode(120),
                    source: TimeCode(0)..TimeCode(60),
                },
            ],
        )
        .unwrap();
        document
    }

    fn base() -> BranchBinding {
        BranchBinding {
            branch: serde_json::from_value(Value::String(format!("{:032x}", 1))).unwrap(),
            head: serde_json::from_value(Value::String(format!("{:032x}", 2))).unwrap(),
            checkpoint: ObjectRef {
                sha256: "3".repeat(64),
                byte_length: 1,
                record_kind: RecordKind::BranchCheckpoint,
            },
            document_hash: "4".repeat(64),
        }
    }

    fn blender_scene() -> kinewright_core::BlenderScene {
        kinewright_core::BlenderScene {
            id: kinewright_core::BlenderSceneId(1),
            sha256: "e".repeat(64),
            byte_len: 9,
            title: "phone".into(),
            source_path: "/private/phone.blend".into(),
        }
    }

    fn policy(document: &Document, role: Role) -> TaskPolicy {
        let mut fields: BTreeSet<String> = FIELDS
            .iter()
            .flat_map(|(kind, fields)| fields.iter().map(move |field| format!("{kind}.{field}")))
            .collect();
        for descriptor in kinewright_core::EFFECT_DESCRIPTORS {
            for parameter in descriptor.parameters {
                fields.insert(format!("effect.parameters.{}", parameter.name));
                fields.insert(format!("effect.keyframes.{}", parameter.name));
            }
        }
        fields.insert("effect.parameters.path".into());
        let mut objects: BTreeSet<_> = timeline_objects(document).unwrap().into_keys().collect();
        for clip in 1..=10 {
            objects.insert(format!("clip:{clip}"));
            for effect in 1..=4 {
                objects.insert(format!("effect:{clip}:{effect}"));
            }
        }
        objects.extend(["mix:1", "mix:2", "mix:3", "bus:1", "bus:2"].map(str::to_owned));
        TaskPolicy {
            role,
            scope: TaskScope {
                operations: OPERATION_NAMES.iter().map(|name| (*name).into()).collect(),
                objects,
                fields,
                tracks: ["track:1", "track:2", "track:3"].map(str::to_owned).into(),
                bus_sidechain_closure: ["track:1", "track:2", "track:3", "bus:1", "bus:2"]
                    .map(str::to_owned)
                    .into(),
                asset_roots: vec![],
                consent_refs: vec![],
                base: base(),
            },
        }
    }

    mod followers;

    fn audio(clip: u64, gain: i32) -> Operation {
        Operation::SetClipAudio {
            clip: ClipId(clip),
            gain_tenth_db: gain,
            fade_in_frames: TimeCode(3),
            fade_out_frames: TimeCode(4),
        }
    }

    fn effect(name: &str, id: u64) -> Effect {
        Effect {
            id: EffectId(id),
            name: name.into(),
            parameters: BTreeMap::new(),
            keyframes: BTreeMap::new(),
            enabled: true,
            enabled_curve: None,
        }
    }

    #[test]
    fn exposure_scope_requires_one_visible_ungraded_shot_for_its_whole_duration() {
        let mut document = fixture();
        let id = ClipId(1);
        let offer = |d: &Document| exposure_scope(d, &base(), id);
        assert!(offer(&document).is_some());
        assert!(
            !director_scope(&document, base())
                .unwrap()
                .operations
                .contains(NOTE_EXPOSURE)
        );
        assert!(exposure_scope(&document, &base(), ClipId(2)).is_none());
        for change in [
            |c: &mut Clip| c.enabled = false,
            |c: &mut Clip| c.speed_percent = 200,
            |c: &mut Clip| c.effects.push(effect("primary_correction", 1)),
            |c: &mut Clip| {
                c.transition_in = Some(kinewright_core::Transition {
                    name: "fade_from_white".into(),
                    duration: TimeCode(2),
                });
            },
        ] {
            let mut changed = document.clone();
            change(&mut changed.tracks[0].clips[0]);
            assert!(offer(&changed).is_none());
        }
        // The other use starts on the last frame, away from the note.
        let shot = &document.tracks[0].clips[0];
        let end = shot
            .timeline_start
            .checked_add(document.clip_duration(shot).unwrap())
            .unwrap();
        document.tracks[2].kind = TrackKind::Video;
        document.tracks[2].clips[0].timeline_start = end;
        assert!(offer(&document).is_some());
        document.tracks[2].clips[0].timeline_start = TimeCode(end.0 - 1);
        assert!(offer(&document).is_none());
    }

    #[test]
    fn exposure_scope_only_allows_a_single_static_nonzero_correction() {
        let document = fixture();
        let clip = ClipId(1);
        let policy = TaskPolicy {
            role: Role::Colour,
            scope: exposure_scope(&document, &base(), clip).unwrap(),
        };
        let correction = |value| {
            let mut grade = effect("primary_correction", 1);
            grade
                .parameters
                .insert("exposure_milli_stops".into(), ParamValue::Integer(value));
            grade
        };
        let add = |effect| Operation::AddEffect { clip, effect };
        let accepts = |ops: &[Operation]| policy.validate_batch(&document, ops).is_ok();
        let op = add(correction(-250));
        assert!(accepts(std::slice::from_ref(&op)));
        assert!(!accepts(&[op.clone(), op.clone()]));
        assert!(!accepts(&[Operation::InComposite {
            composite: MAIN_TIMELINE,
            operation: Box::new(op)
        }]));
        let mut extra = correction(250);
        extra
            .parameters
            .insert("temperature_percent".into(), ParamValue::Integer(1));
        let mut disabled = correction(250);
        disabled.enabled = false;
        let mut animated = correction(250);
        animated.keyframes.insert(
            "exposure_milli_stops".into(),
            kinewright_core::AutomationCurve {
                motion: None,
                keyframes: vec![kinewright_core::Keyframe {
                    at: TimeCode(0),
                    value: 250,
                    interpolation: kinewright_core::KeyframeInterpolation::Linear,
                    tangent_in: 0,
                    tangent_out: 0,
                }],
            },
        );
        for denied in [
            extra,
            disabled,
            animated,
            correction(0),
            correction(5001),
            effect("color_wheels", 1),
        ] {
            assert!(!accepts(&[add(denied)]));
        }
        let mut after = document.clone();
        apply_batch(&mut after, &[add(correction(250))]).unwrap();
        assert!(
            policy
                .validate_batch(&after, &[add(correction(-250))])
                .is_err()
        );
    }

    fn bus(id: u64, tracks: &[u64], sidechains: &[u64]) -> AudioBus {
        AudioBus {
            id: AudioBusId(id),
            name: format!("bus {id}"),
            tracks: tracks.iter().map(|id| TrackId(*id)).collect(),
            gain_tenth_db: 0,
            gain_curve: None,
            effects: vec![],
            ducking_sidechain_tracks: sidechains.iter().map(|id| TrackId(*id)).collect(),
        }
    }

    #[test]
    fn scoped_audio_batch_changes_shaping_without_mutating_the_validation_input() {
        let document = fixture();
        let original = document.clone();
        let policy = TaskPolicy {
            role: Role::Audio,
            scope: TaskScope {
                operations: ["set_clip_audio".into()].into(),
                objects: ["track:2", "clip:2", "asset:1"].map(str::to_owned).into(),
                fields: [
                    "clip.audio_gain_tenth_db",
                    "clip.audio_fade_in_frames",
                    "clip.audio_fade_out_frames",
                ]
                .map(str::to_owned)
                .into(),
                tracks: ["track:2".into()].into(),
                bus_sidechain_closure: ["track:2".into()].into(),
                asset_roots: vec![],
                consent_refs: vec![],
                base: base(),
            },
        };
        let operations = [audio(2, -90), audio(2, -120)];
        policy.validate_batch(&document, &operations).unwrap();
        assert_eq!(document, original);
        let mut applied = document.clone();
        apply_batch(&mut applied, &operations).unwrap();
        let clip = applied.clip(ClipId(2)).unwrap();
        assert_eq!(
            (
                clip.audio_gain_tenth_db,
                clip.audio_fade_in_frames,
                clip.audio_fade_out_frames
            ),
            (-120, TimeCode(3), TimeCode(4))
        );
        assert_eq!(applied.tracks[0], document.tracks[0]);
        assert_eq!(applied.color_context, document.color_context);
    }

    #[test]
    fn operation_object_field_and_track_permissions_are_independent() {
        let document = fixture();
        let allowed = policy(&document, Role::Audio);
        allowed.validate_batch(&document, &[audio(2, -40)]).unwrap();
        for missing in ["operation", "object", "field", "track", "closure"] {
            let mut narrowed = allowed.clone();
            match missing {
                "operation" => {
                    narrowed.scope.operations.remove("set_clip_audio");
                }
                "object" => {
                    narrowed.scope.objects.remove("clip:2");
                }
                "field" => {
                    narrowed.scope.fields.remove("clip.audio_gain_tenth_db");
                }
                "track" => {
                    narrowed.scope.tracks.remove("track:2");
                }
                "closure" => {
                    narrowed.scope.bus_sidechain_closure.remove("track:2");
                }
                _ => unreachable!(),
            }
            assert!(
                narrowed
                    .validate_batch(&document, &[audio(2, -40)])
                    .is_err(),
                "missing {missing}"
            );
        }
    }

    const SHOT: CompositeId = CompositeId(1);

    /// The fixture with its picture clip 1 and sound clip 2 inside one shot,
    /// and a policy that covers everything in it.
    fn shot_fixture(role: Role) -> (Document, TaskPolicy) {
        let mut document = fixture();
        apply_batch(
            &mut document,
            &[Operation::MakeComposite {
                composite: SHOT,
                name: "sky".into(),
                clips: vec![ClipId(1), ClipId(2)],
            }],
        )
        .unwrap();
        let mut policy = policy(&document, role);
        for timeline in document.timelines() {
            for track in timeline.tracks {
                let id = format!("track:{}", track.id);
                policy.scope.objects.insert(id.clone());
                policy.scope.tracks.insert(id.clone());
                policy.scope.bus_sidechain_closure.insert(id);
                for clip in &track.clips {
                    policy.scope.objects.insert(format!("clip:{}", clip.id));
                }
            }
        }
        policy.scope.objects.insert(format!("composite:{SHOT}"));
        (document, policy)
    }

    fn shot_track(document: &Document, kind: TrackKind) -> TrackId {
        document
            .composite_timeline(SHOT)
            .unwrap()
            .tracks
            .iter()
            .find(|track| track.kind == kind)
            .unwrap()
            .id
    }

    /// Everything a sound edit needs on the main timeline it needs in a shot,
    /// with the shot itself on top.
    #[test]
    fn an_edit_inside_a_shot_needs_every_permission_it_needs_outside() {
        let (document, allowed) = shot_fixture(Role::Audio);
        let edit = [audio(2, -40).inside(SHOT)];
        allowed.validate_batch(&document, &edit).unwrap();
        let track = format!("track:{}", shot_track(&document, TrackKind::Audio));
        for missing in [
            "set_clip_audio",
            "composite",
            "clip",
            "field",
            "track",
            "closure",
        ] {
            let mut narrowed = allowed.clone();
            let scope = &mut narrowed.scope;
            let had = match missing {
                "set_clip_audio" => scope.operations.remove(missing),
                "composite" => scope.objects.remove("composite:1"),
                "clip" => scope.objects.remove("clip:2"),
                "field" => scope.fields.remove("clip.audio_gain_tenth_db"),
                "track" => scope.tracks.remove(&track),
                "closure" => scope.bus_sidechain_closure.remove(&track),
                _ => unreachable!(),
            };
            assert!(had, "the policy had {missing}");
            assert!(
                narrowed.validate_batch(&document, &edit).is_err(),
                "missing {missing}"
            );
        }
        // Being allowed to edit in shots is not being allowed any one edit.
        let mut wrapper_only = allowed.clone();
        wrapper_only.scope.operations = ["in_composite".to_owned()].into();
        assert!(wrapper_only.validate_batch(&document, &edit).is_err());
        // The clip is not on the main timeline, so the bare edit names nothing.
        assert!(allowed.validate_batch(&document, &[audio(2, -40)]).is_err());
    }

    #[test]
    fn model_placement_needs_the_model_and_motion_grants_even_in_a_shot() {
        let (mut document, mut motion) = shot_fixture(Role::Motion);
        let asset = kinewright_core::ModelAsset {
            id: kinewright_core::ModelAssetId(1),
            title: "Triangle".into(),
            sha256: "a".repeat(64),
            source_path: "Triangle.glb".into(),
            byte_len: 24,
            triangles: 1,
            animation: None,
            ignored_extensions: vec![],
            parts: None,
            cameras: None,
        };
        let add = Operation::AddModelClip {
            model_asset: asset.id,
            track: shot_track(&document, TrackKind::Video),
            timeline_start: TimeCode(1_000),
            duration: TimeCode(30),
            effects: vec![],
        };
        document.model_assets.push(asset.clone());
        motion.scope.objects.insert("model:1".into());
        let tune = Operation::SetEffectParam {
            clip: document.next_clip_id().unwrap(),
            effect: EffectId(1),
            name: "lens_mm".into(),
            value: ParamValue::Integer(80),
        };
        let edits = [add.inside(SHOT), tune.inside(SHOT)];
        motion.validate_batch(&document, &edits).unwrap();
        for role in [Role::Audio, Role::Colour, Role::Editor, Role::Reviewer] {
            let mut other = motion.clone();
            other.role = role;
            assert!(other.validate_batch(&document, &edits).is_err());
        }
        let mut director = motion.clone();
        director.role = Role::Director;
        director.validate_batch(&document, &edits).unwrap();
        for edit in [
            Operation::AddModelAsset {
                asset: asset.clone(),
            },
            Operation::RemoveModelAsset {
                model_asset: asset.id,
            },
            Operation::UpdateModelAsset { asset },
            Operation::SetBlenderScene {
                scene: blender_scene(),
                previous_sha256: None,
            },
        ] {
            assert!(director.validate_batch(&document, &[edit]).is_err());
        }
        let mut scened = document.clone();
        scened.blender_scenes.push(blender_scene());
        assert!(
            director
                .validate_history_change(&document, &scened)
                .is_err()
        );
        director.validate_batch(&scened, &edits).unwrap();
        let mut changed = document.clone();
        changed.model_assets[0].sha256 = "b".repeat(64);
        assert!(
            director
                .validate_history_change(&document, &changed)
                .is_err()
        );
        let mut placed = document.clone();
        kinewright_core::apply_batch(&mut placed, &edits).unwrap();
        director.validate_batch(&placed, &edits[1..]).unwrap();
        director.scope.objects.remove("model:1");
        assert!(director.validate_batch(&document, &edits).is_err());
        assert!(director.validate_batch(&placed, &edits[1..]).is_err());
        motion.scope.operations.remove("add_model_clip");
        assert!(motion.validate_batch(&document, &edits).is_err());
    }

    // This file is also built on its own, so its fixtures are its own.
    fn monitor() -> kinewright_core::ModelAsset {
        kinewright_core::ModelAsset {
            id: kinewright_core::ModelAssetId(1),
            title: "Monitor".into(),
            sha256: "b".repeat(64),
            source_path: "Monitor.glb".into(),
            byte_len: 24,
            triangles: 2,
            animation: None,
            ignored_extensions: vec![],
            parts: Some(vec![format!("Display#{}", "a".repeat(32))]),
            cameras: Some(vec![format!("Dolly#{}", "c".repeat(32))]),
        }
    }

    fn on_monitor(shot: CompositeId) -> kinewright_core::ModelScreen {
        let part = monitor().parts.unwrap().remove(0);
        kinewright_core::ModelScreen { part, shot }
    }

    /// `shot_fixture` with a granted model clip on track 20.
    fn model_fixture(role: Role) -> (Document, TaskPolicy, ClipId) {
        let (mut document, mut policy) = shot_fixture(role);
        let asset = monitor();
        let model = document.next_clip_id().unwrap();
        document.model_assets.push(asset.clone());
        apply_batch(
            &mut document,
            &[
                Operation::AddTrack {
                    track: Track {
                        id: TrackId(20),
                        kind: TrackKind::Video,
                        name: None,
                        sync_lock: true,
                        clips: vec![],
                    },
                },
                Operation::AddModelClip {
                    model_asset: asset.id,
                    track: TrackId(20),
                    timeline_start: TimeCode(0),
                    duration: TimeCode(30),
                    effects: vec![],
                },
            ],
        )
        .unwrap();
        for object in ["model:1".into(), "track:20".into(), format!("clip:{model}")] {
            policy.scope.objects.insert(object);
        }
        policy.scope.tracks.insert("track:20".into());
        (document, policy, model)
    }

    #[test]
    fn a_model_screen_needs_motion_the_model_and_every_shot_it_shows() {
        let (mut document, mut motion, clip) = model_fixture(Role::Motion);
        let spare = CompositeId(2);
        let add = Operation::AddComposite {
            composite: spare,
            name: "spare".into(),
        };
        apply_batch(&mut document, &[add]).unwrap();
        motion.scope.objects.insert(format!("composite:{spare}"));
        let show = |shot: Option<CompositeId>| {
            [Operation::SetModelScreen {
                clip,
                screen: shot.map(on_monitor),
            }]
        };
        let refused_without = |document: &Document, edit: &[Operation], object: &str| {
            let mut narrowed = motion.clone();
            assert!(narrowed.scope.objects.remove(object), "{object}");
            let refused = narrowed.validate_batch(document, edit).unwrap_err();
            assert!(refused.contains(object), "{object}: {refused}");
        };
        let assign = show(Some(SHOT));
        motion.validate_batch(&document, &assign).unwrap();
        for object in [
            "model:1",
            "composite:1",
            "track:20",
            &format!("clip:{clip}"),
        ] {
            refused_without(&document, &assign, object);
        }
        for role in [Role::Audio, Role::Colour, Role::Editor, Role::Reviewer] {
            let mut other = motion.clone();
            other.role = role;
            assert!(other.validate_batch(&document, &assign).is_err());
        }
        let mut unlisted = motion.clone();
        assert!(unlisted.scope.operations.remove("set_model_screen"));
        assert!(unlisted.validate_batch(&document, &assign).is_err());

        // Taking a shot off a screen is an edit of that shot's place too.
        apply_batch(&mut document, &assign).unwrap();
        for edit in [show(Some(spare)), show(None)] {
            motion.validate_batch(&document, &edit).unwrap();
            refused_without(&document, &edit, "composite:1");
        }
        refused_without(&document, &show(Some(spare)), "composite:2");
    }

    #[test]
    fn an_edit_inside_a_shot_needs_the_model_that_shows_it() {
        let (mut document, allowed, clip) = model_fixture(Role::Editor);
        let trim = [Operation::TrimClip {
            clip: ClipId(1),
            new_source: TimeCode(5)..TimeCode(60),
        }
        .inside(SHOT)];
        let key = format!("clip:{clip}");
        let mut narrowed = allowed.clone();
        narrowed.scope.objects.remove(&key);
        narrowed.validate_batch(&document, &trim).unwrap();
        let assign = Operation::SetModelScreen {
            clip,
            screen: Some(on_monitor(SHOT)),
        };
        apply_batch(&mut document, &[assign]).unwrap();
        allowed.validate_batch(&document, &trim).unwrap();
        let refused = narrowed.validate_batch(&document, &trim).unwrap_err();
        assert!(refused.contains(&key), "{refused}");
    }

    /// What plays the shot around a model does not play the shot on its screen.
    #[test]
    fn sound_stops_at_a_model_screen() {
        let (mut document, mut allowed, clip) = model_fixture(Role::Audio);
        let outer = CompositeId(2);
        apply_batch(
            &mut document,
            &[
                Operation::SetModelScreen {
                    clip,
                    screen: Some(on_monitor(SHOT)),
                },
                Operation::MakeComposite {
                    composite: outer,
                    name: "outer".into(),
                    clips: vec![clip],
                },
                Operation::AddTrack {
                    track: Track {
                        id: TrackId(30),
                        kind: TrackKind::Audio,
                        name: None,
                        sync_lock: true,
                        clips: vec![],
                    },
                },
                Operation::AddCompositeClip {
                    track: TrackId(30),
                    composite: outer,
                    at: TimeCode(0),
                    source: TimeCode(0)..TimeCode(30),
                },
            ],
        )
        .unwrap();
        for track in document
            .timelines()
            .flat_map(|timeline| timeline.tracks)
            .filter(|track| track.id != TrackId(30))
        {
            let id = format!("track:{}", track.id);
            allowed.scope.objects.insert(id.clone());
            allowed.scope.tracks.insert(id);
            for clip in &track.clips {
                allowed.scope.objects.insert(format!("clip:{}", clip.id));
            }
        }
        // No permission to edit the silent screen or its containing shot.
        allowed.scope.objects.remove(&format!("clip:{clip}"));
        allowed.scope.objects.remove("track:20");
        allowed.scope.tracks.remove("track:20");
        allowed.scope.objects.remove(&format!("composite:{outer}"));
        // The audio role can only edit the audio track. A director can
        // also change the gain on the video clip's own sound.
        for (source, role) in [(2, Role::Audio), (1, Role::Director)] {
            let mut task = allowed.clone();
            task.role = role;
            let change = [audio(source, -40).inside(SHOT)];
            task.validate_batch(&document, &change).unwrap();
            let mut edited = document.clone();
            apply_batch(&mut edited, &change).unwrap();
            task.validate_history_change(&edited, &document).unwrap();
        }

        let player = document
            .tracks
            .iter()
            .flat_map(|track| &track.clips)
            .find(|clip| clip.content.composite() == Some(SHOT))
            .unwrap();
        let key = format!("clip:{}", player.id);
        assert!(allowed.scope.objects.remove(&key));
        let error = allowed
            .validate_batch(&document, &[audio(2, -40).inside(SHOT)])
            .unwrap_err();
        assert!(error.contains(&key), "{error}");
    }

    #[test]
    fn a_model_camera_needs_motion_the_operation_and_the_model_anywhere() {
        let (mut document, mut motion, clip) = model_fixture(Role::Motion);
        let key = monitor().cameras.unwrap().remove(0);
        let matched = kinewright_core::MatchedCamera {
            lens_um: 36_504,
            tilt_mdeg: 23_049,
            yaw_mdeg: -3_000,
            roll_mdeg: 8_049,
            center_x_ppm: 750_000,
            center_y_ppm: 500_000,
        };
        let desk = CompositeId(2);
        for nested in [false, true] {
            let place = |edit: Operation| if nested { edit.inside(desk) } else { edit };
            if nested {
                let make = Operation::MakeComposite {
                    composite: desk,
                    name: "desk".into(),
                    clips: vec![clip],
                };
                apply_batch(&mut document, &[make]).unwrap();
                let track = document.composite(desk).unwrap().tracks[0].id;
                let shown = document
                    .tracks
                    .iter()
                    .flat_map(|track| &track.clips)
                    .find(|clip| clip.content.composite() == Some(desk))
                    .unwrap()
                    .id;
                for object in [
                    format!("track:{track}"),
                    format!("clip:{shown}"),
                    format!("composite:{desk}"),
                ] {
                    motion.scope.objects.insert(object);
                }
                motion.scope.tracks.insert(format!("track:{track}"));
            }
            let set = |camera| [place(Operation::SetModelCamera { clip, camera })];
            for camera in [
                Some(kinewright_core::ModelCamera::File { key: key.clone() }),
                Some(kinewright_core::ModelCamera::Matched(matched)),
                None,
            ] {
                let edit = set(camera);
                motion.validate_batch(&document, &edit).unwrap();
                let mut edited = document.clone();
                apply_batch(&mut edited, &edit).unwrap();
                motion.validate_history_change(&edited, &document).unwrap();
                for object in ["model:1", &format!("clip:{clip}")] {
                    let mut narrowed = motion.clone();
                    assert!(narrowed.scope.objects.remove(object));
                    let refused = narrowed.validate_batch(&document, &edit).unwrap_err();
                    assert!(refused.contains(object), "{object}: {refused}");
                }
                for role in [Role::Audio, Role::Colour, Role::Editor, Role::Reviewer] {
                    let mut other = motion.clone();
                    other.role = role;
                    assert!(other.validate_batch(&document, &edit).is_err(), "{role:?}");
                }
                let mut unlisted = motion.clone();
                assert!(unlisted.scope.operations.remove("set_model_camera"));
                assert!(unlisted.validate_batch(&document, &edit).is_err());
            }
        }
    }

    #[test]
    fn a_copied_floor_or_shutter_stays_on_models() {
        let (mut document, mut motion, model) = model_fixture(Role::Motion);
        let second = document.next_clip_id().unwrap();
        let floor = kinewright_core::Effect {
            id: EffectId(9),
            name: kinewright_core::MODEL_FLOOR_EFFECT.into(),
            parameters: kinewright_core::ModelFloorLook::default().parameters(),
            keyframes: BTreeMap::default(),
            enabled: true,
            enabled_curve: None,
        };
        let shutter = kinewright_core::Effect {
            id: EffectId(10),
            name: kinewright_core::MODEL_SHUTTER_EFFECT.into(),
            parameters: kinewright_core::ModelShutterLook {
                shutter_degrees: 180,
            }
            .parameters(),
            ..floor.clone()
        };
        let [add_floor, add_shutter] = [floor, shutter].map(|effect| Operation::AddEffect {
            clip: model,
            effect,
        });
        for (id, add) in [(9, &add_floor), (10, &add_shutter)] {
            motion.scope.objects.insert(format!("effect:{model}:{id}"));
            motion
                .validate_batch(&document, std::slice::from_ref(add))
                .unwrap();
            let mut colour = motion.clone();
            colour.role = Role::Colour;
            colour
                .validate_batch(&document, std::slice::from_ref(add))
                .unwrap_err();
        }
        apply_batch(
            &mut document,
            &[
                add_floor,
                add_shutter,
                Operation::AddSolidClip {
                    track: TrackId(20),
                    timeline_start: TimeCode(30),
                    duration: TimeCode(30),
                    color: kinewright_core::SolidColor { r: 1, g: 2, b: 3 },
                },
            ],
        )
        .unwrap();
        motion.scope.objects.insert(format!("clip:{second}"));
        let copy = |names| {
            [Operation::CopyClipAttributes {
                from_clip: model,
                to_clip: second,
                names,
                include_keyframes: false,
            }]
        };
        // Nothing on the model clip applies to the solid, as with its own look.
        let refused = motion.validate_batch(&document, &copy(None)).unwrap_err();
        assert!(
            refused.contains("no classified source effects"),
            "{refused}"
        );
    }

    #[test]
    fn particles_inside_a_shot_need_motion_and_the_inner_grant() {
        let (document, mut motion) = shot_fixture(Role::Motion);
        let add = Operation::AddParticleClip {
            track: shot_track(&document, TrackKind::Video),
            timeline_start: TimeCode(1_000),
            duration: TimeCode(30),
            preset: kinewright_core::ParticlePreset::Snow,
            effects: vec![],
        };
        let tune = Operation::SetEffectParam {
            clip: document.next_clip_id().unwrap(),
            effect: EffectId(1),
            name: "amount".into(),
            value: ParamValue::Integer(400),
        };
        let edits = [add.inside(SHOT), tune.inside(SHOT)];
        motion.validate_batch(&document, &edits).unwrap();
        for role in [Role::Audio, Role::Colour, Role::Editor, Role::Reviewer] {
            let mut other = motion.clone();
            other.role = role;
            assert!(other.validate_batch(&document, &edits).is_err());
        }
        motion.scope.operations.remove("add_particle_clip");
        assert!(motion.validate_batch(&document, &edits).is_err());
    }

    #[test]
    fn a_role_cannot_do_inside_a_shot_what_it_cannot_do_outside() {
        for role in [Role::Audio, Role::Editor, Role::Reviewer] {
            let (document, policy) = shot_fixture(role);
            let picture = shot_track(&document, TrackKind::Video);
            for operation in [
                audio(1, -40),
                audio(2, -40),
                Operation::DeleteClip { clip: ClipId(1) },
                Operation::RemoveTrack { track: picture },
                Operation::AddEffect {
                    clip: ClipId(1),
                    effect: effect("brightness", 1),
                },
                Operation::RelinkAsset {
                    asset: AssetId(1),
                    candidate: kinewright_core::RelinkCandidate {
                        path: "other.mp4".into(),
                        fingerprint: MediaSourceFingerprint::default(),
                        kind: MediaKind::AudioVideo,
                        fps: Rational::new(30, 1).unwrap(),
                        duration: TimeCode(600),
                        resolution: Some((1920, 1080)),
                    },
                    allow_unverified_source: true,
                },
            ] {
                // The same edit on the same clips, with the shot open as if it
                // were the main timeline, is what the wrapped one is held to.
                let open = document.opened_at(SHOT).unwrap();
                let mut tracks = BTreeSet::new();
                let outside = policy.validate_operation(&open, &operation, &mut tracks);
                let inside = policy.validate_batch(&document, &[operation.clone().inside(SHOT)]);
                if outside.is_err() {
                    assert!(inside.is_err(), "{role:?} {operation:?}");
                }
            }
        }
        let (document, reviewer) = shot_fixture(Role::Reviewer);
        assert!(
            reviewer
                .validate_batch(&document, &[audio(2, -40).inside(SHOT)])
                .is_err()
        );
        let (document, audio_role) = shot_fixture(Role::Audio);
        for operation in [
            Operation::DeleteClip { clip: ClipId(1) }.inside(SHOT),
            Operation::RemoveComposite { composite: SHOT },
            Operation::RenameComposite {
                composite: SHOT,
                name: "x".into(),
            },
            Operation::SetTemplateFields {
                composite: SHOT,
                fields: TemplateFields::Selected(vec![]),
            },
            Operation::InComposite {
                composite: SHOT,
                operation: Box::new(audio(2, -40).inside(SHOT)),
            },
        ] {
            assert!(
                audio_role
                    .validate_batch(&document, std::slice::from_ref(&operation))
                    .is_err(),
                "{operation:?}"
            );
        }
    }

    #[test]
    fn an_older_scope_can_add_and_remove_a_plain_shot_but_not_delete_a_field_list() {
        let mut document = fixture();
        let mut editor = policy(&document, Role::Editor);
        editor.scope.objects.insert(format!("composite:{SHOT}"));
        editor.scope.operations.remove("set_template_fields");
        editor.scope.fields.remove("composite.template_fields");
        let add = Operation::AddComposite {
            composite: SHOT,
            name: "Card".into(),
        };
        let remove = Operation::RemoveComposite { composite: SHOT };
        editor
            .validate_batch(&document, &[add.clone(), remove.clone()])
            .unwrap();

        apply_batch(
            &mut document,
            &[
                add,
                Operation::SetTemplateFields {
                    composite: SHOT,
                    fields: TemplateFields::Selected(vec![]),
                },
            ],
        )
        .unwrap();
        let reason = editor.validate_batch(&document, &[remove]).unwrap_err();
        assert!(
            reason.contains("field outside scope: composite.template_fields"),
            "{reason}"
        );
    }

    #[test]
    fn template_fields_need_the_shot_and_its_fields_but_no_showing_clips() {
        let (document, mut policy) = shot_fixture(Role::Editor);
        policy.scope.objects = BTreeSet::from([format!("composite:{SHOT}")]);
        policy.scope.tracks.clear();
        policy.scope.fields = BTreeSet::from(["composite.template_fields".to_owned()]);
        let edit = [Operation::SetTemplateFields {
            composite: SHOT,
            fields: TemplateFields::Selected(Vec::new()),
        }];
        policy.validate_batch(&document, &edit).unwrap();

        let mut unnamed = policy.clone();
        unnamed.scope.fields.clear();
        assert!(unnamed.validate_batch(&document, &edit).is_err());
        policy.scope.objects.clear();
        assert!(policy.validate_batch(&document, &edit).is_err());
    }

    #[test]
    fn director_scope_allows_unrelated_edits_but_protects_saved_motion_tracks() {
        let mut document = fixture();
        let cases: Value = serde_json::from_str(include_str!(
            "../../../kinewright-core/tests/support/history_operation_cases.json"
        ))
        .unwrap();
        let save =
            serde_json::from_value::<Operation>(cases["SetMotionTrack"]["operation"].clone())
                .unwrap();
        save.apply(&mut document).unwrap();
        let editor = TaskPolicy {
            role: Role::Editor,
            scope: director_scope(&document, base()).unwrap(),
        };
        let mut altered = document.clone();
        altered.motion_tracks.clear();
        assert!(editor.validate_history_change(&document, &altered).is_err());
        editor
            .validate_batch(
                &document,
                &[Operation::SplitClip {
                    clip: ClipId(2),
                    at: TimeCode(10),
                }],
            )
            .unwrap();
        assert!(
            editor
                .validate_batch(&document, &[Operation::DeleteClip { clip: ClipId(1) }])
                .is_err()
        );
    }

    #[test]
    fn revise_cut_accepts_import_metadata_and_named_tracks() {
        let mut document = fixture();
        document.tracks[0].name = Some("Interview".into());
        document.media_pool[0].path.clear();
        document.media_pool[0].remote_locator = Some(kinewright_core::RemoteLocator::new(
            "file://host/interview.mov".into(),
        ));
        document.imported_from.push(kinewright_core::ImportRecord {
            format: kinewright_core::InterchangeFormat::Otio,
            format_version: "Timeline.1".into(),
            source_name: "Interview.otio".into(),
            source_sha256: "a".repeat(64),
            start_offset_frames: 0,
            items: 3,
            exact: 3,
            approximated: 0,
            dropped: 0,
            media: kinewright_core::MediaCounts {
                assets: 1,
                offline: 1,
                remote: 1,
                ..Default::default()
            },
            estimated_assets: vec![AssetId(1)..AssetId(2)],
            retimed_source_end_drift_frames: None,
            rows: vec![],
            omitted_codes: vec![],
        });
        let editor = TaskPolicy {
            role: Role::Editor,
            scope: director_scope(&document, base()).unwrap(),
        };
        editor
            .validate_batch(
                &document,
                &[Operation::MakeComposite {
                    composite: SHOT,
                    name: "interview".into(),
                    clips: vec![ClipId(1)],
                }],
            )
            .unwrap();
        let mut changed = document.clone();
        changed.imported_from[0].source_name = "other.otio".into();
        assert!(editor.validate_history_change(&document, &changed).is_err());
    }

    #[test]
    fn a_shot_can_carry_a_graded_clip_without_granting_effect_tuning() {
        let mut document = fixture();
        let mut opacity = effect("opacity", 1);
        opacity
            .parameters
            .insert("percent".into(), ParamValue::Integer(50));
        apply_batch(
            &mut document,
            &[Operation::AddEffect {
                clip: ClipId(1),
                effect: opacity,
            }],
        )
        .unwrap();
        let editor = TaskPolicy {
            role: Role::Editor,
            scope: director_scope(&document, base()).unwrap(),
        };
        let make = Operation::MakeComposite {
            composite: SHOT,
            name: "half".into(),
            clips: vec![ClipId(1)],
        };
        editor
            .validate_batch(&document, std::slice::from_ref(&make))
            .unwrap();
        let mut after = document.clone();
        make.apply(&mut after).unwrap();
        editor.validate_history_change(&after, &document).unwrap();
        let tune = Operation::SetEffectParam {
            clip: ClipId(1),
            effect: EffectId(1),
            name: "percent".into(),
            value: ParamValue::Integer(90),
        }
        .inside(SHOT);
        assert!(
            editor
                .validate_batch(&after, std::slice::from_ref(&tune))
                .is_err()
        );
        tune.apply(&mut after).unwrap();
        assert!(editor.validate_history_change(&document, &after).is_err());
    }

    /// A run starts with ids for what it will make, so its agents can build a
    /// shot, cut inside it and show it again, and nothing past those ids.
    #[test]
    fn a_run_may_create_a_few_shots_tracks_and_clips() {
        let document = fixture();
        let scope = director_scope(&document, base()).unwrap();
        let next = document.next_clip_id().unwrap().0;
        let named = |kind: &str, first: u64, count: usize| {
            let listed = |id: u64| scope.objects.contains(&format!("{kind}:{id}"));
            (first..).take(count).all(listed) && !listed(first + count as u64)
        };
        assert!(named("clip", next, NEW_CLIPS));
        assert!(named("composite", 1, NEW_SHOTS));
        let track = document.next_track_id().unwrap().0;
        assert!(named("track", track, NEW_TRACKS) && named("mix", track, NEW_TRACKS));
        assert!(scope.tracks.contains(&format!("track:{track}")));
        assert!(
            scope
                .bus_sidechain_closure
                .contains(&format!("track:{track}"))
        );
        let editor = TaskPolicy {
            role: Role::Editor,
            scope,
        };
        let shown = ClipId(next);
        let start = document.tracks[0].clips[0].timeline_start;
        let length = &document.tracks[0].clips[0].source_range;
        let make = Operation::MakeComposite {
            composite: SHOT,
            name: "sky".into(),
            clips: vec![ClipId(1)],
        };
        let split = Operation::SplitClip {
            clip: ClipId(1),
            at: TimeCode((length.end.0 - length.start.0) / 2),
        };
        let again = Operation::AddCompositeClip {
            track: document.tracks[0].id,
            composite: SHOT,
            at: TimeCode(start.0 + 10_000),
            source: TimeCode::ZERO..TimeCode(5),
        };
        let edits = [make, split.inside(SHOT), again];
        editor.validate_batch(&document, &edits).unwrap();
        let mut after = document.clone();
        apply_batch(&mut after, &edits).unwrap();
        assert!(after.every_clip().any(|clip| clip.id == shown));

        // Effects made later are not named, so a clip that has one goes into a
        // shot whole and cannot be cut.
        let add = Operation::AddEffect {
            clip: ClipId(1),
            effect: effect("opacity", 1),
        };
        let refused = |policy: &TaskPolicy, document: &Document, edit: &Operation| {
            let result = policy.validate_batch(document, std::slice::from_ref(edit));
            assert!(
                result
                    .unwrap_err()
                    .contains("object outside scope: effect:")
            );
        };
        refused(&editor, &document, &add);
        let mut graded = document.clone();
        apply_batch(&mut graded, &[add]).unwrap();
        let editor = TaskPolicy {
            role: Role::Editor,
            scope: director_scope(&graded, base()).unwrap(),
        };
        editor.validate_batch(&graded, &edits[..1]).unwrap();
        refused(
            &editor,
            &graded,
            &Operation::SplitClip {
                clip: ClipId(1),
                at: TimeCode(start.0 + 1),
            },
        );

        // A scope that is nearly full gets what fits, whole tracks at a time.
        let (mut objects, mut tracks) = (BTreeSet::new(), BTreeSet::new());
        reserve_new_ids(&document, &mut objects, &mut tracks, NEW_SHOTS + 3);
        assert_eq!(objects.len(), NEW_SHOTS + 2);
        assert_eq!(tracks.len(), 1);
    }

    #[test]
    fn making_and_breaking_a_shot_needs_the_shot_and_every_clip_in_it() {
        let document = fixture();
        let make = Operation::MakeComposite {
            composite: SHOT,
            name: "sky".into(),
            clips: vec![ClipId(1)],
        };
        let mut allowed = policy(&document, Role::Editor);
        allowed.scope.objects.insert("composite:1".into());
        allowed.scope.fields.remove("composite.template_fields");
        // Ids Core gives out: the shot's track, and the clip that shows it.
        for track in 4..=8 {
            allowed.scope.objects.insert(format!("track:{track}"));
            allowed.scope.tracks.insert(format!("track:{track}"));
            allowed
                .scope
                .bus_sidechain_closure
                .insert(format!("track:{track}"));
        }
        allowed
            .validate_batch(&document, std::slice::from_ref(&make))
            .unwrap();
        for object in ["composite:1", "clip:1", "track:1"] {
            let mut narrowed = allowed.clone();
            assert!(narrowed.scope.objects.remove(object), "{object}");
            narrowed.scope.tracks.remove(object);
            assert!(
                narrowed
                    .validate_batch(&document, std::slice::from_ref(&make))
                    .is_err(),
                "missing {object}"
            );
        }

        let (document, allowed) = shot_fixture(Role::Editor);
        let shown = document.tracks[0].clips[0].id;
        let unmake = [Operation::BreakComposite { clips: vec![shown] }];
        allowed.validate_batch(&document, &unmake).unwrap();
        let mut narrowed = allowed.clone();
        narrowed.scope.objects.remove("composite:1");
        assert!(narrowed.validate_batch(&document, &unmake).is_err());
    }

    /// An edit inside a shot shows wherever the shot does, so a task allowed at
    /// one of those places is not allowed to change the others.
    #[test]
    fn an_edit_inside_a_shot_needs_every_clip_that_shows_it() {
        let (mut document, mut allowed) = shot_fixture(Role::Editor);
        let before: BTreeSet<_> = document.every_clip().map(|clip| clip.id).collect();
        apply_batch(
            &mut document,
            &[
                Operation::AddTrack {
                    track: Track {
                        id: TrackId(20),
                        kind: TrackKind::Video,
                        name: None,
                        sync_lock: true,
                        clips: vec![],
                    },
                },
                Operation::AddCompositeClip {
                    track: TrackId(20),
                    composite: SHOT,
                    at: TimeCode(900),
                    source: TimeCode(0)..TimeCode(30),
                },
            ],
        )
        .unwrap();
        let again = document
            .every_clip()
            .find(|clip| !before.contains(&clip.id))
            .unwrap()
            .id;
        let trim = [Operation::TrimClip {
            clip: ClipId(1),
            new_source: TimeCode(5)..TimeCode(60),
        }
        .inside(SHOT)];
        let clip = format!("clip:{again}");
        allowed.scope.objects.insert(clip.clone());
        allowed.scope.objects.insert("track:20".into());
        allowed.scope.tracks.insert("track:20".into());
        allowed.validate_batch(&document, &trim).unwrap();
        for missing in [clip.as_str(), "track:20"] {
            let mut narrowed = allowed.clone();
            assert!(narrowed.scope.objects.remove(missing), "{missing}");
            let refused = narrowed.validate_batch(&document, &trim).unwrap_err();
            assert!(refused.contains(missing), "{missing}: {refused}");
        }
        // The name of a shot is in no picture.
        let mut narrowed = allowed.clone();
        narrowed.scope.objects.remove(&clip);
        let rename = Operation::RenameComposite {
            composite: SHOT,
            name: "ground".into(),
        };
        narrowed.validate_batch(&document, &[rename]).unwrap();
        let configure = [Operation::SetTemplateFields {
            composite: SHOT,
            fields: TemplateFields::Selected(vec![]),
        }];
        narrowed.validate_batch(&document, &configure).unwrap();
        // One shot further in, the outermost clip still changes.
        let outer = CompositeId(2);
        let nest = Operation::MakeComposite {
            composite: outer,
            name: "outer".into(),
            clips: vec![again],
        };
        apply_batch(&mut document, &[nest]).unwrap();
        let refused = allowed.validate_batch(&document, &trim).unwrap_err();
        for timeline in document.timelines() {
            for track in timeline.tracks {
                let id = format!("track:{}", track.id);
                allowed.scope.objects.insert(id.clone());
                allowed.scope.tracks.insert(id);
            }
        }
        allowed.scope.objects.insert(format!("composite:{outer}"));
        let outermost = document
            .every_clip()
            .find(|clip| clip.content.composite() == Some(outer))
            .unwrap()
            .id;
        let outermost = format!("clip:{outermost}");
        allowed.scope.objects.remove(&outermost);
        assert!(
            allowed.validate_batch(&document, &trim).is_err(),
            "{refused}"
        );
        allowed.scope.objects.insert(outermost);
        allowed.validate_batch(&document, &trim).unwrap();
    }

    /// A track's name is not something an edit on that track changes.
    #[test]
    fn a_named_track_can_be_edited() {
        let mut document = fixture();
        document.tracks[1].name = Some("dialogue".into());
        let allowed = policy(&document, Role::Audio);
        allowed.validate_batch(&document, &[audio(2, -40)]).unwrap();
        let editor = policy(&document, Role::Editor);
        let split = Operation::SplitClip {
            clip: ClipId(2),
            at: TimeCode(20),
        };
        editor.validate_batch(&document, &[split]).unwrap();
    }

    /// A shot's sound leaves through the track playing it. When that track
    /// shares a bus, everything on the bus hears the edit.
    #[test]
    fn sound_changed_inside_a_shot_reaches_the_bus_that_plays_it() {
        let (mut document, mut allowed) = shot_fixture(Role::Audio);
        let edit = [audio(2, -40).inside(SHOT)];
        let playing = document
            .tracks
            .iter()
            .find(|track| {
                track.kind == TrackKind::Audio
                    && track
                        .clips
                        .iter()
                        .any(|clip| clip.content.composite() == Some(SHOT))
            })
            .unwrap()
            .id;
        allowed.scope.bus_sidechain_closure.remove("track:3");
        allowed.validate_batch(&document, &edit).unwrap();
        apply_batch(
            &mut document,
            &[Operation::UpsertAudioBus {
                bus: bus(1, &[playing.0, 3], &[]),
            }],
        )
        .unwrap();
        assert!(
            allowed.validate_batch(&document, &edit).is_err(),
            "track 3 shares the bus and is out of scope"
        );
        allowed.scope.bus_sidechain_closure.insert("track:3".into());
        allowed.validate_batch(&document, &edit).unwrap();
    }

    #[test]
    fn late_refusal_and_temporary_scope_escapes_leave_the_exact_document_unchanged() {
        let document = fixture();
        let original = document.clone();
        let policy = policy(&document, Role::Audio);
        assert!(
            policy
                .validate_batch(&document, &[audio(2, -80), audio(1, -80), audio(1, 0)])
                .is_err()
        );
        assert_eq!(document, original);
        let invalid_core_value = audio(2, -900);
        assert!(
            policy
                .validate_batch(&document, &[audio(2, -80), invalid_core_value])
                .is_err()
        );
        assert_eq!(document, original);
    }

    #[test]
    fn no_op_arguments_and_empty_selections_do_not_bypass_role_or_scope() {
        let document = fixture();
        let audio_policy = policy(&document, Role::Audio);
        assert!(audio_policy.validate_batch(&document, &[]).is_err());
        let video_no_op = Operation::SetClipAudio {
            clip: ClipId(1),
            gain_tenth_db: 0,
            fade_in_frames: TimeCode(0),
            fade_out_frames: TimeCode(0),
        };
        assert!(
            audio_policy
                .validate_batch(&document, &[video_no_op])
                .is_err()
        );
        let mut narrowed = audio_policy.clone();
        narrowed.scope.fields.remove("clip.audio_gain_curve");
        assert!(
            narrowed
                .validate_batch(
                    &document,
                    &[Operation::SetClipGainEnvelope {
                        clip: ClipId(2),
                        curve: None
                    }]
                )
                .is_err()
        );
        let editor = policy(&document, Role::Editor);
        assert!(
            editor
                .validate_batch(&document, &[Operation::UnlinkClips { clips: vec![] }])
                .is_err()
        );
        assert!(
            editor
                .validate_batch(
                    &document,
                    &[Operation::CopyClipAttributes {
                        from_clip: ClipId(1),
                        to_clip: ClipId(1),
                        names: Some(vec![]),
                        include_keyframes: false
                    }]
                )
                .is_err()
        );
        assert!(
            editor
                .validate_batch(
                    &document,
                    &[Operation::PatchedThreePointEdit {
                        asset: AssetId(1),
                        source_in: None,
                        source_out: None,
                        timeline_in: None,
                        timeline_out: None,
                        mode: kinewright_core::ThreePointMode::Overwrite,
                        video_track: None,
                        audio_track: None,
                    }]
                )
                .is_err()
        );
    }

    #[test]
    fn audio_rejects_timeline_global_colour_and_reviewer_rejects_all_mutations() {
        let document = fixture();
        let audio_policy = policy(&document, Role::Audio);
        for operation in [
            Operation::RippleDeleteClip { clip: ClipId(2) },
            Operation::SplitClip {
                clip: ClipId(2),
                at: TimeCode(20),
            },
            Operation::SetTrackSyncLock {
                track: TrackId(2),
                locked: true,
            },
            Operation::SetColorContext {
                color_context: document.color_context.clone(),
            },
            Operation::SetClipSpeed {
                clip: ClipId(2),
                speed_percent: 100,
            },
        ] {
            assert!(
                audio_policy
                    .validate_batch(&document, &[operation])
                    .is_err()
            );
        }
        assert!(
            policy(&document, Role::Reviewer)
                .validate_batch(&document, &[audio(2, 10)])
                .is_err()
        );
    }

    #[test]
    fn editor_ripple_checks_actual_collateral_tracks_and_markers() {
        let mut document = fixture();
        Operation::AddMarker {
            marker: kinewright_core::Marker {
                id: kinewright_core::MarkerId(1),
                position: TimeCode(120),
                label: "note".into(),
                color_token: 0,
            },
        }
        .apply(&mut document)
        .unwrap();
        let operation = Operation::RippleDeleteClip { clip: ClipId(2) };
        let allowed = policy(&document, Role::Editor);
        allowed
            .validate_batch(&document, std::slice::from_ref(&operation))
            .unwrap();
        let mut applied = document.clone();
        apply_batch(&mut applied, std::slice::from_ref(&operation)).unwrap();
        assert_eq!(
            applied.clip(ClipId(1)).unwrap().timeline_start,
            TimeCode(60)
        );
        assert_eq!(applied.markers[0].position, TimeCode(60));
        for excluded in ["track:1", "clip:3", "marker:1"] {
            let mut narrowed = allowed.clone();
            narrowed.scope.objects.remove(excluded);
            assert!(
                narrowed
                    .validate_batch(&document, std::slice::from_ref(&operation))
                    .is_err(),
                "collateral {excluded}"
            );
        }
        let mut narrowed = allowed;
        narrowed.scope.fields.remove("document.duration");
        assert!(narrowed.validate_batch(&document, &[operation]).is_err());
    }

    #[test]
    fn shared_bus_and_sidechain_closure_is_transitive_and_checks_old_routing() {
        let mut document = fixture();
        Operation::UpsertAudioBus {
            bus: bus(1, &[2], &[3]),
        }
        .apply(&mut document)
        .unwrap();
        let allowed = policy(&document, Role::Audio);
        allowed.validate_batch(&document, &[audio(2, -50)]).unwrap();
        for excluded in ["bus:1", "track:3"] {
            let mut narrowed = allowed.clone();
            narrowed.scope.bus_sidechain_closure.remove(excluded);
            assert!(
                narrowed
                    .validate_batch(&document, &[audio(2, -50)])
                    .is_err()
            );
        }
        let mut narrowed = allowed.clone();
        narrowed.scope.tracks.remove("track:3");
        assert!(
            narrowed
                .validate_batch(
                    &document,
                    &[Operation::UpsertAudioBus {
                        bus: bus(1, &[2], &[])
                    }]
                )
                .is_err()
        );
        Operation::UpsertAudioBus {
            bus: bus(2, &[3], &[1]),
        }
        .apply(&mut document)
        .unwrap();
        assert!(
            policy(&document, Role::Audio)
                .validate_batch(&document, &[audio(2, -50)])
                .is_err()
        );
    }

    #[test]
    fn solo_and_shared_master_cannot_change_video_audio_indirectly() {
        let mut document = fixture();
        let solo = Operation::SetTrackMix {
            track: TrackId(2),
            gain_tenth_db: 0,
            pan_percent: 0,
            mute: false,
            solo: true,
        };
        assert!(
            policy(&document, Role::Audio)
                .validate_batch(&document, &[solo])
                .is_err()
        );
        Operation::SetAudioMaster {
            master: kinewright_core::AudioMaster {
                gain_tenth_db: 0,
                gain_curve: None,
                effects: vec![effect("audio_compressor", 1)],
            },
        }
        .apply(&mut document)
        .unwrap();
        assert!(
            policy(&document, Role::Audio)
                .validate_batch(&document, &[audio(2, -80)])
                .is_err()
        );
    }

    #[test]
    fn effect_additions_and_existing_effect_mutations_use_real_registry_classes() {
        let mut document = fixture();
        let transform = Operation::AddEffect {
            clip: ClipId(1),
            effect: effect("transform", 1),
        };
        let primary = Operation::AddEffect {
            clip: ClipId(1),
            effect: effect("primary_correction", 2),
        };
        policy(&document, Role::Motion)
            .validate_batch(&document, std::slice::from_ref(&transform))
            .unwrap();
        assert!(
            policy(&document, Role::Colour)
                .validate_batch(&document, std::slice::from_ref(&transform))
                .is_err()
        );
        policy(&document, Role::Colour)
            .validate_batch(&document, std::slice::from_ref(&primary))
            .unwrap();
        assert!(
            policy(&document, Role::Motion)
                .validate_batch(&document, std::slice::from_ref(&primary))
                .is_err()
        );
        apply_batch(&mut document, &[transform, primary]).unwrap();
        for operation in [
            Operation::SetEffectParam {
                clip: ClipId(1),
                effect: EffectId(2),
                name: "exposure_milli_stops".into(),
                value: ParamValue::Integer(0),
            },
            Operation::SetEffectEnabled {
                clip: ClipId(1),
                effect: EffectId(2),
                enabled: true,
            },
            Operation::RemoveEffect {
                clip: ClipId(1),
                effect: EffectId(2),
            },
        ] {
            assert!(
                policy(&document, Role::Motion)
                    .validate_batch(&document, &[operation])
                    .is_err()
            );
        }
        assert!(
            policy(&document, Role::Colour)
                .validate_batch(
                    &document,
                    &[Operation::SetEffectEnabled {
                        clip: ClipId(1),
                        effect: EffectId(1),
                        enabled: true
                    }]
                )
                .is_err()
        );
        assert!(
            policy(&document, Role::Director)
                .validate_batch(
                    &document,
                    &[Operation::AddEffect {
                        clip: ClipId(1),
                        effect: effect("future_unclassified_effect", 3)
                    }]
                )
                .is_err()
        );
    }

    #[test]
    fn effect_copy_checks_requested_names_even_when_absent_or_no_op() {
        let mut document = fixture();
        Operation::AddEffect {
            clip: ClipId(1),
            effect: effect("transform", 1),
        }
        .apply(&mut document)
        .unwrap();
        let motion = policy(&document, Role::Motion);
        let copy = |names| Operation::CopyClipAttributes {
            from_clip: ClipId(1),
            to_clip: ClipId(1),
            names,
            include_keyframes: true,
        };
        motion
            .validate_batch(&document, &[copy(Some(vec!["transform".into()]))])
            .unwrap();
        assert!(
            motion
                .validate_batch(&document, &[copy(Some(vec!["primary_correction".into()]))])
                .is_err()
        );
        assert!(
            motion
                .validate_batch(&document, &[copy(Some(vec!["opacity".into()]))])
                .is_err()
        );
        assert!(
            policy(&document, Role::Colour)
                .validate_batch(&document, &[copy(None)])
                .is_err()
        );
    }

    #[test]
    fn a_grade_is_copied_off_a_shape_without_its_look() {
        copy_grade_without_look(
            &Operation::AddShapeClip {
                track: TrackId(1),
                timeline_start: TimeCode(1_000),
                duration: TimeCode(30),
                shape: kinewright_core::ShapeKind::Ellipse,
                effects: Vec::new(),
            },
            kinewright_core::SHAPE_EFFECT,
        );
    }

    #[test]
    fn a_grade_is_copied_off_particles_without_the_emitter() {
        copy_grade_without_look(
            &Operation::AddParticleClip {
                track: TrackId(1),
                timeline_start: TimeCode(1_000),
                duration: TimeCode(30),
                preset: kinewright_core::ParticlePreset::Dust,
                effects: Vec::new(),
            },
            kinewright_core::PARTICLE_EFFECT,
        );
    }

    fn copy_grade_without_look(add: &Operation, intrinsic: &str) {
        let mut document = fixture();
        let clip = document.next_clip_id().unwrap();
        add.apply(&mut document).unwrap();
        Operation::AddEffect {
            clip,
            effect: effect("primary_correction", 40),
        }
        .apply(&mut document)
        .unwrap();
        let copy = |names| Operation::CopyClipAttributes {
            from_clip: clip,
            to_clip: ClipId(1),
            names,
            include_keyframes: false,
        };
        let colour = policy(&document, Role::Colour);
        colour.validate_batch(&document, &[copy(None)]).unwrap();
        let mut after = document.clone();
        copy(None).apply(&mut after).unwrap();
        let names: Vec<_> = (after.clip(ClipId(1)).unwrap().effects.iter())
            .map(|effect| effect.name.as_str())
            .collect();
        assert_eq!(names, ["primary_correction"]);
        let look = Some(vec![intrinsic.to_owned()]);
        assert!(colour.validate_batch(&document, &[copy(look)]).is_err());
    }

    #[test]
    fn imports_relinks_and_file_backed_effects_need_authority_outside_this_api() {
        let document = fixture();
        for role in [
            Role::Director,
            Role::Editor,
            Role::Motion,
            Role::Audio,
            Role::Colour,
            Role::Reviewer,
        ] {
            let mut policy = policy(&document, role);
            policy
                .scope
                .consent_refs
                .push(policy.scope.base.checkpoint.clone());
            policy
                .scope
                .asset_roots
                .push(policy.scope.base.checkpoint.clone());
            assert!(
                policy
                    .validate_batch(
                        &document,
                        &[Operation::AddAsset {
                            asset: document.media_pool[0].clone()
                        }]
                    )
                    .is_err()
            );
            assert!(
                policy
                    .validate_batch(
                        &document,
                        &[Operation::RelinkAsset {
                            asset: AssetId(1),
                            candidate: kinewright_core::RelinkCandidate {
                                path: "/unadmitted/input.mp4".into(),
                                fingerprint: MediaSourceFingerprint::default(),
                                kind: MediaKind::AudioVideo,
                                fps: document.fps,
                                duration: TimeCode(600),
                                resolution: Some(document.resolution),
                            },
                            allow_unverified_source: true
                        }]
                    )
                    .is_err()
            );
        }
        let mut external = effect("cube_lut", 1);
        external.parameters.insert(
            "path".into(),
            ParamValue::Text("/unadmitted/look.cube".into()),
        );
        assert!(
            policy(&document, Role::Colour)
                .validate_batch(
                    &document,
                    &[Operation::AddEffect {
                        clip: ClipId(1),
                        effect: external
                    }]
                )
                .is_err()
        );
    }

    #[test]
    fn clip_shaping_can_exclude_untouched_clips_but_track_shaping_cannot() {
        let mut document = fixture();
        Operation::AddClip {
            track: TrackId(2),
            asset: AssetId(1),
            at: TimeCode(120),
            source: TimeCode(0)..TimeCode(60),
        }
        .apply(&mut document)
        .unwrap();
        let mut scoped = policy(&document, Role::Audio);
        scoped.scope.objects.remove("clip:4");
        scoped.validate_batch(&document, &[audio(2, -80)]).unwrap();
        assert!(
            scoped
                .validate_batch(
                    &document,
                    &[Operation::SetTrackMix {
                        track: TrackId(2),
                        gain_tenth_db: -80,
                        pan_percent: 0,
                        mute: false,
                        solo: false,
                    }]
                )
                .is_err()
        );
    }

    #[test]
    fn visual_only_effects_do_not_claim_unrelated_audio_routing() {
        let mut document = fixture();
        Operation::UpsertAudioBus {
            bus: bus(1, &[1, 2], &[]),
        }
        .apply(&mut document)
        .unwrap();
        let mut motion = policy(&document, Role::Motion);
        motion.scope.tracks.remove("track:2");
        motion.scope.objects.remove("clip:2");
        motion.scope.objects.remove("bus:1");
        motion.scope.bus_sidechain_closure.clear();
        motion
            .validate_batch(
                &document,
                &[Operation::AddEffect {
                    clip: ClipId(1),
                    effect: effect("transform", 1),
                }],
            )
            .unwrap();
    }

    #[test]
    fn identical_effect_copy_still_checks_target_identity_and_parameter_fields() {
        let mut document = fixture();
        Operation::AddClip {
            track: TrackId(1),
            asset: AssetId(1),
            at: TimeCode(240),
            source: TimeCode(0)..TimeCode(60),
        }
        .apply(&mut document)
        .unwrap();
        let mut transform = effect("transform", 1);
        transform
            .parameters
            .insert("x_percent".into(), ParamValue::Integer(0));
        Operation::AddEffect {
            clip: ClipId(1),
            effect: transform.clone(),
        }
        .apply(&mut document)
        .unwrap();
        transform.id = EffectId(2);
        Operation::AddEffect {
            clip: ClipId(4),
            effect: transform,
        }
        .apply(&mut document)
        .unwrap();
        let operation = Operation::CopyClipAttributes {
            from_clip: ClipId(1),
            to_clip: ClipId(4),
            names: None,
            include_keyframes: false,
        };
        let allowed = policy(&document, Role::Motion);
        allowed
            .validate_batch(&document, std::slice::from_ref(&operation))
            .unwrap();
        let mut actual = document.clone();
        apply_batch(&mut actual, std::slice::from_ref(&operation)).unwrap();
        assert_eq!(actual, document);
        let mut narrowed = allowed.clone();
        narrowed.scope.objects.remove("effect:4:2");
        assert!(
            narrowed
                .validate_batch(&document, std::slice::from_ref(&operation))
                .is_err()
        );
        let mut narrowed = allowed;
        narrowed.scope.fields.remove("effect.parameters.x_percent");
        assert!(narrowed.validate_batch(&document, &[operation]).is_err());
    }

    #[test]
    fn generated_identities_and_each_intermediate_batch_effect_need_scope() {
        let document = fixture();
        let operations = [
            Operation::SplitClip {
                clip: ClipId(2),
                at: TimeCode(20),
            },
            audio(4, -80),
        ];
        assert!(
            policy(&document, Role::Editor)
                .validate_batch(&document, &operations)
                .is_err()
        );
        let allowed = policy(&document, Role::Director);
        allowed.validate_batch(&document, &operations).unwrap();
        let mut applied = document.clone();
        apply_batch(&mut applied, &operations).unwrap();
        assert_eq!(applied.clip(ClipId(4)).unwrap().audio_gain_tenth_db, -80);
        let mut narrowed = allowed;
        narrowed.scope.objects.remove("clip:4");
        assert!(narrowed.validate_batch(&document, &operations).is_err());
        assert!(document.clip(ClipId(4)).is_none());
    }

    #[test]
    fn director_has_no_implicit_scope_and_unknown_domains_are_refused() {
        let document = fixture();
        let mut director = policy(&document, Role::Director);
        director.scope.objects.remove("clip:2");
        assert!(
            director
                .validate_batch(&document, &[audio(2, -50)])
                .is_err()
        );
        for invalid in ["operation", "object", "field", "track", "closure"] {
            let mut scoped = policy(&document, Role::Editor);
            match invalid {
                "operation" => {
                    scoped.scope.operations.insert("future_operation".into());
                }
                "object" => {
                    scoped.scope.objects.insert("*".into());
                }
                "field" => {
                    scoped.scope.fields.insert("clip.future_field".into());
                }
                "track" => {
                    scoped.scope.tracks.insert("track:02".into());
                }
                "closure" => {
                    scoped
                        .scope
                        .bus_sidechain_closure
                        .insert("external:1".into());
                }
                _ => unreachable!(),
            }
            assert!(
                scoped.validate_batch(&document, &[audio(2, -50)]).is_err(),
                "unknown {invalid}"
            );
        }
    }
    #[test]
    #[allow(
        clippy::too_many_lines,
        reason = "one animated split/delete and direct-effect authority oracle"
    )]
    fn editor_structural_edits_preserve_effects_without_direct_effect_authority() {
        let mut document = fixture();
        let mut transform = effect("transform", 1);
        transform
            .parameters
            .insert("x_percent".into(), ParamValue::Integer(0));
        transform.keyframes.insert(
            "x_percent".into(),
            kinewright_core::AutomationCurve {
                motion: None,
                keyframes: vec![
                    kinewright_core::Keyframe {
                        at: TimeCode(0),
                        value: 0,
                        interpolation: kinewright_core::KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                    kinewright_core::Keyframe {
                        at: TimeCode(59),
                        value: 20,
                        interpolation: kinewright_core::KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                ],
            },
        );
        apply_batch(
            &mut document,
            &[
                Operation::AddEffect {
                    clip: ClipId(1),
                    effect: transform,
                },
                Operation::AddEffect {
                    clip: ClipId(1),
                    effect: effect("primary_correction", 2),
                },
            ],
        )
        .unwrap();
        let scoped = policy(&document, Role::Editor);
        let split = Operation::SplitClip {
            clip: ClipId(1),
            at: TimeCode(140),
        };
        scoped
            .validate_batch(&document, std::slice::from_ref(&split))
            .unwrap();
        let mut after = document.clone();
        apply_batch(&mut after, std::slice::from_ref(&split)).unwrap();
        assert_eq!(after.clip(ClipId(4)).unwrap().effects.len(), 2);
        scoped
            .validate_batch(&document, &[Operation::DeleteClip { clip: ClipId(1) }])
            .unwrap();
        assert!(
            scoped
                .validate_batch(
                    &document,
                    &[Operation::SetEffectParam {
                        clip: ClipId(1),
                        effect: EffectId(1),
                        name: "x_percent".into(),
                        value: ParamValue::Integer(5)
                    }]
                )
                .is_err()
        );
        assert!(
            scoped
                .validate_batch(
                    &document,
                    &[Operation::RemoveEffect {
                        clip: ClipId(1),
                        effect: EffectId(1)
                    }]
                )
                .is_err()
        );
        let mut narrow = scoped.clone();
        narrow.scope.objects.remove("effect:4:1");
        assert!(
            narrow
                .validate_batch(&document, std::slice::from_ref(&split))
                .is_err()
        );
        let mut narrow = scoped;
        narrow.scope.fields.remove("effect.parameters.x_percent");
        assert!(narrow.validate_batch(&document, &[split]).is_err());
    }

    /// A matte starts or stops its track being drawn, so the clip, the track
    /// taken up and the one given up all have to be in scope.
    #[test]
    fn a_track_matte_needs_the_clip_and_both_tracks() {
        use kinewright_core::{MatteChannel, TrackMatte};

        let mut document = fixture();
        for id in [4, 5] {
            let track = Track {
                id: TrackId(id),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![],
            };
            Operation::AddTrack { track }.apply(&mut document).unwrap();
        }
        let set = |track: u64| Operation::SetClipTrackMatte {
            clip: ClipId(1),
            matte: Some(TrackMatte {
                track: TrackId(track),
                channel: MatteChannel::Alpha,
                invert: false,
            }),
        };
        set(4).apply(&mut document).unwrap();
        let mut allowed = policy(&document, Role::Motion);
        (allowed.scope.tracks).extend(["track:4", "track:5"].map(str::to_owned));
        let clear = Operation::SetClipTrackMatte {
            clip: ClipId(1),
            matte: None,
        };
        for edit in [set(5), clear] {
            let edit = std::slice::from_ref(&edit);
            allowed.validate_batch(&document, edit).unwrap();
            let mut without = allowed.clone();
            without.scope.tracks.remove("track:4");
            assert!(without.validate_batch(&document, edit).is_err());
            let mut without = allowed.clone();
            without.scope.objects.remove("clip:1");
            assert!(without.validate_batch(&document, edit).is_err());
            let mut without = allowed.clone();
            without.scope.fields.remove("clip.track_matte");
            assert!(without.validate_batch(&document, edit).is_err());
            let editor = policy(&document, Role::Editor);
            assert!(editor.validate_batch(&document, edit).is_err());
        }
        allowed.scope.tracks.remove("track:5");
        assert!(allowed.validate_batch(&document, &[set(5)]).is_err());
    }

    /// Following a clip needs both in scope. Letting go of it needs only the one
    /// that followed.
    #[test]
    fn a_parent_needs_both_clips_and_clearing_it_only_the_child() {
        let mut document = fixture();
        let parent = document.next_clip_id().unwrap();
        let track = Track {
            id: TrackId(4),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![],
        };
        let solid = Operation::AddSolidClip {
            track: TrackId(4),
            timeline_start: TimeCode(0),
            duration: TimeCode(10),
            color: kinewright_core::SolidColor { r: 9, g: 9, b: 9 },
        };
        apply_batch(&mut document, &[Operation::AddTrack { track }, solid]).unwrap();
        let link = |parent| Operation::SetClipParent {
            clip: ClipId(1),
            parent,
            keep_at: None,
            offset: None,
        };
        let (follow, clear) = ([link(Some(parent))], [link(None)]);
        let name = format!("clip:{parent}");
        let mut allowed = policy(&document, Role::Motion);
        allowed.scope.tracks.insert("track:4".to_owned());
        allowed.scope.objects.insert(name.clone());
        allowed.validate_batch(&document, &follow).unwrap();
        for scope in [&name, "clip:1"] {
            let mut without = allowed.clone();
            without.scope.objects.remove(scope);
            assert!(without.validate_batch(&document, &follow).is_err());
        }
        let mut without = allowed.clone();
        without.scope.fields.remove("clip.parent");
        assert!(without.validate_batch(&document, &follow).is_err());

        link(Some(parent)).apply(&mut document).unwrap();
        allowed.scope.objects.remove(&name);
        allowed.validate_batch(&document, &clear).unwrap();
        allowed.scope.objects.remove("clip:1");
        assert!(allowed.validate_batch(&document, &clear).is_err());
    }
}
