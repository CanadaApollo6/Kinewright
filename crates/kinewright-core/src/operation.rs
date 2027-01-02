mod edges;
pub(crate) use edges::TitleEnds;
pub(crate) mod overwrite;
pub use overwrite::ClipMove;
pub(crate) mod paste;
mod remap;
mod sample;
mod span_targets;
pub use paste::PastedClip;
use std::collections::{BTreeMap, HashMap, HashSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::composite::{
    Timeline, add_composite, add_composite_clip, break_composite, make_composite, remove_composite,
    rename_composite, set_template_fields, validate_composites,
};
use crate::{
    AUDIO_BUS_GAIN_MAX, AUDIO_BUS_GAIN_MIN, AUDIO_MASTER_GAIN_MAX, AUDIO_MASTER_GAIN_MIN, AssetId,
    AudioBus, AudioBusId, AudioChain, AudioMaster, AutomationCurve, BinId, BlendMode,
    COLOR_CONFIDENCE_MAX_BASIS_POINTS, CaptionPreset, Clip, ClipContent, ClipId, ClipTimeMap,
    ColorContext, ColorDescription, ColorProvenance, CompositeId, Document, Effect, EffectId,
    FrameRounding, FreezeFrame, IncidentCode, IncidentSubject, Keyframe, KeyframeInterpolation,
    LinkId, LutAsset, LutAssetId, MARKER_COLOR_TOKEN_COUNT, Marker, MarkerId, MediaAsset, MediaBin,
    MediaSourceFingerprint, ModelAsset, ModelAssetId, ModelCamera, ModelClip, ModelScreen, PanLaw,
    ParamValue, RelinkCandidate, SolidColor, StringOut, StringOutId, SyncGroup, SyncGroupId,
    TRACK_AUTOMATION_PARAMETERS, TRACK_MIX_GAIN_MAX, TRACK_MIX_GAIN_MIN, TRACK_MIX_PAN_MAX,
    TRACK_MIX_PAN_MIN, ThreePointMode, TimeCode, TimeMappingError, Title, TitleAlignment,
    TitleAnimation, TitleParameterKind, TitlePosition, Track, TrackId, TrackKind, TrackMix,
    Transition, is_audio_effect, map_frames_with_rounding, map_source_range_to_project,
    title_parameter_descriptor,
};

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub enum Operation {
    /// Save or remove a named reusable subject path on the current timeline.
    SetMotionTrack {
        name: String,
        track: Option<Box<crate::MotionTrack>>,
    },
    AddAsset {
        asset: MediaAsset,
    },
    /// Relink one asset to a probed, content-identified path without changing
    /// the asset's stable id, name, colour metadata, or any timeline reference.
    /// The media layer owns filesystem access; Core validates only the supplied
    /// candidate data and the persisted source contract.
    RelinkAsset {
        asset: AssetId,
        candidate: RelinkCandidate,
        /// Assets without a source fingerprint require an explicit user
        /// decision when re-linking because matching
        /// technical metadata does not prove byte identity.
        allow_unverified_source: bool,
    },
    /// Replace one asset's interpreted source colour metadata with an explicit
    /// user override. Probe/container metadata enters through `AddAsset`, not
    /// through this mutation path.
    SetAssetColorDescription {
        asset: AssetId,
        color_description: ColorDescription,
    },
    /// Replace the project working, monitoring, and delivery colour context.
    /// This is an ordinary atomic project edit so explicit resets remain
    /// journaled, revision-gated, and undoable rather than being hidden load
    /// side effects.
    SetColorContext {
        color_context: ColorContext,
    },
    UpsertBin {
        bin: MediaBin,
    },
    RemoveBin {
        bin: BinId,
    },
    /// Move an asset to one bin, or back to the unfiled media-pool root.
    SetAssetBin {
        asset: AssetId,
        bin: Option<BinId>,
    },
    UpsertStringOut {
        string_out: StringOut,
    },
    RemoveStringOut {
        string_out: StringOutId,
    },
    UpsertSyncGroup {
        sync_group: SyncGroup,
    },
    RemoveSyncGroup {
        sync_group: SyncGroupId,
    },
    UpsertAudioBus {
        bus: AudioBus,
    },
    RemoveAudioBus {
        bus: AudioBusId,
    },
    /// Replace the whole master chain (AU2 §5.2). Idempotent full set; a
    /// neutral master is stored as the default and disappears from the wire.
    SetAudioMaster {
        master: AudioMaster,
    },
    /// Set the document-level pan law (AU2 §5.3). Idempotent full set;
    /// `PanLaw::Balance` disappears from the wire.
    SetPanLaw {
        law: PanLaw,
    },
    AddTrack {
        track: Track,
    },
    SwapTracks {
        track: TrackId,
        other: TrackId,
    },
    RemoveTrack {
        track: TrackId,
    },
    /// Enable or disable cross-track ripple participation for one track.
    SetTrackSyncLock {
        track: TrackId,
        locked: bool,
    },
    /// Replace the whole mix state of one track (AU1 §2.3). Idempotent full set.
    SetTrackMix {
        track: TrackId,
        /// Integer tenths of a decibel in -600..=120.
        gain_tenth_db: i32,
        /// Integer percent in -100..=100; -100 is hard left, 100 hard right. The document-level law `SetPanLaw` turns it into gains (AU2 §5.3).
        pan_percent: i32,
        mute: bool,
        solo: bool,
    },
    /// AU4 §2.5: replace or clear one track's gain or pan automation, in
    /// project frames. `null` clears it; the field is required, so an omitted
    /// `curve` is an error and never a silent clear.
    SetTrackAutomation {
        track: TrackId,
        /// `gain_tenth_db` or `pan_percent`, spelled exactly as the `TrackMix`
        /// field the curve parks on.
        #[schemars(extend("enum" = ["gain_tenth_db", "pan_percent"]))]
        parameter: String,
        /// The whole curve for this owner. `null` clears it. The field is
        /// required: an omitted `curve` is an error, never a silent clear.
        #[serde(deserialize_with = "deserialize_required_curve")]
        #[schemars(required, with = "RequiredNullableCurve")]
        curve: Option<AutomationCurve>,
    },
    AddSampleAudio {
        track: TrackId,
        asset: AssetId,
        at: u64,
        source: std::ops::Range<u64>,
        decoded_frames: u64,
    },
    EditSampleAudio {
        clip: ClipId,
        edit: crate::AudioEdit,
    },
    AddClip {
        track: TrackId,
        asset: AssetId,
        at: TimeCode,
        source: std::ops::Range<TimeCode>,
    },
    AddTitle {
        track: TrackId,
        at: TimeCode,
        duration: TimeCode,
        title: Title,
    },
    SplitClip {
        clip: ClipId,
        /// Split position in project frames.
        at: TimeCode,
    },
    TrimClip {
        clip: ClipId,
        new_source: std::ops::Range<TimeCode>,
    },
    MoveClip {
        clip: ClipId,
        to_track: TrackId,
        to: TimeCode,
    },
    /// Drop a selection onto the timeline, replacing only the covered ranges.
    OverwriteMove {
        moves: Vec<ClipMove>,
    },
    /// Perform a source-monitor edit from exactly three marked boundaries.
    /// The missing fourth boundary is derived using exact frame-rate mapping.
    ThreePointEdit {
        track: TrackId,
        asset: AssetId,
        source_in: Option<TimeCode>,
        source_out: Option<TimeCode>,
        timeline_in: Option<TimeCode>,
        timeline_out: Option<TimeCode>,
        mode: ThreePointMode,
    },
    /// Perform one source-monitor edit with explicit video and/or audio
    /// source-patch destinations. The missing fourth three-point boundary is
    /// derived once and the resulting source/timeline span is applied to every
    /// selected route. Unlike [`ThreePointEdit`], this operation can create a
    /// linked A/V pair while preserving one atomic insert ripple.
    PatchedThreePointEdit {
        asset: AssetId,
        source_in: Option<TimeCode>,
        source_out: Option<TimeCode>,
        timeline_in: Option<TimeCode>,
        timeline_out: Option<TimeCode>,
        mode: ThreePointMode,
        /// Explicit destination for the asset's video component, when routed.
        video_track: Option<TrackId>,
        /// Explicit destination for the asset's audio component, when routed.
        audio_track: Option<TrackId>,
    },
    /// Change the media under a fixed timeline slot while preserving duration.
    SlipClip {
        clip: ClipId,
        new_source_in: TimeCode,
    },
    /// Move the shared boundary between two butt-joined media clips.
    RollEdit {
        left_clip: ClipId,
        right_clip: ClipId,
        to: TimeCode,
    },
    /// Move a media clip between two butt-joined neighbors while preserving
    /// the sequence's outer boundaries.
    SlideClip {
        clip: ClipId,
        to: TimeCode,
    },
    /// Replace a media clip's source while preserving its exact timeline slot.
    ReplaceClip {
        clip: ClipId,
        asset: AssetId,
        source: std::ops::Range<TimeCode>,
    },
    /// Replace and retime source media to fill a clip's exact timeline slot.
    FitToFill {
        clip: ClipId,
        asset: AssetId,
        source: std::ops::Range<TimeCode>,
    },
    DeleteClip {
        clip: ClipId,
    },
    /// Delete one clip and close its duration on that clip's track and every
    /// other sync-locked track.
    ///
    /// The ripple point is the deleted clip's pre-edit end. On participating
    /// tracks, only clips whose start is at or after that point shift left.
    /// A clip that starts before the point is not shifted or trimmed, even
    /// when it straddles the point. Normal validation atomically rejects any
    /// overlap caused by shifting a later clip beside that unchanged clip.
    /// Project markers at or after the ripple point shift left regardless of
    /// track sync locks. A shifted marker is clamped to frame zero.
    RippleDeleteClip {
        clip: ClipId,
    },
    /// Insert empty time by shifting clips that start at or after `at` on the
    /// target track and every other sync-locked track. Clips that start before
    /// `at` remain unchanged. Project markers at or after `at` shift right
    /// regardless of track sync locks.
    RippleInsertGap {
        track: TrackId,
        at: TimeCode,
        duration: TimeCode,
    },
    /// Assign one fresh link id to the listed clips.
    ///
    /// Link-follow enforcement intentionally does not live in core apply:
    /// core operations stay independently pure, while the UI and agent build
    /// one `DoBatch` containing the corresponding edits for every member.
    LinkClips {
        clips: Vec<ClipId>,
    },
    /// Clear the link id on each listed clip. This is per-clip data mutation;
    /// remaining members of a group are not rewritten implicitly.
    UnlinkClips {
        clips: Vec<ClipId>,
    },
    AddMarker {
        marker: Marker,
    },
    RemoveMarker {
        marker: MarkerId,
    },
    MoveMarker {
        marker: MarkerId,
        to: TimeCode,
    },
    AddEffect {
        clip: ClipId,
        effect: Effect,
    },
    /// Insert one effect at an explicit position in `clip.effects` (CC4 §2.7).
    ///
    /// The positional sibling of [`Operation::AddEffect`], which appends. A
    /// stage-ordered colour stack must be able to place a `technical_lut`
    /// before an existing correction node without deleting it, so the index is
    /// part of the operation rather than a follow-up reorder. Validation is
    /// identical to `AddEffect`'s plus a bounds check: `index` may equal the
    /// current length, which appends.
    InsertEffect {
        clip: ClipId,
        index: usize,
        effect: Effect,
    },
    RemoveEffect {
        clip: ClipId,
        effect: EffectId,
    },
    SetEffectParam {
        clip: ClipId,
        effect: EffectId,
        name: String,
        value: ParamValue,
    },
    /// Replace one effect parameter's complete clip-local automation curve.
    SetEffectKeyframes {
        clip: ClipId,
        effect: EffectId,
        name: String,
        curve: AutomationCurve,
    },
    ClearEffectKeyframes {
        clip: ClipId,
        effect: EffectId,
        name: String,
    },
    /// MO1 R15: insert one key into an effect parameter's clip-local automation
    /// curve, or replace the key already at `key.at`, keeping curve order.
    /// `name` routes to the registered parameter or, for `"enabled"`, to the
    /// effect's `enabled_curve` sibling. Naturally idempotent.
    UpsertEffectKeyframe {
        clip: ClipId,
        effect: EffectId,
        name: String,
        key: Keyframe,
    },
    /// MO1 R16: remove the key at `at` from an effect parameter's clip-local
    /// automation curve (`"enabled"` routes to the sibling, as R15). A missing
    /// key is success with no change; removing the last key writes its value
    /// into the static parameter, then clears the curve.
    RemoveEffectKeyframe {
        clip: ClipId,
        effect: EffectId,
        name: String,
        at: TimeCode,
    },
    /// MO1 R17: write one effect's static `enabled` flag. A linked pair is
    /// enabled/disabled via an atomic batch of two clip toggles — core stays
    /// per-clip, so this operation never follows links itself.
    SetEffectEnabled {
        clip: ClipId,
        effect: EffectId,
        enabled: bool,
    },
    /// MO1 R17: write one clip's static `enabled` flag, per-clip like its
    /// effect twin (linked pairs toggle via a two-operation batch).
    SetClipEnabled {
        clip: ClipId,
        enabled: bool,
    },
    /// MO1 R18: replace or clear one clip's enable curve, in clip-local
    /// frames. `null` clears it; the field is required, so an omitted `curve`
    /// is an error and never a silent clear.
    SetClipEnabledCurve {
        clip: ClipId,
        /// Values 0..1 under any interpolation, ordered-only with negatives
        /// legal and no outside check (keep-outside, R5/R13). `null` clears
        /// it. The field is required: an omitted `curve` is an error, never
        /// a silent clear.
        #[serde(deserialize_with = "deserialize_required_curve")]
        #[schemars(required, with = "RequiredNullableCurve")]
        curve: Option<AutomationCurve>,
    },
    /// MO1 R19: copy whole effects from one clip to another. `names: None`
    /// copies every effect, `Some` copies the named subset, matched by
    /// (name, occurrence). Each copied effect replaces its target wholesale
    /// in place keeping the target id; names absent on the target are
    /// appended in source order with fresh ids. One revision gate, one undo.
    CopyClipAttributes {
        from_clip: ClipId,
        to_clip: ClipId,
        /// `None` copies every effect; `Some` copies the named subset. A
        /// name unknown to the registry fails; a name absent on the source
        /// is skipped.
        names: Option<Vec<String>>,
        /// Copy keyframe curves too; otherwise the target keeps its own
        /// curves and appended effects start static.
        include_keyframes: bool,
    },
    /// Replace one legacy `look_lut` / `cube_lut` at its exact vector position
    /// with an equivalent managed `creative_look` node (CC4 §9).
    ///
    /// The only path from legacy to managed, and deliberately explicit: the
    /// converted node is *not* bit-identical to the legacy stage, because the
    /// legacy path clamped to `[0, 1]` in display space, mixed intensity in
    /// the encoded domain, and decoded with the non-invertible `decode_bt709`.
    /// The caller resolves a preset token or an external `.cube` path to a
    /// registered asset beforehand, so the visible batch is
    /// `[AddLutAsset, ConvertLegacyLook]`.
    ConvertLegacyLook {
        clip: ClipId,
        effect: EffectId,
        /// The already-registered asset the managed node binds to.
        lut_asset: LutAssetId,
        /// Look strength in basis points, `0..=10000`. A legacy
        /// `intensity_percent` converts as `percent * 100`.
        mix_basis_points: i64,
    },
    /// Register one project-owned LUT asset record (CC4 §2.7).
    ///
    /// Metadata only: no LUT sample byte ever enters the document, the
    /// journal, a branch, or a recovery record. The media layer parses,
    /// hashes, and stores the file first and passes the verified record here.
    AddLutAsset {
        asset: LutAsset,
    },
    /// Remove one project-owned LUT asset record (CC4 §2.7).
    ///
    /// Rejected while any effect on any clip references it — including a
    /// bypassed node and a `Hold` keyframe value. It never cascades, and it
    /// never deletes the content-addressed store file.
    RemoveLutAsset {
        lut_asset: LutAssetId,
    },
    SetTitleParam {
        clip: ClipId,
        name: String,
        value: ParamValue,
    },
    /// Replace or clear the keys that reveal a title's words, in clip-local
    /// frames.
    SetTitleRevealCurve {
        clip: ClipId,
        /// Values are word counts, 0..=256. Keys may lie outside the clip.
        /// `null` clears the curve. The field is required: an omitted `curve`
        /// is an error, never a silent clear.
        #[serde(deserialize_with = "deserialize_required_curve")]
        #[schemars(required, with = "RequiredNullableCurve")]
        curve: Option<AutomationCurve>,
    },
    /// Replace how a title's text arrives or leaves letter by letter, or the
    /// keys of its letter spacing.
    SetTitleAnimation {
        clip: ClipId,
        animation: TitleAnimation,
    },
    /// Replace all constant audio shaping values for one media clip.
    SetClipAudio {
        clip: ClipId,
        /// Integer tenths of a decibel, in the inclusive range -600..=120.
        gain_tenth_db: i32,
        /// Fade-in length in project frames.
        fade_in_frames: TimeCode,
        /// Fade-out length in project frames, anchored to the clip end.
        fade_out_frames: TimeCode,
    },
    /// AU4 §2.5: replace or clear one clip's gain envelope, in clip-local
    /// frames. `null` clears it; the field is required, so an omitted `curve`
    /// is an error and never a silent clear.
    SetClipGainEnvelope {
        clip: ClipId,
        /// The whole curve for this owner. `null` clears it. The field is
        /// required: an omitted `curve` is an error, never a silent clear.
        #[serde(deserialize_with = "deserialize_required_curve")]
        #[schemars(required, with = "RequiredNullableCurve")]
        curve: Option<AutomationCurve>,
    },
    AddTransition {
        clip: ClipId,
        transition: Transition,
    },
    RemoveTransition {
        clip: ClipId,
    },
    SetMarkerParam {
        marker: MarkerId,
        name: String,
        value: ParamValue,
    },
    AddFreezeFrame {
        track: TrackId,
        at: TimeCode,
        duration: TimeCode,
        asset: AssetId,
        source_frame: TimeCode,
    },
    /// Set a media clip's constant playback speed as an integer percentage.
    SetClipSpeed {
        clip: ClipId,
        /// Inclusive range 10..=1000; 100 is real time. Changing speed changes
        /// the clip's project duration; the operation fails if the new
        /// duration would overlap a later clip. Audio is muted at any speed
        /// other than 100.
        speed_percent: u32,
    },
    /// MO2 R8: set how a clip's visual layer blends onto the composite
    /// below (inert on audio-only clips).
    SetClipBlendMode {
        clip: ClipId,
        blend_mode: BlendMode,
    },
    /// MO2 R2/R8: place an adjustment layer — no asset, no audio — over a
    /// project-frame span of a video track; `effects` is its look.
    AddAdjustmentClip {
        track: TrackId,
        timeline_start: TimeCode,
        duration: TimeCode,
        effects: Vec<Effect>,
    },
    /// MO2 R3/R8: place an opaque solid-colour clip over a project-frame span
    /// of a video track.
    AddSolidClip {
        track: TrackId,
        timeline_start: TimeCode,
        duration: TimeCode,
        color: SolidColor,
    },
    /// MO2 R3/R8: recolour an existing solid clip.
    SetSolidColor {
        clip: ClipId,
        color: SolidColor,
    },
    /// Add an empty composite shot with this timeline's frame rate and size.
    /// Add tracks and clips to it through `InComposite`, and show it with
    /// `AddCompositeClip`.
    AddComposite {
        /// An unused id, 1 or higher.
        composite: CompositeId,
        name: String,
    },
    RenameComposite {
        composite: CompositeId,
        name: String,
    },
    /// Choose and name the title texts and solid colours that can be changed
    /// when a composite shot is copied as a template. This replaces the whole
    /// choice, in the order given, and changes no layer.
    SetTemplateFields {
        composite: CompositeId,
        /// `"all"` offers every title and solid. `{"selected": []}` offers none.
        fields: crate::TemplateFields,
    },
    /// Remove a composite shot. Refused while any clip shows it.
    RemoveComposite {
        composite: CompositeId,
    },
    /// Show a composite shot on a video track, or play its sound on an audio
    /// track. The same shot can be placed any number of times; an edit inside
    /// it shows everywhere it is used.
    AddCompositeClip {
        track: TrackId,
        composite: CompositeId,
        at: TimeCode,
        /// The part of the shot to show, in the shot's own frames. It may run
        /// past the shot's contents, where nothing is shown.
        source: std::ops::Range<TimeCode>,
    },
    /// Move clips into a new composite shot and show the shot in their place.
    /// The clips keep their ids, timing, effects and order. Linked picture and
    /// sound move together only when both are listed.
    MakeComposite {
        /// An unused id, 1 or higher.
        composite: CompositeId,
        name: String,
        clips: Vec<ClipId>,
    },
    /// Replace a clip showing a composite shot with copies of its contents.
    /// List its picture and sound clips together. The shot itself stays in the
    /// project. Refused while the clip has effects, fades or speed changes.
    BreakComposite {
        clips: Vec<ClipId>,
    },
    /// Apply one operation inside a composite shot. Positions are in the
    /// shot's own frames, and clip and track ids are the shot's.
    InComposite {
        composite: CompositeId,
        /// Excludes `InComposite` and `SetBlenderScene`.
        operation: Box<Operation>,
    },
    /// Shape a clip's picture by what another video track of its timeline
    /// shows, or clear that with `null`. The matte track is not drawn on its
    /// own while the clip is on screen.
    SetClipTrackMatte {
        clip: ClipId,
        #[serde(deserialize_with = "deserialize_required_matte")]
        #[schemars(required, with = "RequiredNullableMatte")]
        matte: Option<crate::TrackMatte>,
    },
    /// Put whole clips on tracks in one edit. Each has its new id, place and
    /// link already chosen. `overwrite` replaces what they land on. `insert`
    /// first opens one gap, from the first clip's start to the last one's end.
    PasteClips {
        mode: ThreePointMode,
        clips: Vec<PastedClip>,
        /// Clips of this timeline to take off it first, which makes it a move.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        remove: Vec<ClipId>,
    },
    /// Set the picture size and frame rate of the whole project, also when it
    /// is applied inside a shot. Matching shots follow the new format, except
    /// that shots used only on model screens keep their picture size.
    SetProjectFormat {
        /// Width and height, each even and from 16 to 8192.
        resolution: (u32, u32),
        /// The rate can change only while nothing in the project counts frames.
        fps: crate::Rational,
        /// Crop footage about its middle, and fit stills again, so that they
        /// keep their shape. Otherwise they are stretched over the new frame.
        #[serde(default)]
        keep_shapes: bool,
    },
    /// Make a clip slow down, hold, run backwards or speed up along a curve.
    /// The clip keeps its start and is silent. Set a constant speed to remove
    /// the curve.
    SetClipTimeRemap {
        clip: ClipId,
        remap: crate::TimeRemap,
    },
    /// Trim a clip that has a speed curve. `start` and `end` are frames of its
    /// timeline counted from the clip's present start. A negative `start` shows
    /// more before it. What plays at each remaining frame does not change.
    TrimRemappedClip {
        clip: ClipId,
        start: TimeCode,
        end: TimeCode,
    },
    /// Make a clip move, turn and scale with another clip of its timeline, or
    /// clear that with `null`. Its own values and keys stay as they are.
    SetClipParent {
        clip: ClipId,
        #[serde(deserialize_with = "deserialize_required")]
        #[schemars(required, with = "RequiredNullable<ClipId>")]
        parent: Option<ClipId>,
        /// The timeline frame at which the clip stays where it is on screen.
        /// `null` drops the offset that kept it there, so it may jump.
        #[serde(deserialize_with = "deserialize_required")]
        #[schemars(required, with = "RequiredNullable<TimeCode>")]
        keep_at: Option<TimeCode>,
        /// The offset of another clip's link, to repeat it. Not with `keep_at`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offset: Option<crate::ParentOffset>,
    },
    /// Place a drawn shape over a project-frame span of a video track. Its
    /// size, colours, outline and corner radius are its `shape` effect: put one
    /// in `effects`, or a plain one is added. Change and key them there.
    AddShapeClip {
        track: TrackId,
        timeline_start: TimeCode,
        duration: TimeCode,
        shape: crate::ShapeKind,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        effects: Vec<Effect>,
    },
    /// Turn a shape clip into another shape, or give a line other ends. Its
    /// `shape` effect stays.
    SetShapeKind {
        clip: ClipId,
        shape: crate::ShapeKind,
    },
    /// Set a scene from the main timeline. Use `null` for a new id or the
    /// stored SHA-256 to replace an existing scene.
    SetBlenderScene {
        scene: crate::BlenderScene,
        #[serde(deserialize_with = "deserialize_required")]
        #[schemars(required, with = "RequiredNullable<String>")]
        previous_sha256: Option<String>,
    },
    AddModelAsset {
        asset: ModelAsset,
    },
    UpdateModelAsset {
        asset: ModelAsset,
    },
    RemoveModelAsset {
        model_asset: ModelAssetId,
    },
    AddModelClip {
        model_asset: ModelAssetId,
        track: TrackId,
        timeline_start: TimeCode,
        duration: TimeCode,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        effects: Vec<Effect>,
    },
    /// Show a shot on one model surface, or restore its material with `null`.
    SetModelScreen {
        clip: ClipId,
        #[serde(deserialize_with = "deserialize_required")]
        #[schemars(required, with = "RequiredNullable<ModelScreen>")]
        screen: Option<ModelScreen>,
    },
    /// Select a matched or file camera, or restore the fitted view with `null`.
    SetModelCamera {
        clip: ClipId,
        #[serde(deserialize_with = "deserialize_required")]
        #[schemars(required, with = "RequiredNullable<ModelCamera>")]
        camera: Option<ModelCamera>,
    },
    /// Place particles on a video track. The preset supplies missing
    /// controls of the `particles` effect. Change and key them there.
    AddParticleClip {
        track: TrackId,
        timeline_start: TimeCode,
        duration: TimeCode,
        preset: crate::ParticlePreset,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        effects: Vec<Effect>,
    },
}

/// AU4 §2.5 rule 28: `curve` is required on the wire *and* nullable.
///
/// Bare `#[schemars(required)]` does not merely add the field to the
/// `required` list: it switches generation to
/// `_schemars_private_non_optional_json_schema`, which **strips the null
/// branch**, so the published schema would forbid the one documented clear.
/// The field schema is therefore supplied explicitly, and `required` is kept
/// only for its effect on the `required` list.
pub(crate) struct RequiredNullableCurve;

impl schemars::JsonSchema for RequiredNullableCurve {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "NullableAutomationCurve".into()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "anyOf": [generator.subschema_for::<AutomationCurve>(), {"type": "null"}]
        })
    }
}

/// AU4 §2.5 rule 28: make `curve` **required on the wire** while keeping
/// `null` as the clear.
///
/// The rule's premise — that serde's derive already rejects an omitted
/// attribute-free `Option<T>` — is not true: serde's `missing_field` succeeds
/// for `Option` through `deserialize_option`, so an omitted `curve` would
/// silently clear (AU4 §0 E1). A `deserialize_with` with no `default` is what
/// actually makes the omission an error, and it agrees with the
/// `#[schemars(required)]` the schema publishes beside it.
fn deserialize_required_curve<'de, D>(deserializer: D) -> Result<Option<AutomationCurve>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<AutomationCurve>::deserialize(deserializer)
}

/// [`RequiredNullableCurve`] for a track matte.
pub(crate) struct RequiredNullableMatte;

impl schemars::JsonSchema for RequiredNullableMatte {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "NullableTrackMatte".into()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "anyOf": [generator.subschema_for::<crate::TrackMatte>(), {"type": "null"}]
        })
    }
}

/// `matte` must be written out: omitting it is an error rather than a clear.
fn deserialize_required_matte<'de, D>(
    deserializer: D,
) -> Result<Option<crate::TrackMatte>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<crate::TrackMatte>::deserialize(deserializer)
}

/// [`RequiredNullableCurve`] for a value with a schema of its own.
pub(crate) struct RequiredNullable<T>(std::marker::PhantomData<T>);

impl<T: JsonSchema> JsonSchema for RequiredNullable<T> {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        format!("Nullable{}", T::schema_name()).into()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "anyOf": [generator.subschema_for::<T>(), {"type": "null"}]
        })
    }
}

/// The value must be written out: omitting it is an error rather than `null`.
fn deserialize_required<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer)
}

pub trait ApplyOp {
    /// Validate and apply to `doc`. This method performs no I/O.
    ///
    /// # Errors
    ///
    /// Returns an operation error without mutating `doc` when validation fails.
    fn apply(&self, doc: &mut Document) -> Result<(), OpError>;
}

impl Operation {
    /// The edit itself: what an `InComposite` applies inside its shot, or this
    /// operation when it is not one.
    #[must_use]
    pub fn edit(&self) -> &Self {
        match self {
            Self::InComposite { operation, .. } => operation,
            _ => self,
        }
    }

    /// The timeline this operation addresses when applied to a document at
    /// `current`.
    #[must_use]
    pub const fn timeline(&self, current: CompositeId) -> CompositeId {
        match self {
            Self::InComposite { composite, .. } => *composite,
            _ => current,
        }
    }

    /// This operation, addressed to `timeline` from the main timeline.
    #[must_use]
    pub fn inside(self, timeline: CompositeId) -> Self {
        if timeline == crate::MAIN_TIMELINE || matches!(self, Self::InComposite { .. }) {
            self
        } else {
            Self::InComposite {
                composite: timeline,
                operation: Box::new(self),
            }
        }
    }

    /// Validate and atomically apply this operation to a document.
    ///
    /// # Errors
    ///
    /// Returns an operation error without mutating `doc` when validation fails.
    pub fn apply(&self, doc: &mut Document) -> Result<(), OpError> {
        <Self as ApplyOp>::apply(self, doc)
    }

    /// Validate every intermediate state without copying an unpublished scratch.
    /// Never use this on live state: on error the caller must discard `candidate`.
    ///
    /// # Errors
    /// Returns the same validation failure as a one-operation atomic batch, but
    /// the failed candidate may contain a partial edit and must not be published.
    pub fn apply_to_unpublished(&self, candidate: &mut Document) -> Result<(), BatchError> {
        apply_batch_unpublished(candidate, std::slice::from_ref(self), false).map(|_| ())
    }
}

/// Validate and apply an ordered edit plan without exposing partial state.
///
/// The caller's document is replaced only after every operation succeeds. Each
/// operation is applied to the result of the previous one, so generated ids and
/// later validations have the same semantics as sequential `Operation::apply`
/// calls.
///
/// # Errors
///
/// Returns the failing operation index and error, leaving `doc` unchanged.
pub fn apply_batch(doc: &mut Document, operations: &[Operation]) -> Result<(), BatchError> {
    apply_batch_inner(doc, operations, false).map(|_| ())
}

/// [`apply_batch`] with identity capture, applied **in place** to a scratch
/// document the caller owns (the actor's copy of its live document).
///
/// There is no second copy: on `Err`, `candidate` is garbage and the caller
/// must drop it. The checks, their order and the errors are exactly those of
/// [`apply_batch`].
pub(crate) fn apply_batch_observed_in_place(
    candidate: &mut Document,
    operations: &[Operation],
) -> Result<Vec<crate::OperationIdentityEffect>, BatchError> {
    apply_batch_unpublished(candidate, operations, true)
}

/// Replay immutable history after the caller reserves its validated step peak.
/// Untrusted edits and record validation continue through the per-operation budget.
pub(crate) fn apply_batch_prevalidated(
    candidate: &mut Document,
    operations: &[Operation],
) -> Result<(), BatchError> {
    apply_batch_unpublished(candidate, operations, false).map(|_| ())
}

fn apply_batch_inner(
    doc: &mut Document,
    operations: &[Operation],
    capture_identities: bool,
) -> Result<Vec<crate::OperationIdentityEffect>, BatchError> {
    if operations.is_empty() {
        return Err(BatchError::Empty);
    }
    // The atomic copy: a failed batch leaves the caller's document untouched.
    let mut candidate = doc.clone();
    let effects = apply_batch_unpublished(&mut candidate, operations, capture_identities)?;
    *doc = candidate;
    Ok(effects)
}

fn apply_batch_unpublished(
    candidate: &mut Document,
    operations: &[Operation],
    capture_identities: bool,
) -> Result<Vec<crate::OperationIdentityEffect>, BatchError> {
    if operations.is_empty() {
        return Err(BatchError::Empty);
    }
    validate_document(candidate).map_err(|error| BatchError::OperationFailed {
        op_number: 1,
        error,
    })?;
    let mut effects = if capture_identities {
        Vec::with_capacity(operations.len())
    } else {
        Vec::new()
    };
    for (index, operation) in operations.iter().enumerate() {
        if let Some(effect) = apply_validated_step(candidate, operation, capture_identities)
            .map_err(|error| BatchError::from_step_error(&operations[..index], error))?
        {
            effects.push(effect);
        }
    }
    Ok(effects)
}

/// Apply one step to a validated, unpublished candidate. The caller discards
/// the candidate on error. Every successful step preserves validation.
pub(crate) fn apply_validated_step(
    candidate: &mut Document,
    operation: &Operation,
    capture_identities: bool,
) -> Result<Option<crate::OperationIdentityEffect>, OpError> {
    // These operations only write markers. Their handlers enforce marker
    // validity, uniqueness and ordering, and duration depends only on clips.
    if matches!(
        operation,
        Operation::AddMarker { .. }
            | Operation::RemoveMarker { .. }
            | Operation::MoveMarker { .. }
            | Operation::SetMarkerParam { .. }
    ) {
        apply_unchecked(operation, candidate, &mut CompoundCuts::default())?;
        return Ok(capture_identities.then(crate::OperationIdentityEffect::default));
    }
    let before = capture_identities.then(|| {
        (
            clip_identities(candidate, None).0,
            candidate
                .every_track()
                .map(|track| track.id)
                .collect::<Vec<_>>(),
        )
    });
    let split_parent = if let (
        true,
        Operation::SplitClip { clip, .. }
        | Operation::EditSampleAudio {
            clip,
            edit: crate::AudioEdit::Split { .. },
        },
    ) = (capture_identities, operation.edit())
    {
        candidate
            .every_clip()
            .find(|each| each.id == *clip)
            .cloned()
    } else {
        None
    };
    let mut cuts = CompoundCuts {
        observe: capture_identities,
        ..Default::default()
    };
    apply_and_validate(operation, candidate, &mut cuts)?;
    Ok(before.map(|(clips, mut tracks)| {
        let kept: std::collections::BTreeSet<_> =
            candidate.every_track().map(|track| track.id).collect();
        tracks.retain(|track| !kept.contains(track));
        identity_effect(&clips, tracks, candidate, split_parent, &cuts)
    }))
}

type ClipIdentities = std::collections::BTreeMap<ClipId, std::mem::Discriminant<ClipContent>>;
fn clip_identities(
    doc: &Document,
    before: Option<(&ClipIdentities, &HashSet<ClipId>)>,
) -> (ClipIdentities, Vec<(ClipId, ClipContent)>) {
    #[cfg(feature = "history-metrics")]
    crate::undo::metrics::identity();
    let mut contents = Vec::new();
    let identities = doc
        .every_clip()
        .map(|clip| {
            let kind = std::mem::discriminant(&clip.content);
            if before.is_some_and(|(old, removed)| {
                removed.contains(&clip.id) || old.get(&clip.id) != Some(&kind)
            }) {
                contents.push((clip.id, clip.content.clone()));
            }
            (clip.id, kind)
        })
        .collect();
    (identities, contents)
}

/// A prefix can keep the original ID, and an insertion can reuse an ID
/// vacated earlier in the same edit. Record the cuts as they happen.
#[derive(Default)]
struct CompoundCuts {
    observe: bool,
    parents: BTreeMap<ClipId, ClipId>,
    removed: HashSet<ClipId>,
}

impl CompoundCuts {
    fn split(&mut self, left: ClipId, right: ClipId) {
        if self.observe {
            let parent = *self.parents.entry(left).or_insert(left);
            self.parents.insert(right, parent);
        }
    }

    fn remove(&mut self, ids: &HashSet<ClipId>) {
        if self.observe {
            for id in ids {
                self.parents.remove(id);
                self.removed.insert(*id);
            }
        }
    }
}

fn identity_effect(
    before: &ClipIdentities,
    deleted_tracks: Vec<TrackId>,
    after: &Document,
    split_parent: Option<Clip>,
    cuts: &CompoundCuts,
) -> crate::OperationIdentityEffect {
    let split_results = split_parent.as_ref().map_or_else(Vec::new, |parent| {
        after
            .every_clip()
            .filter(|clip| clip.id == parent.id || !before.contains_key(&clip.id))
            .cloned()
            .collect()
    });
    let mut compound_splits = Vec::with_capacity(cuts.parents.len());
    if !cuts.parents.is_empty() {
        for clip in after.every_clip() {
            if let Some(parent) = cuts.parents.get(&clip.id) {
                compound_splits.push((*parent, clip.clone()));
            }
        }
    }
    let (after, clip_contents) = clip_identities(after, Some((before, &cuts.removed)));
    crate::OperationIdentityEffect {
        created: after
            .keys()
            .filter(|id| !before.contains_key(*id) || cuts.removed.contains(*id))
            .copied()
            .collect(),
        deleted: before
            .keys()
            .filter(|id| !after.contains_key(*id) || cuts.removed.contains(*id))
            .copied()
            .collect(),
        deleted_tracks,
        clip_contents,
        split_parent,
        split_results,
        compound_splits,
    }
}

fn apply_and_validate(
    operation: &Operation,
    candidate: &mut Document,
    cuts: &mut CompoundCuts,
) -> Result<(), OpError> {
    apply_unchecked(operation, candidate, cuts)?;
    candidate.recompute_duration()?;
    validate_document(candidate).map_err(|mut error| {
        // A context change leaves every clip and effect in place on rollback.
        if let OpError::UnsupportedColorNodeDomain {
            clip,
            qualifier_animated: false,
            disable_in,
            ..
        } = &mut error
            && matches!(operation.edit(), Operation::SetColorContext { .. })
        {
            // A bare edit addresses the open timeline. InComposite only accepts shots.
            *disable_in = candidate.timeline_of_clip(*clip).filter(|owner| {
                *owner != crate::MAIN_TIMELINE || candidate.timeline_id() == *owner
            });
        }
        error
    })
}

impl ApplyOp for Operation {
    fn apply(&self, doc: &mut Document) -> Result<(), OpError> {
        validate_document(doc)?;
        let mut candidate = doc.clone();
        apply_and_validate(self, &mut candidate, &mut CompoundCuts::default())?;
        *doc = candidate;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum OpError {
    #[error("invalid colour setting {field}={observed}, expected {allowed}")]
    InvalidColorManagement {
        field: &'static str,
        observed: String,
        allowed: &'static str,
        asset: Option<AssetId>,
    },
    #[error(
        "clip {clip}, effect {effect}: {node} cannot run in {space:?}, supported in {supported:?}"
    )]
    UnsupportedColorNodeDomain {
        clip: ClipId,
        effect: EffectId,
        node: &'static str,
        qualifier_animated: bool,
        /// Timeline where a static disable still targets this effect after rollback.
        disable_in: Option<CompositeId>,
        space: crate::WorkingSpace,
        supported: crate::WorkingSpace,
    },
    #[error("invalid motion track: {0}")]
    InvalidMotionTrack(&'static str),
    #[error("motion track {0} does not exist")]
    MissingMotionTrack(String),
    #[error("motion track {0} still has linked followers")]
    MotionTrackInUse(String),
    #[error(
        "A saved motion track moves this effect's shape. Detach that link before removing a window or turning a mask's single shape into windows."
    )]
    LinkedColourWindows,
    #[error("This mask has no windows, so {name} would not show. Set window_count first.")]
    MaskHasNoWindows { name: String },
    #[error("asset {0} already exists")]
    DuplicateAsset(AssetId),
    #[error("bin {0} occurs more than once")]
    DuplicateBin(BinId),
    #[error("bin {0} does not exist")]
    MissingBin(BinId),
    #[error("bin {0} must have a non-empty name")]
    EmptyBinName(BinId),
    #[error("bin {0} cannot be its own parent")]
    BinSelfParent(BinId),
    #[error("bin hierarchy contains a cycle through bin {0}")]
    BinCycle(BinId),
    #[error("bin {0} has child bins and cannot be removed")]
    BinHasChildren(BinId),
    #[error("asset {asset} occurs more than once in bin {bin}")]
    DuplicateBinAsset { bin: BinId, asset: AssetId },
    #[error("asset {asset} belongs to both bin {first} and bin {second}")]
    AssetInMultipleBins {
        asset: AssetId,
        first: BinId,
        second: BinId,
    },
    #[error("string-out {0} occurs more than once")]
    DuplicateStringOut(StringOutId),
    #[error("string-out {0} does not exist")]
    MissingStringOut(StringOutId),
    #[error("string-out {0} must have a name and at least one source select")]
    InvalidStringOut(StringOutId),
    #[error("sync group {0} occurs more than once")]
    DuplicateSyncGroup(SyncGroupId),
    #[error("sync group {0} does not exist")]
    MissingSyncGroup(SyncGroupId),
    #[error("sync group {0} must have a name and at least two members")]
    InvalidSyncGroup(SyncGroupId),
    #[error("asset {asset} occurs more than once in sync group {group}")]
    DuplicateSyncGroupAsset { group: SyncGroupId, asset: AssetId },
    #[error("sync group {group} has an empty angle name for asset {asset}")]
    EmptySyncAngle { group: SyncGroupId, asset: AssetId },
    #[error("asset {asset} starts more than a day from the zero point of sync group {group}")]
    SyncOffsetTooFar { group: SyncGroupId, asset: AssetId },
    #[error("audio bus {0} occurs more than once")]
    DuplicateAudioBus(AudioBusId),
    #[error("audio bus {0} does not exist")]
    MissingAudioBus(AudioBusId),
    #[error("audio bus {0} must have a non-empty name and at least one routed track")]
    InvalidAudioBus(AudioBusId),
    #[error("track {track} is routed to both audio bus {first} and {second}")]
    TrackInMultipleAudioBuses {
        track: TrackId,
        first: AudioBusId,
        second: AudioBusId,
    },
    #[error("audio bus {bus} references missing track {track}")]
    AudioBusMissingTrack { bus: AudioBusId, track: TrackId },
    #[error("audio bus {bus} cannot use visual effect {effect:?}")]
    VisualEffectOnAudioBus { bus: AudioBusId, effect: String },
    #[error("audio effect {effect:?} must be placed on an audio bus, not clip {clip}")]
    AudioEffectOnClip { clip: ClipId, effect: String },
    #[error("audio bus {bus} has duplicate effect id {effect}")]
    DuplicateAudioBusEffect { bus: AudioBusId, effect: EffectId },
    #[error("audio bus {0} uses audio_ducking without any sidechain tracks")]
    AudioBusDuckingWithoutSidechain(AudioBusId),
    /// AU2 §2.3: one bus chain declares more lookahead than the budget allows.
    #[error(
        "audio bus {bus} declares {milliseconds} ms of lookahead, beyond the {budget} ms chain budget",
        budget = crate::CHAIN_LOOKAHEAD_MILLISECONDS
    )]
    AudioBusLookaheadExceeded { bus: AudioBusId, milliseconds: i64 },
    #[error(
        "automation keyframe {at} for audio bus {bus} effect {effect} parameter {name:?} is outside project range 0..{duration}"
    )]
    AudioBusKeyframeOutsideProject {
        bus: AudioBusId,
        effect: EffectId,
        name: String,
        at: TimeCode,
        duration: TimeCode,
    },
    /// AU2 §5.4: one bus fader is outside the shared audio gain domain.
    #[error(
        "audio bus {bus} gain is {gain_tenth_db} tenth-dB, outside the inclusive range {min}..={max}",
        min = crate::AUDIO_BUS_GAIN_MIN,
        max = crate::AUDIO_BUS_GAIN_MAX
    )]
    AudioBusGainOutOfRange { bus: AudioBusId, gain_tenth_db: i32 },
    /// AU2 §5.4: the master fader is outside the shared audio gain domain.
    #[error(
        "audio master gain is {gain_tenth_db} tenth-dB, outside the inclusive range {min}..={max}",
        min = crate::AUDIO_MASTER_GAIN_MIN,
        max = crate::AUDIO_MASTER_GAIN_MAX
    )]
    AudioMasterGainOutOfRange { gain_tenth_db: i32 },
    /// AU2 §5.4: effect ids are unique within the master chain, which is its
    /// own scope; a bus may reuse the same id.
    #[error("audio master chain has more than one effect with id {effect}")]
    DuplicateAudioMasterEffect { effect: EffectId },
    /// AU2 §5.4: only registered `audio_*` effects sit on the master chain.
    #[error("effect {effect:?} is not an audio effect and cannot sit on the audio master chain")]
    VisualEffectOnAudioMaster { effect: String },
    /// MO1 R4: bus/master audio effects reject `enabled: false` or an
    /// `enabled_curve` — MO1's simplest honest rule (honouring it in
    /// `chain_structure_matches` and live retune is future work).
    #[error(
        "audio chain {chain:?} effect {effect} cannot be disabled: MO1 keeps bus/master chains always-on"
    )]
    DisabledEffectOnAudioChain { chain: AudioChain, effect: EffectId },
    /// AU2 §5.4: the master sums every stem, so it has no sidechain to duck
    /// against.
    #[error("audio_ducking has no sidechain on the master chain and cannot be used there")]
    AudioMasterDuckingUnsupported,
    /// AU2 §5.4: a master chain keyframe sits at or past the project duration.
    #[error(
        "audio master effect {effect} keyframes {name} at frame {at}, outside the project duration {duration}"
    )]
    AudioMasterKeyframeOutsideProject {
        effect: EffectId,
        name: String,
        at: TimeCode,
        duration: TimeCode,
    },
    /// AU2 §5.4: the master chain declares more lookahead than the budget
    /// allows.
    #[error(
        "audio master chain declares {milliseconds} ms of lookahead, beyond the {budget} ms chain budget",
        budget = crate::CHAIN_LOOKAHEAD_MILLISECONDS
    )]
    AudioMasterLookaheadExceeded { milliseconds: i64 },
    #[error("track {0} occurs more than once")]
    DuplicateTrack(TrackId),
    #[error("new track {0} must be empty")]
    NewTrackNotEmpty(TrackId),
    #[error("track {0} has a name longer than 64 bytes")]
    TrackNameTooLong(TrackId),
    #[error("invalid import records: {0}")]
    InvalidImportRecord(&'static str),
    #[error("clip {0} occurs more than once")]
    DuplicateClip(ClipId),
    #[error("asset {0} does not exist")]
    MissingAsset(AssetId),
    #[error("track {0} does not exist")]
    MissingTrack(TrackId),
    #[error("clip {0} does not exist")]
    MissingClip(ClipId),
    #[error("asset {asset} cannot be placed on {track} track {track_id}")]
    IncompatibleTrack {
        asset: AssetId,
        track: &'static str,
        track_id: TrackId,
    },
    #[error("title clips can only be placed on video track {0}")]
    TitleOnAudioTrack(TrackId),
    #[error("freeze clips can only be placed on video track {0}")]
    FreezeOnAudioTrack(TrackId),
    /// MO2 R8: adjustment clips live on video tracks only.
    #[error("adjustment clips can only be placed on video track {0}")]
    AdjustmentOnAudioTrack(TrackId),
    /// MO2 R8: solid clips live on video tracks only.
    #[error("solid clips can only be placed on video track {0}")]
    SolidOnAudioTrack(TrackId),
    #[error("source range must be non-empty and non-negative: {start}..{end}")]
    InvalidSourceRange { start: i64, end: i64 },
    #[error("source range ends at {end}, beyond asset {asset}'s duration {duration}")]
    SourceOutOfBounds {
        asset: AssetId,
        end: TimeCode,
        duration: TimeCode,
    },
    #[error("timeline positions must be non-negative: {0}")]
    NegativeTimelinePosition(TimeCode),
    #[error("clip {0} maps to zero project frames")]
    ZeroProjectDuration(ClipId),
    #[error("clip {clip} overlaps clip {with} on track {track}")]
    ClipOverlap {
        track: TrackId,
        clip: ClipId,
        with: ClipId,
    },
    #[error("clips on track {track} are not sorted: {previous} appears before {next}")]
    ClipsUnsorted {
        track: TrackId,
        previous: ClipId,
        next: ClipId,
    },
    #[error("split at project frame {at} is outside clip {clip}")]
    SplitOutsideClip { clip: ClipId, at: TimeCode },
    #[error("project frame {at} inside clip {clip} is not an integer source-frame boundary")]
    UnrepresentableSplit { clip: ClipId, at: TimeCode },
    #[error("editorial operation requires media clip {0}")]
    EditorialRequiresMedia(ClipId),
    #[error("clips {left} and {right} must be butt-joined neighbors on the same track")]
    ClipsNotAdjacent { left: ClipId, right: ClipId },
    #[error("clip {clip} must have butt-joined media neighbors on both sides")]
    SlideRequiresNeighbors { clip: ClipId },
    #[error("project frame {at} cannot be represented as a source boundary for clip {clip}")]
    UnrepresentableEditBoundary { clip: ClipId, at: TimeCode },
    #[error("exactly three of source_in, source_out, timeline_in, and timeline_out must be marked")]
    InvalidThreePointSelection,
    #[error("patched three-point edit must target at least one route")]
    EmptySourcePatch,
    #[error("patched three-point edit targets track {0} more than once")]
    DuplicateSourcePatchTrack(TrackId),
    #[error(
        "patched three-point {component} route requires a {expected:?} track, got {actual:?} track {track_id}"
    )]
    InvalidSourcePatchRouteKind {
        component: &'static str,
        expected: TrackKind,
        actual: TrackKind,
        track_id: TrackId,
    },
    #[error("three-point edit produced an invalid source range {start}..{end}")]
    InvalidThreePointSource { start: TimeCode, end: TimeCode },
    #[error("three-point edit produced an invalid timeline range {start}..{end}")]
    InvalidThreePointTimeline { start: TimeCode, end: TimeCode },
    #[error(
        "replacement source maps to {actual} project frames, but clip {clip} occupies {required}"
    )]
    ReplacementDurationMismatch {
        clip: ClipId,
        required: TimeCode,
        actual: TimeCode,
    },
    #[error(
        "source range cannot be fit exactly into clip {clip} with an integer speed from 10% through 1000%"
    )]
    FitToFillUnrepresentable { clip: ClipId },
    #[error("document frame rate is invalid")]
    InvalidProjectRate,
    #[error("asset {0} has an invalid frame rate")]
    InvalidAssetRate(AssetId),
    #[error("asset {0} has a non-positive duration")]
    InvalidAssetDuration(AssetId),
    #[error(
        "asset {asset} source fingerprint must include both SHA-256 and byte length, or neither"
    )]
    SourceFingerprintIncomplete { asset: AssetId },
    #[error(
        "asset {asset} source fingerprint SHA-256 must be exactly 64 lowercase hexadecimal characters"
    )]
    InvalidSourceFingerprintHash { asset: AssetId },
    #[error("asset {asset} source fingerprint byte length must be positive")]
    InvalidSourceFingerprintByteLength { asset: AssetId },
    #[error("relink candidate path for asset {asset} must be non-empty")]
    EmptyRelinkCandidatePath { asset: AssetId },
    #[error("relink candidate for asset {asset} must have a verified source fingerprint")]
    UnverifiedRelinkCandidate { asset: AssetId },
    #[error(
        "relink candidate for asset {asset} has incompatible {field}: expected {expected}, got {actual}"
    )]
    RelinkMetadataMismatch {
        asset: AssetId,
        field: &'static str,
        expected: String,
        actual: String,
    },
    #[error("relink candidate for asset {asset} does not match its persisted source fingerprint")]
    RelinkFingerprintMismatch { asset: AssetId },
    #[error(
        "asset {asset} has no persisted source fingerprint; relink requires explicit allow_unverified_source"
    )]
    RelinkRequiresExplicitUnverifiedSource { asset: AssetId },
    #[error("color confidence is {actual}, outside the inclusive range 0..=10000 basis points")]
    ColorConfidenceOutOfRange { actual: u16 },
    #[error("asset {asset} color override must have positive confidence")]
    ZeroConfidenceColorOverride { asset: AssetId },
    #[error(
        "asset {asset} color override requires user_override or agent_assumption provenance, got {actual:?}"
    )]
    InvalidColorOverrideProvenance {
        asset: AssetId,
        actual: ColorProvenance,
    },
    #[error("asset {asset} assumed_from is written by the colour recovery, never supplied on add")]
    AssumedFromNotSuppliable { asset: AssetId },
    #[error("document resolution must be non-zero")]
    InvalidResolution,
    #[error("document duration {actual:?} does not match calculated duration {expected:?}")]
    IncorrectDocumentDuration {
        expected: TimeCode,
        actual: TimeCode,
    },
    #[error("clip id space is exhausted")]
    ClipIdExhausted,
    #[error("track id space is exhausted")]
    TrackIdExhausted,
    #[error("composite shot id space is exhausted")]
    CompositeIdExhausted,
    #[error("composite shot {0} does not exist")]
    MissingComposite(CompositeId),
    #[error("composite shot id {0} is already used or reserved")]
    DuplicateComposite(CompositeId),
    #[error(
        "composite shot {0} needs a name of 1 to {max} bytes",
        max = crate::COMPOSITE_NAME_MAX_BYTES
    )]
    InvalidCompositeName(CompositeId),
    #[error("composite shot {0} cannot contain itself")]
    CompositeContainsItself(CompositeId),
    #[error("composite shots can be nested at most {limit} deep")]
    CompositeTooDeep { limit: usize },
    #[error("composite shot {composite} cannot use these template fields: {reason}")]
    InvalidTemplateFields {
        composite: CompositeId,
        reason: String,
    },
    #[error("composite shot {0} is still used; delete the clips that show it first")]
    CompositeInUse(CompositeId),
    #[error("clip {0} does not show a composite shot")]
    NotACompositeClip(ClipId),
    #[error("composite shots can come to at most {limit} layers in one frame")]
    CompositeTooManyLayers { limit: usize },
    #[error("composite shots can come to at most {limit} clips on one timeline")]
    CompositeTooManyClips { limit: usize },
    #[error("these clips cannot become one composite shot: {reason}")]
    CompositeNotMakeable { reason: &'static str },
    #[error("link {0} joins clips on different timelines")]
    LinkAcrossTimelines(LinkId),
    #[error("the composite shot in clip {clip} cannot be broken apart: {reason}")]
    CompositeNotBreakable { clip: ClipId, reason: &'static str },
    #[error("InComposite cannot contain another InComposite; name the inner shot directly")]
    NestedInComposite,
    #[error("clip {clip} cannot use that track matte: {reason}")]
    InvalidTrackMatte { clip: ClipId, reason: &'static str },
    #[error("track {track} is the matte for clip {clip}; clear that clip's track matte first")]
    TrackMatteInUse { track: TrackId, clip: ClipId },
    #[error(
        "{width}x{height} is not supported: each side must be an even number from {} to {}",
        crate::PROJECT_SIDE_RANGE.start(), crate::PROJECT_SIDE_RANGE.end()
    )]
    UnsupportedProjectSize { width: u32, height: u32 },
    #[error(
        "the frame rate must be from 1 to {} frames per second",
        crate::PROJECT_MAX_FPS
    )]
    UnsupportedProjectRate,
    #[error("the frame rate cannot change while the project has {0}")]
    ProjectRateInUse(&'static str),
    #[error("clip {clip} cannot have that speed curve or edit: {reason}")]
    InvalidTimeRemap { clip: ClipId, reason: &'static str },
    #[error("link id space is exhausted")]
    LinkIdExhausted,
    #[error("link operation requires at least {minimum} clip(s)")]
    TooFewLinkedClips { minimum: usize },
    #[error("clip {0} occurs more than once in the link operation")]
    DuplicateClipSelection(ClipId),
    #[error("marker {0} already exists")]
    DuplicateMarker(MarkerId),
    #[error("marker {0} does not exist")]
    MissingMarker(MarkerId),
    #[error("markers are not sorted: {previous} appears before {next}")]
    MarkersUnsorted { previous: MarkerId, next: MarkerId },
    #[error("marker positions must be non-negative: {0}")]
    NegativeMarkerPosition(TimeCode),
    #[error("marker color token {actual} is outside the supported range 0..{maximum_exclusive}")]
    InvalidMarkerColor { actual: u8, maximum_exclusive: u8 },
    #[error("ripple gap duration must be positive: {0}")]
    InvalidRippleDuration(TimeCode),
    #[error("title duration must be positive: {0}")]
    InvalidTitleDuration(TimeCode),
    #[error("freeze duration must be positive: {0}")]
    InvalidFreezeDuration(TimeCode),
    #[error("freeze source frame {source_frame} is outside asset {asset}'s range 0..{duration}")]
    FreezeSourceFrameOutOfRange {
        asset: AssetId,
        source_frame: TimeCode,
        duration: TimeCode,
    },
    #[error("clip {0} is not a title")]
    NotTitleClip(ClipId),
    #[error("unknown title parameter {0:?}")]
    UnknownTitleParam(String),
    #[error("title parameter {name:?} has the wrong value type")]
    InvalidTitleParamType { name: String },
    #[error("title parameter {name:?} is {actual}, outside the inclusive range {min}..={max}")]
    TitleParamOutOfRange {
        name: String,
        min: i64,
        max: i64,
        actual: i64,
    },
    #[error("title text exceeds the maximum length of {maximum} characters")]
    TitleTextTooLong { maximum: usize },
    #[error("title clip {clip} does not match its {preset:?} caption preset fields")]
    CaptionPresetMismatch { clip: ClipId, preset: CaptionPreset },
    #[error("title fade {name:?} ({frames} frames) exceeds clip {clip} duration {duration}")]
    TitleFadeTooLong {
        clip: ClipId,
        name: &'static str,
        frames: TimeCode,
        duration: TimeCode,
    },
    #[error("marker {marker} has no parameter {name:?}")]
    UnknownMarkerParam { marker: MarkerId, name: String },
    #[error("marker {marker} parameter {name:?} has the wrong value type")]
    InvalidMarkerParamType { marker: MarkerId, name: String },
    #[error("effect {effect} already exists on clip {clip}")]
    DuplicateEffect { clip: ClipId, effect: EffectId },
    #[error("effect {effect} does not exist on clip {clip}")]
    MissingEffect { clip: ClipId, effect: EffectId },
    #[error("unknown effect name {0:?}")]
    UnknownEffect(String),
    #[error("effect {effect:?} has no parameter {name:?}")]
    UnknownEffectParam { effect: String, name: String },
    #[error("effect {effect:?} parameter {name:?} requires an integer")]
    InvalidEffectParamType { effect: String, name: String },
    #[error("cube_lut requires a non-empty text path parameter")]
    MissingCubeLutPath,
    #[error(
        "effect {effect:?} parameter {name:?} is {actual}, outside the inclusive range {min}..={max}"
    )]
    EffectParamOutOfRange {
        effect: String,
        name: String,
        min: i64,
        max: i64,
        actual: i64,
    },
    #[error(
        "effect {effect:?} curve {curve:?} point {index} has x {x}, which is not greater than the previous point's x {previous_x}; x must be strictly increasing over the active prefix"
    )]
    InvalidCurvePoints {
        effect: String,
        curve: String,
        index: usize,
        previous_x: i64,
        x: i64,
    },
    #[error("effect {effect:?} parameter {name:?} accepts only hold keyframes")]
    NonHoldKeyframeParameter { effect: String, name: String },
    #[error(
        "effect {effect:?} curve {curve:?} cannot keyframe point coordinates while its point_count has more than one keyframe"
    )]
    CurvePointCountAnimatedWithPoints { effect: String, curve: String },
    #[error(
        "clip {clip} would carry {actual} managed colour nodes, exceeding the limit of {limit}"
    )]
    TooManyColorNodes {
        clip: ClipId,
        limit: usize,
        actual: usize,
    },
    #[error("clip {clip} would carry {actual} LUT nodes, exceeding the limit of {limit}")]
    TooManyLutNodes {
        clip: ClipId,
        limit: usize,
        actual: usize,
    },
    #[error("LUT asset {0} already exists")]
    DuplicateLutAsset(LutAssetId),
    #[error("LUT asset {lut_asset} SHA-256 {observed:?} must be {allowed}")]
    InvalidLutAssetHash {
        lut_asset: LutAssetId,
        observed: String,
        allowed: &'static str,
    },
    #[error("LUT asset {field} is {observed:?}, outside the allowed {allowed}")]
    InvalidLutAssetMetadata {
        field: &'static str,
        observed: String,
        allowed: &'static str,
    },
    #[error("LUT asset {lut_asset} is still referenced by effect {effect} on clip {clip}")]
    LutAssetInUse {
        lut_asset: LutAssetId,
        clip: ClipId,
        effect: EffectId,
    },
    #[error(
        "effect {effect} on clip {clip} references LUT asset {lut_asset}, which does not exist"
    )]
    MissingLutAsset {
        clip: ClipId,
        effect: EffectId,
        lut_asset: LutAssetId,
    },
    #[error("LUT asset id space is exhausted")]
    LutAssetIdExhausted,
    #[error("LUT asset {0} does not exist")]
    UnknownLutAsset(LutAssetId),
    #[error("effect index {index} is outside clip {clip}'s effect vector of length {len}")]
    EffectIndexOutOfRange {
        clip: ClipId,
        index: usize,
        len: usize,
    },
    #[error("effect {effect} on clip {clip} is {name:?}, not a legacy look_lut or cube_lut")]
    NotALegacyLook {
        clip: ClipId,
        effect: EffectId,
        name: String,
    },
    #[error(
        "colour node {effect} ({kind:?}, stage {color_stage_rank}) on clip {clip} is placed after node {previous_effect} ({previous_kind:?}, stage {previous_color_stage_rank}); managed nodes must have non-decreasing stage rank"
    )]
    ColorStageOrderViolation {
        clip: ClipId,
        effect: EffectId,
        kind: String,
        color_stage_rank: u8,
        previous_effect: EffectId,
        previous_kind: String,
        previous_color_stage_rank: u8,
    },
    #[error("effect {effect:?} parameter {name:?} has an invalid automation curve: {reason}")]
    InvalidEffectAutomation {
        effect: String,
        name: String,
        reason: String,
    },
    #[error(
        "automation keyframe {at} for effect {effect} parameter {name:?} is outside clip {clip}'s local range 0..{duration}"
    )]
    EffectKeyframeOutsideClip {
        clip: ClipId,
        effect: EffectId,
        name: String,
        at: TimeCode,
        duration: TimeCode,
    },
    #[error("clip {0} already has a transition_in")]
    DuplicateTransition(ClipId),
    #[error("clip {0} has no transition_in")]
    MissingTransition(ClipId),
    #[error("unknown transition name {0:?}")]
    UnknownTransition(String),
    #[error("transition duration on clip {clip} must be positive, got {duration}")]
    InvalidTransitionDuration { clip: ClipId, duration: TimeCode },
    #[error("transition duration {duration} exceeds clip {clip} duration {clip_duration}")]
    TransitionTooLong {
        clip: ClipId,
        duration: TimeCode,
        clip_duration: TimeCode,
    },
    #[error(
        "audio gain on clip {clip} is {gain_tenth_db} tenth-dB, outside the inclusive range -600..=120"
    )]
    AudioGainOutOfRange { clip: ClipId, gain_tenth_db: i32 },
    #[error("audio {name} on clip {clip} must be non-negative, got {frames} frames")]
    NegativeAudioFade {
        clip: ClipId,
        name: &'static str,
        frames: TimeCode,
    },
    #[error(
        "audio fades on clip {clip} total {fade_total} frames (in {fade_in_frames} + out {fade_out_frames}), exceeding clip duration {clip_duration}"
    )]
    AudioFadesTooLong {
        clip: ClipId,
        fade_in_frames: TimeCode,
        fade_out_frames: TimeCode,
        fade_total: TimeCode,
        clip_duration: TimeCode,
    },
    #[error("title clip {0} has no audio contribution; SetClipAudio accepts media clips only")]
    TitleClipHasNoAudio(ClipId),
    #[error("freeze clip {0} has no audio contribution; SetClipAudio accepts media clips only")]
    FreezeClipHasNoAudio(ClipId),
    /// MO2 R8: the audio setters refuse adjustment clips.
    #[error("adjustment clip {0} has no audio contribution; SetClipAudio accepts media clips only")]
    AdjustmentClipHasNoAudio(ClipId),
    /// MO2 R8: the audio setters refuse solid clips.
    #[error("solid clip {0} has no audio contribution; SetClipAudio accepts media clips only")]
    SolidClipHasNoAudio(ClipId),
    /// The sound of the clip's media is on another clip.
    #[error(
        "clip {0} shows the picture only; its sound is on a clip of its own on an audio track, so shape it there"
    )]
    PictureOnlyClipHasNoAudio(ClipId),
    #[error("clip {0} has the picture-only flag but is not a media clip on a video track")]
    InvalidPictureOnlyClip(ClipId),
    /// MO2 R8: `SetSolidColor` addresses solid clips only.
    #[error("clip {0} is not a solid clip; SetSolidColor accepts solid clips only")]
    SolidColorOnNonSolidClip(ClipId),
    /// MO2 R18: an effect an adjustment clip cannot carry (`chroma_key`),
    /// refused even when disabled.
    #[error("adjustment clip {clip} cannot carry effect {effect:?}")]
    EffectUnsupportedOnAdjustment { clip: ClipId, effect: String },
    /// MO2 R18: a colour-fade transition would occlude the below-stack an
    /// adjustment grades.
    #[error("adjustment clip {clip} cannot carry transition {transition:?}")]
    TransitionUnsupportedOnAdjustment { clip: ClipId, transition: String },
    /// AU4 §2.6: a clip gain envelope violates [`AutomationCurve::validate`].
    #[error("clip {clip} gain envelope is invalid: {reason}")]
    InvalidClipGainEnvelope { clip: ClipId, reason: String },
    /// AU4 §2.6: a track automation curve violates [`AutomationCurve::validate`].
    #[error("track {track} automation for {parameter:?} is invalid: {reason}")]
    InvalidTrackAutomation {
        track: TrackId,
        parameter: String,
        reason: String,
    },
    /// AU4 §2.6: a clip gain envelope value is outside the shared audio gain
    /// domain.
    #[error("clip {clip} gain envelope value {value} is outside the inclusive range -600..=120")]
    ClipGainEnvelopeOutOfRange { clip: ClipId, value: i64 },
    /// AU4 §2.6: a clip gain envelope key sits at or past the clip's duration.
    #[error(
        "automation keyframe {at} for clip {clip}'s gain envelope is outside its local range 0..{duration}"
    )]
    ClipGainEnvelopeKeyframeOutsideClip {
        clip: ClipId,
        at: TimeCode,
        duration: TimeCode,
    },
    /// AU4 §2.6: a track automation value is outside its parameter's range.
    #[error(
        "track {track} automation value {value} for {parameter:?} is outside its inclusive range"
    )]
    TrackAutomationOutOfRange {
        track: TrackId,
        parameter: String,
        value: i64,
    },
    /// AU4 §2.6: a track automation key sits at or past the project duration.
    #[error(
        "automation keyframe {at} for track {track} parameter {parameter:?} is outside project range 0..{duration}"
    )]
    TrackAutomationKeyframeOutsideProject {
        track: TrackId,
        parameter: String,
        at: TimeCode,
        duration: TimeCode,
    },
    /// AU4 §2.6: kept for hand-edited documents and for an agent that ignores
    /// the schema's inlined enum.
    #[error(
        "unknown track automation parameter {parameter:?}; expected gain_tenth_db or pan_percent"
    )]
    UnknownTrackAutomationParameter { parameter: String },
    /// AU4 §2.6: a bus fader automation key sits at or past the project duration.
    #[error(
        "automation keyframe {at} for audio bus {bus}'s fader is outside project range 0..{duration}"
    )]
    AudioBusGainKeyframeOutsideProject {
        bus: AudioBusId,
        at: TimeCode,
        duration: TimeCode,
    },
    /// AU4 §2.6: a master fader automation key sits at or past the project
    /// duration.
    #[error(
        "automation keyframe {at} for the audio master's fader is outside project range 0..{duration}"
    )]
    AudioMasterGainKeyframeOutsideProject { at: TimeCode, duration: TimeCode },
    #[error(
        "track mix gain on track {track} is {gain_tenth_db} tenth-dB, outside the inclusive range -600..=120"
    )]
    TrackMixGainOutOfRange { track: TrackId, gain_tenth_db: i32 },
    #[error(
        "track mix pan on track {track} is {pan_percent} percent, outside the inclusive range -100..=100"
    )]
    TrackMixPanOutOfRange { track: TrackId, pan_percent: i32 },
    #[error("track {0} has more than one mix entry")]
    DuplicateTrackMix(TrackId),
    #[error("track mix entries are not sorted by track id")]
    TrackMixUnsorted,
    #[error("clip speed must be an integer percentage in 10..=1000, got {0}")]
    ClipSpeedOutOfRange(u32),
    #[error("clip {0} has no playback speed; only media and composite shot clips do")]
    SpeedOnNonMediaClip(ClipId),
    #[error("time calculation overflowed")]
    TimeOverflow,
    #[error(transparent)]
    TimeMapping(#[from] TimeMappingError),
    #[error("clip {clip} cannot follow that clip: {reason}")]
    InvalidClipParent { clip: ClipId, reason: &'static str },
    #[error(
        "clip {clip} follows clip {parent}, which would no longer be on its timeline; clear the parent of clip {clip} first"
    )]
    MissingClipParent { clip: ClipId, parent: ClipId },
    #[error("a shape clip needs a video track, and track {0} is an audio track")]
    ShapeOnAudioTrack(TrackId),
    #[error("shape clip {0} has no sound")]
    ShapeClipHasNoAudio(ClipId),
    #[error("clip {0} is not a shape clip")]
    NotShapeClip(ClipId),
    #[error("audio clip {clip}: {reason}")]
    InvalidSampleAudio { clip: ClipId, reason: &'static str },
    #[error("clip {clip}: {reason}")]
    InvalidShape { clip: ClipId, reason: &'static str },
    #[error("a particle clip needs a video track, and track {0} is an audio track")]
    ParticleOnAudioTrack(TrackId),
    #[error("particle clip {0} has no sound")]
    ParticleClipHasNoAudio(ClipId),
    #[error("clip {clip}: {reason}")]
    InvalidParticle { clip: ClipId, reason: &'static str },
    #[error("Blender scene {scene}: {reason}")]
    InvalidBlenderScene {
        scene: crate::BlenderSceneId,
        reason: &'static str,
    },
    #[error("a project can hold at most 256 Blender scenes")]
    TooManyBlenderScenes,
    #[error("Blender scene {0} already exists")]
    DuplicateBlenderScene(crate::BlenderSceneId),
    #[error("Blender scene {0} does not exist")]
    UnknownBlenderScene(crate::BlenderSceneId),
    #[error("Blender scene {0} has changed since the update was prepared")]
    StaleBlenderScene(crate::BlenderSceneId),
    #[error("Blender scenes can only be changed from the main timeline")]
    BlenderSceneInComposite,
    #[error("model {0} does not exist")]
    UnknownModelAsset(ModelAssetId),
    #[error("model {0} already exists")]
    DuplicateModelAsset(ModelAssetId),
    #[error("model {0} duplicates a file already in the project")]
    DuplicateModelHash(ModelAssetId),
    #[error("model {model_asset}: {reason}")]
    InvalidModelAsset {
        model_asset: ModelAssetId,
        reason: &'static str,
    },
    #[error("model {model_asset} needs the animation {animation:?}")]
    ModelAnimationMissing {
        model_asset: ModelAssetId,
        animation: String,
    },
    #[error("clip {clip} needs model part {part:?}")]
    ModelPartMissing { clip: ClipId, part: String },
    #[error("clip {clip} needs model camera {key:?}")]
    ModelCameraMissing { clip: ClipId, key: String },
    #[error("clip {clip} still uses model {model_asset}")]
    ModelAssetInUse {
        model_asset: ModelAssetId,
        clip: ClipId,
    },
    #[error("model asset id space is exhausted")]
    ModelAssetIdExhausted,
    #[error("a model needs a video track, and track {0} is an audio track")]
    ModelOnAudioTrack(TrackId),
    #[error("model clip {0} has no sound")]
    ModelClipHasNoAudio(ClipId),
    #[error("clip {clip}: {reason}")]
    InvalidModel { clip: ClipId, reason: &'static str },
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum BatchError {
    #[error("edit plan must contain at least one operation")]
    Empty,
    #[error("edit plan operation {op_number} failed: {error}")]
    OperationFailed {
        /// One-based operation number as presented to users and agents.
        op_number: usize,
        #[source]
        error: OpError,
    },
}

impl BatchError {
    /// Report a failed step against the document before `previous` was applied.
    /// A matching effect ID alone cannot rule out removal and replacement.
    #[must_use]
    pub fn from_step_error(previous: &[Operation], mut error: OpError) -> Self {
        if let OpError::UnsupportedColorNodeDomain {
            clip,
            effect,
            disable_in,
            ..
        } = &mut error
            && disable_in.is_some()
            && !previous
                .iter()
                .all(|op| preserves_qualifier(op.edit(), *clip, *effect))
        {
            *disable_in = None;
        }
        Self::OperationFailed {
            op_number: previous.len() + 1,
            error,
        }
    }
}

fn preserves_qualifier(edit: &Operation, target_clip: ClipId, target_effect: EffectId) -> bool {
    match edit {
        Operation::SetEffectParam { clip, effect, .. }
        | Operation::SetEffectEnabled { clip, effect, .. }
        | Operation::SetEffectKeyframes { clip, effect, .. }
        | Operation::ClearEffectKeyframes { clip, effect, .. }
        | Operation::UpsertEffectKeyframe { clip, effect, .. }
        | Operation::RemoveEffectKeyframe { clip, effect, .. }
        | Operation::RemoveEffect { clip, effect } => {
            *clip != target_clip || *effect != target_effect
        }
        Operation::AddEffect { clip, effect } | Operation::InsertEffect { clip, effect, .. } => {
            *clip != target_clip || effect.id != target_effect
        }
        Operation::SetColorContext { .. }
        | Operation::AddMarker { .. }
        | Operation::RemoveMarker { .. }
        | Operation::MoveMarker { .. }
        | Operation::SetMarkerParam { .. } => true,
        _ => false,
    }
}

fn apply_unchecked(
    operation: &Operation,
    doc: &mut Document,
    cuts: &mut CompoundCuts,
) -> Result<(), OpError> {
    apply_edit_with_cuts(operation, doc, cuts)?;
    crate::motion_track::drop_dangling_links(doc);
    crate::composite::drop_missing_template_fields(doc);
    Ok(())
}

pub(crate) fn apply_edit(operation: &Operation, doc: &mut Document) -> Result<(), OpError> {
    apply_edit_with_cuts(operation, doc, &mut CompoundCuts::default())
}

#[allow(clippy::too_many_lines)]
fn apply_edit_with_cuts(
    operation: &Operation,
    doc: &mut Document,
    cuts: &mut CompoundCuts,
) -> Result<(), OpError> {
    match operation {
        Operation::SetMotionTrack { name, track } => {
            crate::motion_track::set(doc, name, track.as_deref())
        }
        Operation::AddAsset { asset } => add_asset(doc, asset.clone()),
        Operation::RelinkAsset {
            asset,
            candidate,
            allow_unverified_source,
        } => relink_asset(doc, *asset, candidate, *allow_unverified_source),
        Operation::SetAssetColorDescription {
            asset,
            color_description,
        } => set_asset_color_description(doc, *asset, color_description.clone()),
        Operation::SetColorContext { color_context } => {
            set_color_context(doc, color_context.clone())
        }
        Operation::UpsertBin { bin } => {
            upsert_bin(doc, bin.clone());
            Ok(())
        }
        Operation::RemoveBin { bin } => remove_bin(doc, *bin),
        Operation::SetAssetBin { asset, bin } => set_asset_bin(doc, *asset, *bin),
        Operation::UpsertStringOut { string_out } => {
            upsert_string_out(doc, string_out.clone());
            Ok(())
        }
        Operation::RemoveStringOut { string_out } => remove_string_out(doc, *string_out),
        Operation::UpsertSyncGroup { sync_group } => {
            upsert_sync_group(doc, sync_group.clone());
            Ok(())
        }
        Operation::RemoveSyncGroup { sync_group } => remove_sync_group(doc, *sync_group),
        Operation::UpsertAudioBus { bus } => upsert_audio_bus(doc, bus.clone()),
        Operation::RemoveAudioBus { bus } => remove_audio_bus(doc, *bus),
        Operation::SetAudioMaster { master } => set_audio_master(doc, master.clone()),
        Operation::SetPanLaw { law } => {
            doc.audio_mix.pan_law = *law;
            Ok(())
        }
        Operation::AddTrack { track } => add_track(doc, track.clone()),
        Operation::SwapTracks { track, other } => {
            let index = |id| {
                doc.tracks
                    .iter()
                    .position(|t| t.id == id)
                    .ok_or(OpError::MissingTrack(id))
            };
            let (from, to) = (index(*track)?, index(*other)?);
            doc.tracks.swap(from, to);
            Ok(())
        }
        Operation::RemoveTrack { track } => remove_track(doc, *track),
        Operation::SetTrackSyncLock { track, locked } => set_track_sync_lock(doc, *track, *locked),
        Operation::SetTrackMix {
            track,
            gain_tenth_db,
            pan_percent,
            mute,
            solo,
        } => set_track_mix(doc, *track, *gain_tenth_db, *pan_percent, *mute, *solo),
        Operation::SetTrackAutomation {
            track,
            parameter,
            curve,
        } => set_track_automation(doc, *track, parameter, curve.as_ref()),
        Operation::AddSampleAudio {
            track,
            asset,
            at,
            source,
            decoded_frames,
        } => sample::add(doc, *track, *asset, *at, source.clone(), *decoded_frames),
        Operation::EditSampleAudio { clip, edit } => sample::edit(doc, *clip, edit),
        Operation::AddClip {
            track,
            asset,
            at,
            source,
        } => add_clip(doc, *track, *asset, *at, source.clone()),
        Operation::AddTitle {
            track,
            at,
            duration,
            title,
        } => add_title(doc, *track, *at, *duration, title.clone()),
        Operation::AddFreezeFrame {
            track,
            at,
            duration,
            asset,
            source_frame,
        } => add_freeze_frame(doc, *track, *at, *duration, *asset, *source_frame),
        Operation::SplitClip { clip, at } => {
            split_clip(doc, *clip, *at, TitleEnds::Cut).map(|_| ())
        }
        Operation::TrimClip { clip, new_source } => trim_clip(doc, *clip, new_source.clone()),
        Operation::OverwriteMove { moves } => overwrite::apply(doc, moves, cuts),
        Operation::MoveClip { clip, to_track, to } => move_clip(doc, *clip, *to_track, *to),
        Operation::ThreePointEdit {
            track,
            asset,
            source_in,
            source_out,
            timeline_in,
            timeline_out,
            mode,
        } => three_point_edit(
            doc,
            cuts,
            *track,
            *asset,
            *source_in,
            *source_out,
            *timeline_in,
            *timeline_out,
            *mode,
        ),
        Operation::PatchedThreePointEdit {
            asset,
            source_in,
            source_out,
            timeline_in,
            timeline_out,
            mode,
            video_track,
            audio_track,
        } => patched_three_point_edit(
            doc,
            cuts,
            *asset,
            *source_in,
            *source_out,
            *timeline_in,
            *timeline_out,
            *mode,
            *video_track,
            *audio_track,
        ),
        Operation::SlipClip {
            clip,
            new_source_in,
        } => slip_clip(doc, *clip, *new_source_in),
        Operation::RollEdit {
            left_clip,
            right_clip,
            to,
        } => roll_edit(doc, *left_clip, *right_clip, *to),
        Operation::SlideClip { clip, to } => slide_clip(doc, *clip, *to),
        Operation::ReplaceClip {
            clip,
            asset,
            source,
        } => replace_clip(doc, *clip, *asset, source.clone(), false),
        Operation::FitToFill {
            clip,
            asset,
            source,
        } => replace_clip(doc, *clip, *asset, source.clone(), true),
        Operation::DeleteClip { clip } => delete_clip(doc, *clip),
        Operation::RippleDeleteClip { clip } => ripple_delete_clip(doc, *clip),
        Operation::RippleInsertGap {
            track,
            at,
            duration,
        } => ripple_insert_gap(doc, *track, *at, *duration),
        Operation::LinkClips { clips } => link_clips(doc, clips),
        Operation::UnlinkClips { clips } => unlink_clips(doc, clips),
        Operation::AddMarker { marker } => add_marker(doc, marker.clone()),
        Operation::RemoveMarker { marker } => remove_marker(doc, *marker),
        Operation::MoveMarker { marker, to } => move_marker(doc, *marker, *to),
        Operation::InsertEffect {
            clip,
            index,
            effect,
        } => insert_effect(doc, *clip, Some(*index), effect.clone()),
        Operation::ConvertLegacyLook {
            clip,
            effect,
            lut_asset,
            mix_basis_points,
        } => convert_legacy_look(doc, *clip, *effect, *lut_asset, *mix_basis_points),
        Operation::AddLutAsset { asset } => add_lut_asset(doc, asset.clone()),
        Operation::RemoveLutAsset { lut_asset } => remove_lut_asset(doc, *lut_asset),
        Operation::AddEffect { clip, effect } => add_effect(doc, *clip, effect.clone()),
        Operation::RemoveEffect { clip, effect } => remove_effect(doc, *clip, *effect),
        Operation::SetEffectParam {
            clip,
            effect,
            name,
            value,
        } => set_effect_param(doc, *clip, *effect, name, value.clone()),
        Operation::SetEffectKeyframes {
            clip,
            effect,
            name,
            curve,
        } => set_effect_keyframes(doc, *clip, *effect, name, curve.clone()),
        Operation::ClearEffectKeyframes { clip, effect, name } => {
            clear_effect_keyframes(doc, *clip, *effect, name)
        }
        Operation::UpsertEffectKeyframe {
            clip,
            effect,
            name,
            key,
        } => upsert_effect_keyframe(doc, *clip, *effect, name, *key),
        Operation::RemoveEffectKeyframe {
            clip,
            effect,
            name,
            at,
        } => remove_effect_keyframe(doc, *clip, *effect, name, *at),
        Operation::SetEffectEnabled {
            clip,
            effect,
            enabled,
        } => set_effect_enabled(doc, *clip, *effect, *enabled),
        Operation::SetClipEnabled { clip, enabled } => set_clip_enabled(doc, *clip, *enabled),
        Operation::SetClipEnabledCurve { clip, curve } => {
            set_clip_enabled_curve(doc, *clip, curve.as_ref())
        }
        Operation::CopyClipAttributes {
            from_clip,
            to_clip,
            names,
            include_keyframes,
        } => copy_clip_attributes(
            doc,
            *from_clip,
            *to_clip,
            names.as_deref(),
            *include_keyframes,
        ),
        Operation::SetTitleParam { clip, name, value } => {
            set_title_param(doc, *clip, name, value.clone())
        }
        Operation::SetTitleRevealCurve { clip, curve } => {
            set_title_reveal_curve(doc, *clip, curve.as_ref())
        }
        Operation::SetTitleAnimation { clip, animation } => {
            set_title_animation(doc, *clip, animation)
        }
        Operation::SetClipAudio {
            clip,
            gain_tenth_db,
            fade_in_frames,
            fade_out_frames,
        } => set_clip_audio(
            doc,
            *clip,
            *gain_tenth_db,
            *fade_in_frames,
            *fade_out_frames,
        ),
        Operation::SetClipGainEnvelope { clip, curve } => {
            set_clip_gain_envelope(doc, *clip, curve.as_ref())
        }
        Operation::AddTransition { clip, transition } => {
            add_transition(doc, *clip, transition.clone())
        }
        Operation::RemoveTransition { clip } => remove_transition(doc, *clip),
        Operation::SetMarkerParam {
            marker,
            name,
            value,
        } => set_marker_param(doc, *marker, name, value.clone()),
        Operation::SetClipSpeed {
            clip,
            speed_percent,
        } => set_clip_speed(doc, *clip, *speed_percent),
        Operation::SetClipBlendMode { clip, blend_mode } => {
            let (track_index, clip_index) = find_clip(doc, *clip)?;
            doc.tracks[track_index].clips[clip_index].blend_mode = *blend_mode;
            Ok(())
        }
        Operation::AddAdjustmentClip {
            track,
            timeline_start,
            duration,
            effects,
        } => add_generated_clip(
            doc,
            *track,
            *timeline_start,
            *duration,
            ClipContent::Adjustment,
            effects.clone(),
        ),
        Operation::AddSolidClip {
            track,
            timeline_start,
            duration,
            color,
        } => add_generated_clip(
            doc,
            *track,
            *timeline_start,
            *duration,
            ClipContent::Solid(*color),
            Vec::new(),
        ),
        Operation::SetSolidColor { clip, color } => {
            let (track_index, clip_index) = find_clip(doc, *clip)?;
            match &mut doc.tracks[track_index].clips[clip_index].content {
                ClipContent::Solid(existing) => {
                    *existing = *color;
                    Ok(())
                }
                _ => Err(OpError::SolidColorOnNonSolidClip(*clip)),
            }
        }
        Operation::SetClipTrackMatte { clip, matte } => crate::track_matte::set(doc, *clip, *matte),
        Operation::AddComposite { composite, name } => add_composite(doc, *composite, name),
        Operation::RenameComposite { composite, name } => rename_composite(doc, *composite, name),
        Operation::SetTemplateFields { composite, fields } => {
            set_template_fields(doc, *composite, fields)
        }
        Operation::RemoveComposite { composite } => remove_composite(doc, *composite),
        Operation::AddCompositeClip {
            track,
            composite,
            at,
            source,
        } => add_composite_clip(doc, *track, *composite, *at, source.clone()),
        Operation::MakeComposite {
            composite,
            name,
            clips,
        } => make_composite(doc, *composite, name, clips),
        Operation::BreakComposite { clips } => break_composite(doc, clips),
        Operation::InComposite {
            composite,
            operation,
        } => {
            if matches!(**operation, Operation::InComposite { .. }) {
                return Err(OpError::NestedInComposite);
            }
            if !doc.has_composite(*composite) {
                return Err(OpError::MissingComposite(*composite));
            }
            let previous = doc.enter(*composite)?;
            apply_unchecked(operation, doc, cuts)?;
            doc.recompute_duration()?;
            doc.enter(previous)?;
            Ok(())
        }
        Operation::PasteClips {
            mode,
            clips,
            remove,
        } => paste::apply(doc, *mode, clips, remove, cuts),
        Operation::SetProjectFormat {
            resolution,
            fps,
            keep_shapes,
        } => crate::project_format::set(doc, *resolution, *fps, *keep_shapes),
        Operation::SetClipTimeRemap { clip, remap } => remap::set(doc, *clip, remap),
        Operation::TrimRemappedClip { clip, start, end } => remap::trim(doc, *clip, *start, *end),
        Operation::SetClipParent {
            clip,
            parent,
            keep_at,
            offset,
        } => crate::parenting::set(doc, *clip, *parent, *keep_at, *offset),
        Operation::AddShapeClip {
            track,
            timeline_start,
            duration,
            shape,
            effects,
        } => add_generated_clip(
            doc,
            *track,
            *timeline_start,
            *duration,
            ClipContent::Shape(*shape),
            crate::shape::starting_effects(effects.clone())?,
        ),
        Operation::SetShapeKind { clip, shape } => {
            let (track_index, clip_index) = find_clip(doc, *clip)?;
            crate::shape::set_kind(&mut doc.tracks[track_index].clips[clip_index], *shape)
        }
        Operation::SetBlenderScene {
            scene,
            previous_sha256,
        } => doc.set_blender_scene(scene, previous_sha256.as_deref()),
        Operation::AddModelAsset { asset } => {
            doc.model_assets.push(asset.clone());
            Ok(())
        }
        Operation::UpdateModelAsset { asset } => doc.update_model_asset(asset),
        Operation::RemoveModelAsset { model_asset } => doc.remove_model_asset(*model_asset),
        Operation::AddModelClip {
            model_asset,
            track,
            timeline_start,
            duration,
            effects,
        } => add_generated_clip(
            doc,
            *track,
            *timeline_start,
            *duration,
            ClipContent::Model((*model_asset).into()),
            crate::model_look::starting_effects(effects.clone())?,
        ),
        Operation::SetModelScreen { clip, screen } => {
            let model = model_clip_mut(doc, *clip)?;
            *model = ModelClip::assigned(model.asset(), model.camera(), screen.as_ref());
            Ok(())
        }
        Operation::SetModelCamera { clip, camera } => {
            let model = model_clip_mut(doc, *clip)?;
            *model = ModelClip::assigned(model.asset(), camera.as_ref(), model.screen());
            Ok(())
        }
        Operation::AddParticleClip {
            track,
            timeline_start,
            duration,
            preset,
            effects,
        } => add_generated_clip(
            doc,
            *track,
            *timeline_start,
            *duration,
            ClipContent::Particles(*preset),
            crate::particles::starting_effects(*preset, effects.clone())?,
        ),
    }
}

/// MO2 R8: the creation checks generated clips share, in the contract's
/// order. Effects, overlap and the adjustment support table are the
/// candidate document's validation, so no path can skip them.
fn add_generated_clip(
    doc: &mut Document,
    track_id: TrackId,
    timeline_start: TimeCode,
    duration: TimeCode,
    content: ClipContent,
    effects: Vec<Effect>,
) -> Result<(), OpError> {
    let track_index = doc
        .tracks
        .iter()
        .position(|track| track.id == track_id)
        .ok_or(OpError::MissingTrack(track_id))?;
    effects.iter().try_for_each(check_new_effect)?;
    if timeline_start < TimeCode::ZERO {
        return Err(OpError::NegativeTimelinePosition(timeline_start));
    }
    if duration <= TimeCode::ZERO {
        return Err(OpError::InvalidSourceRange {
            start: 0,
            end: duration.0,
        });
    }
    timeline_start
        .checked_add(duration)
        .ok_or(OpError::TimeOverflow)?;
    if doc.tracks[track_index].kind != TrackKind::Video {
        return Err(match content {
            ClipContent::Adjustment => OpError::AdjustmentOnAudioTrack(track_id),
            ClipContent::Shape(_) => OpError::ShapeOnAudioTrack(track_id),
            ClipContent::Model(_) => OpError::ModelOnAudioTrack(track_id),
            ClipContent::Particles(_) => OpError::ParticleOnAudioTrack(track_id),
            _ => OpError::SolidOnAudioTrack(track_id),
        });
    }
    let clip_id = doc.next_clip_id()?;
    doc.tracks[track_index].clips.push(Clip {
        enabled: true,
        enabled_curve: None,
        id: clip_id,
        asset: AssetId::default(),
        source_range: TimeCode::ZERO..duration,
        blend_mode: match content {
            ClipContent::Particles(preset) => preset.blend_mode(),
            _ => BlendMode::Normal,
        },
        content,
        timeline_start,
        effects,
        transition_in: None,
        link: None,
        picture_only: false,
        audio_gain_tenth_db: 0,
        audio_fade_in_frames: TimeCode::ZERO,
        audio_fade_out_frames: TimeCode::ZERO,
        speed_percent: 100,
        audio_gain_curve: None,
        track_matte: None,
        parent: None,
        time_remap: None,
    });
    doc.tracks[track_index]
        .clips
        .sort_by_key(Clip::placement_key);
    Ok(())
}

fn add_track(doc: &mut Document, track: Track) -> Result<(), OpError> {
    if doc.every_track().any(|existing| existing.id == track.id) {
        return Err(OpError::DuplicateTrack(track.id));
    }
    if !track.clips.is_empty() {
        return Err(OpError::NewTrackNotEmpty(track.id));
    }
    doc.tracks.push(track);
    Ok(())
}

fn remove_track(doc: &mut Document, track_id: TrackId) -> Result<(), OpError> {
    let index = doc
        .tracks
        .iter()
        .position(|track| track.id == track_id)
        .ok_or(OpError::MissingTrack(track_id))?;
    crate::track_matte::check_unused(doc.timeline(), track_id)?;
    doc.tracks.remove(index);
    for bus in &mut doc.audio_mix.buses {
        bus.tracks.retain(|track| *track != track_id);
        bus.ducking_sidechain_tracks
            .retain(|track| *track != track_id);
    }
    doc.audio_mix.buses.retain(|bus| !bus.tracks.is_empty());
    doc.audio_mix.tracks.retain(|entry| entry.track != track_id);
    Ok(())
}

fn set_track_sync_lock(doc: &mut Document, track_id: TrackId, locked: bool) -> Result<(), OpError> {
    let track = doc
        .tracks
        .iter_mut()
        .find(|track| track.id == track_id)
        .ok_or(OpError::MissingTrack(track_id))?;
    track.sync_lock = locked;
    Ok(())
}

/// Replace one track's mix state (AU1 §2.3). A neutral result removes the entry.
///
/// AU4 §2.5 rule 32: the operation carries five scalars and no curve, so the
/// stored entry's `gain_curve` and `pan_curve` are **merged** into the fresh
/// entry *before* validation and *before* `is_neutral`. Without the merge one
/// nudge of a fader on an automated track silently drops both rides, and the
/// `retain` arm additionally deletes the entry whenever the five scalars are
/// neutral.
fn set_track_mix(
    doc: &mut Document,
    track_id: TrackId,
    gain_tenth_db: i32,
    pan_percent: i32,
    mute: bool,
    solo: bool,
) -> Result<(), OpError> {
    if !doc.tracks.iter().any(|track| track.id == track_id) {
        return Err(OpError::MissingTrack(track_id));
    }
    let stored = doc.audio_mix.track(track_id);
    let entry = TrackMix {
        track: track_id,
        gain_tenth_db,
        pan_percent,
        gain_curve: stored.gain_curve,
        pan_curve: stored.pan_curve,
        mute,
        solo,
    };
    store_track_mix(doc, entry)
}

/// AU4 §2.5: replace or clear one track's gain or pan automation.
///
/// Rule 32a: shares [`set_track_mix`]'s entry lifecycle, so clearing the last
/// curve on an otherwise neutral track leaves the document byte-identical to
/// one that never carried it.
fn set_track_automation(
    doc: &mut Document,
    track_id: TrackId,
    parameter: &str,
    curve: Option<&AutomationCurve>,
) -> Result<(), OpError> {
    if !doc.tracks.iter().any(|track| track.id == track_id) {
        return Err(OpError::MissingTrack(track_id));
    }
    if !TRACK_AUTOMATION_PARAMETERS.contains(&parameter) {
        return Err(OpError::UnknownTrackAutomationParameter {
            parameter: parameter.to_owned(),
        });
    }
    let mut entry = doc.audio_mix.track(track_id);
    if parameter == TRACK_AUTOMATION_PARAMETERS[0] {
        entry.gain_curve = curve.cloned();
    } else {
        entry.pan_curve = curve.cloned();
    }
    store_track_mix(doc, entry)
}

/// Validate one whole `TrackMix` entry and apply the AU1 §2.3 / AU4 §2.5
/// rule 32a lifecycle: remove when neutral, otherwise insert or replace and
/// re-sort by track.
fn store_track_mix(doc: &mut Document, entry: TrackMix) -> Result<(), OpError> {
    let track_id = entry.track;
    validate_track_mix_values(&entry)?;
    validate_track_mix_automation(&entry, doc.duration)?;
    if entry.is_neutral() {
        doc.audio_mix
            .tracks
            .retain(|stored| stored.track != track_id);
        return Ok(());
    }
    match doc
        .audio_mix
        .tracks
        .iter_mut()
        .find(|stored| stored.track == track_id)
    {
        Some(stored) => *stored = entry,
        None => doc.audio_mix.tracks.push(entry),
    }
    doc.audio_mix.tracks.sort_by_key(|stored| stored.track);
    Ok(())
}

/// AU4 §2.6 rule 37: validate one track entry's two curves, in order —
/// structure, then value range, then the project bound.
fn validate_track_mix_automation(entry: &TrackMix, duration: TimeCode) -> Result<(), OpError> {
    for (parameter, curve, min, max) in [
        (
            TRACK_AUTOMATION_PARAMETERS[0],
            entry.gain_curve.as_ref(),
            i64::from(TRACK_MIX_GAIN_MIN),
            i64::from(TRACK_MIX_GAIN_MAX),
        ),
        (
            TRACK_AUTOMATION_PARAMETERS[1],
            entry.pan_curve.as_ref(),
            i64::from(TRACK_MIX_PAN_MIN),
            i64::from(TRACK_MIX_PAN_MAX),
        ),
    ] {
        let Some(curve) = curve else { continue };
        curve
            .validate()
            .map_err(|error| OpError::InvalidTrackAutomation {
                track: entry.track,
                parameter: parameter.to_owned(),
                reason: error.to_string(),
            })?;
        for keyframe in &curve.keyframes {
            if !(min..=max).contains(&keyframe.value) {
                return Err(OpError::TrackAutomationOutOfRange {
                    track: entry.track,
                    parameter: parameter.to_owned(),
                    value: keyframe.value,
                });
            }
            if !project_frame_in_range(keyframe.at, duration) {
                return Err(OpError::TrackAutomationKeyframeOutsideProject {
                    track: entry.track,
                    parameter: parameter.to_owned(),
                    at: keyframe.at,
                    duration,
                });
            }
        }
    }
    Ok(())
}

/// AU4 §2.3 rule 17 / §2.6 rule 37.3: the relaxed project-frame bound.
///
/// A one-key constant curve on an empty timeline is a legal document, so
/// deleting the only clip of an automated project succeeds instead of being
/// rejected.
fn project_frame_in_range(at: TimeCode, duration: TimeCode) -> bool {
    at < duration || (duration <= TimeCode::ZERO && at == TimeCode::ZERO)
}

/// AU4 §2.6 rule 37: validate one clip gain envelope, in order — structure,
/// then value range, then the clip-local bound.
fn validate_clip_gain_curve(
    clip: ClipId,
    curve: &AutomationCurve,
    clip_duration: TimeCode,
) -> Result<(), OpError> {
    curve
        .validate()
        .map_err(|error| OpError::InvalidClipGainEnvelope {
            clip,
            reason: error.to_string(),
        })?;
    let floor = i64::from(crate::CLIP_GAIN_MIN);
    let ceiling = i64::from(crate::CLIP_GAIN_MAX);
    for keyframe in &curve.keyframes {
        if !(floor..=ceiling).contains(&keyframe.value) {
            return Err(OpError::ClipGainEnvelopeOutOfRange {
                clip,
                value: keyframe.value,
            });
        }
        if keyframe.at >= clip_duration {
            return Err(OpError::ClipGainEnvelopeKeyframeOutsideClip {
                clip,
                at: keyframe.at,
                duration: clip_duration,
            });
        }
    }
    Ok(())
}

/// AU4 §2.5: replace or clear one clip's gain envelope.
fn set_clip_gain_envelope(
    doc: &mut Document,
    clip_id: ClipId,
    curve: Option<&AutomationCurve>,
) -> Result<(), OpError> {
    let (track_index, clip_index) = find_clip(doc, clip_id)?;
    let clip = &doc.tracks[track_index].clips[clip_index];
    // Rule 31: matched arm for arm against `set_clip_audio`.
    match clip.content {
        ClipContent::Title(_) => return Err(OpError::TitleClipHasNoAudio(clip_id)),
        ClipContent::Freeze(_) => return Err(OpError::FreezeClipHasNoAudio(clip_id)),
        ClipContent::Adjustment => return Err(OpError::AdjustmentClipHasNoAudio(clip_id)),
        ClipContent::Solid(_) => return Err(OpError::SolidClipHasNoAudio(clip_id)),
        ClipContent::Shape(_) => return Err(OpError::ShapeClipHasNoAudio(clip_id)),
        ClipContent::Model(_) => return Err(OpError::ModelClipHasNoAudio(clip_id)),
        ClipContent::Particles(_) => return Err(OpError::ParticleClipHasNoAudio(clip_id)),
        ClipContent::Media if clip.picture_only => {
            return Err(OpError::PictureOnlyClipHasNoAudio(clip_id));
        }
        ClipContent::Media | ClipContent::SampleAudio(_) | ClipContent::Composite(_) => {}
    }
    let clip_duration = doc.clip_duration(clip)?;
    if let Some(curve) = curve {
        validate_clip_gain_curve(clip_id, curve, clip_duration)?;
    }
    doc.tracks[track_index].clips[clip_index].audio_gain_curve = curve.cloned().map(Box::new);
    Ok(())
}

fn validate_track_mix_values(entry: &TrackMix) -> Result<(), OpError> {
    if !(TRACK_MIX_GAIN_MIN..=TRACK_MIX_GAIN_MAX).contains(&entry.gain_tenth_db) {
        return Err(OpError::TrackMixGainOutOfRange {
            track: entry.track,
            gain_tenth_db: entry.gain_tenth_db,
        });
    }
    if !(TRACK_MIX_PAN_MIN..=TRACK_MIX_PAN_MAX).contains(&entry.pan_percent) {
        return Err(OpError::TrackMixPanOutOfRange {
            track: entry.track,
            pan_percent: entry.pan_percent,
        });
    }
    Ok(())
}

fn add_asset(doc: &mut Document, asset: MediaAsset) -> Result<(), OpError> {
    if doc.asset(asset.id).is_some() {
        return Err(OpError::DuplicateAsset(asset.id));
    }
    // IN1 §4.4 rule 26: `assumed_from` is visible in the `add_asset` input
    // schema, so an agent that supplied one and then "reverted" into it would
    // set an arbitrary description through the guard's byte-equality case. The
    // check lives here and not in `validate_asset`, which also runs on load,
    // where a saved project with a live assumption legitimately carries it.
    if asset.assumed_from.is_some() {
        return Err(OpError::AssumedFromNotSuppliable { asset: asset.id });
    }
    // The same door, one field over (core review pass-2 S1): `color_description`
    // is in that schema too, and §4.3 rule 12 has just added `AgentAssumption`
    // to it, so an added asset could arrive claiming Kinewright assumed its
    // colour when Kinewright did nothing of the sort. That is an attribution lie
    // the QC report and the Media panel read as evidence, and it is the entry
    // point to B1's absorbing state. The variant is reused deliberately: both
    // refusals say the same thing — the colour recovery writes this, an add
    // never supplies it — and `OpError` stays at 154 variants, the count
    // §4.4 rule 26 pins (§4.6 rule 36 is about `Operation`, not `OpError`).
    if asset.color_description.provenance == ColorProvenance::AgentAssumption {
        return Err(OpError::AssumedFromNotSuppliable { asset: asset.id });
    }
    if asset.remote_locator.is_some() {
        return Err(OpError::InvalidImportRecord(
            "a new asset cannot supply a preserved remote locator",
        ));
    }
    validate_asset(&asset)?;
    doc.media_pool.push(asset);
    Ok(())
}

fn has_estimated_metadata(doc: &Document, asset: &MediaAsset) -> bool {
    !asset.source_fingerprint.is_verified()
        && doc
            .imported_from
            .iter()
            .any(|record| record.estimated_asset(asset.id))
}

fn relink_asset(
    doc: &mut Document,
    asset_id: AssetId,
    candidate: &RelinkCandidate,
    allow_unverified_source: bool,
) -> Result<(), OpError> {
    let index = doc
        .media_pool
        .iter()
        .position(|asset| asset.id == asset_id)
        .ok_or(OpError::MissingAsset(asset_id))?;
    if candidate.path.as_os_str().is_empty() {
        return Err(OpError::EmptyRelinkCandidatePath { asset: asset_id });
    }
    validate_source_fingerprint(asset_id, &candidate.fingerprint)?;
    if !candidate.fingerprint.is_verified() {
        return Err(OpError::UnverifiedRelinkCandidate { asset: asset_id });
    }

    let current = &doc.media_pool[index];
    let estimated = has_estimated_metadata(doc, current);
    if !estimated && current.kind != candidate.kind {
        return Err(OpError::RelinkMetadataMismatch {
            asset: asset_id,
            field: "kind",
            expected: format!("{:?}", current.kind),
            actual: format!("{:?}", candidate.kind),
        });
    }
    if current.fps != candidate.fps {
        return Err(OpError::RelinkMetadataMismatch {
            asset: asset_id,
            field: "fps",
            expected: format!("{}/{}", current.fps.numerator(), current.fps.denominator()),
            actual: format!(
                "{}/{}",
                candidate.fps.numerator(),
                candidate.fps.denominator()
            ),
        });
    }
    if !estimated && current.duration != candidate.duration {
        return Err(OpError::RelinkMetadataMismatch {
            asset: asset_id,
            field: "duration",
            expected: current.duration.to_string(),
            actual: candidate.duration.to_string(),
        });
    }
    if !estimated && current.resolution != candidate.resolution {
        return Err(OpError::RelinkMetadataMismatch {
            asset: asset_id,
            field: "resolution",
            expected: format!("{:?}", current.resolution),
            actual: format!("{:?}", candidate.resolution),
        });
    }

    if current.source_fingerprint.is_verified() {
        if current.source_fingerprint != candidate.fingerprint {
            return Err(OpError::RelinkFingerprintMismatch { asset: asset_id });
        }
    } else if let Some(clip) = doc
        .every_clip()
        .find(|clip| clip.asset == asset_id && clip.sample_audio().is_some())
    {
        return Err(crate::sample_audio::invalid(
            clip.id,
            "relinking this recording requires a matching fingerprint",
        ));
    } else if !allow_unverified_source {
        return Err(OpError::RelinkRequiresExplicitUnverifiedSource { asset: asset_id });
    }

    if estimated {
        validate_estimated_relink(doc, asset_id, candidate)?;
        let asset = &mut doc.media_pool[index];
        asset.path.clone_from(&candidate.path);
        asset.remote_locator = None;
        asset.source_fingerprint.clone_from(&candidate.fingerprint);
        asset.kind = candidate.kind;
        asset.duration = candidate.duration;
        asset.resolution = candidate.resolution;
        return remap::refresh_sources_of(doc, asset_id);
    }

    let before = clip_durations_for_asset(doc, asset_id)?;
    doc.media_pool[index].path.clone_from(&candidate.path);
    doc.media_pool[index]
        .source_fingerprint
        .clone_from(&candidate.fingerprint);
    for (track_index, clip_index, previous) in before {
        let clip = doc.tracks[track_index].clips[clip_index].clone();
        if doc.clip_duration(&clip)? == previous {
            continue;
        }
        survive_clip_edit(doc, track_index, clip_index, TimeCode::ZERO)?;
    }
    Ok(())
}

fn validate_estimated_relink(
    doc: &Document,
    asset: AssetId,
    candidate: &RelinkCandidate,
) -> Result<(), OpError> {
    for track in doc.every_track() {
        for clip in track
            .clips
            .iter()
            .filter(|clip| clip.asset == asset && clip.content.references_asset())
        {
            if !candidate.kind.supports(track.kind) {
                return Err(OpError::RelinkMetadataMismatch {
                    asset,
                    field: "kind",
                    expected: format!("compatible with {:?} track", track.kind),
                    actual: format!("{:?}", candidate.kind),
                });
            }
            let end = match &clip.content {
                ClipContent::Freeze(freeze) => TimeCode(freeze.source_frame.0.saturating_add(1)),
                _ => clip.source_range.end,
            };
            if end > candidate.duration {
                return Err(OpError::SourceOutOfBounds {
                    asset,
                    end,
                    duration: candidate.duration,
                });
            }
        }
    }
    Ok(())
}

/// Every media clip bound to `asset`, with its project duration before a
/// relink rewrites the asset record.
fn clip_durations_for_asset(
    doc: &Document,
    asset: AssetId,
) -> Result<Vec<(usize, usize, TimeCode)>, OpError> {
    let mut durations = Vec::new();
    for (track_index, track) in doc.tracks.iter().enumerate() {
        for (clip_index, clip) in track.clips.iter().enumerate() {
            if clip.asset == asset && clip.content.is_media() {
                durations.push((track_index, clip_index, doc.clip_duration(clip)?));
            }
        }
    }
    Ok(durations)
}

fn set_asset_color_description(
    doc: &mut Document,
    asset_id: AssetId,
    color_description: ColorDescription,
) -> Result<(), OpError> {
    let index = doc
        .media_pool
        .iter()
        .position(|asset| asset.id == asset_id)
        .ok_or(OpError::MissingAsset(asset_id))?;
    validate_color_description(&color_description)?;
    // IN1 §4.4 rule 21: the ordering is normative — `validate_color_description`
    // first, then the three-way admission, then the zero-confidence check.
    // Putting the admission first is what lets a revert to a legitimately
    // zero-confidence probed description succeed instead of stranding the
    // asset; every explicit actor override is still refused at zero.
    let current = &doc.media_pool[index];
    let is_actor = matches!(
        color_description.provenance,
        ColorProvenance::UserOverride | ColorProvenance::AgentAssumption
    );
    let is_revert = current.assumed_from.as_ref() == Some(&color_description);
    if !is_actor && !is_revert {
        return Err(OpError::InvalidColorOverrideProvenance {
            asset: asset_id,
            actual: color_description.provenance,
        });
    }
    if is_actor && color_description.confidence_basis_points == 0 {
        return Err(OpError::ZeroConfidenceColorOverride { asset: asset_id });
    }
    // The revert is tested first, and the order is load-bearing: a write can be
    // both an actor write and a revert, because the recorded bytes may
    // themselves carry `AgentAssumption` provenance. The old order let the
    // assumption arm win in that case, so `assumed_from` was never cleared and
    // the asset entered an absorbing state — clearing it afterwards would need
    // a write whose bytes equal the recorded description *and* whose provenance
    // is not `AgentAssumption`, which byte-equality makes impossible (core
    // review pass-2 B1's three-step reproduction; IN1 §4.4 rule 24 erratum).
    // Otherwise `assumed_from` is recorded only when it is `None`, so a second
    // assumption can never overwrite the first probed truth and a user override
    // applied over an assumption leaves the revert reachable (IN1 §4.4 rule 25).
    if is_revert {
        doc.media_pool[index].assumed_from = None;
    } else if color_description.provenance == ColorProvenance::AgentAssumption
        && doc.media_pool[index].assumed_from.is_none()
    {
        doc.media_pool[index].assumed_from = Some(doc.media_pool[index].color_description.clone());
    }
    doc.media_pool[index].color_description = color_description;
    Ok(())
}

fn set_color_context(doc: &mut Document, color_context: ColorContext) -> Result<(), OpError> {
    for description in [
        &color_context.working,
        &color_context.monitoring,
        &color_context.delivery,
    ] {
        validate_color_description(description)?;
    }
    doc.color_context = color_context;
    Ok(())
}

fn upsert_bin(doc: &mut Document, bin: MediaBin) {
    if let Some(index) = doc
        .catalog
        .bins
        .iter()
        .position(|existing| existing.id == bin.id)
    {
        doc.catalog.bins[index] = bin;
    } else {
        doc.catalog.bins.push(bin);
    }
    doc.catalog.bins.sort_by_key(|bin| bin.id);
}

fn remove_bin(doc: &mut Document, bin_id: BinId) -> Result<(), OpError> {
    if doc
        .catalog
        .bins
        .iter()
        .any(|bin| bin.parent == Some(bin_id))
    {
        return Err(OpError::BinHasChildren(bin_id));
    }
    let index = doc
        .catalog
        .bins
        .iter()
        .position(|bin| bin.id == bin_id)
        .ok_or(OpError::MissingBin(bin_id))?;
    doc.catalog.bins.remove(index);
    Ok(())
}

fn set_asset_bin(
    doc: &mut Document,
    asset_id: AssetId,
    destination: Option<BinId>,
) -> Result<(), OpError> {
    if doc.asset(asset_id).is_none() {
        return Err(OpError::MissingAsset(asset_id));
    }
    if destination.is_some_and(|id| !doc.catalog.bins.iter().any(|bin| bin.id == id)) {
        return Err(OpError::MissingBin(destination.expect("checked as some")));
    }
    for bin in &mut doc.catalog.bins {
        bin.assets.retain(|asset| *asset != asset_id);
        if Some(bin.id) == destination {
            bin.assets.push(asset_id);
            bin.assets.sort_unstable();
        }
    }
    Ok(())
}

fn upsert_string_out(doc: &mut Document, string_out: StringOut) {
    if let Some(index) = doc
        .catalog
        .string_outs
        .iter()
        .position(|existing| existing.id == string_out.id)
    {
        doc.catalog.string_outs[index] = string_out;
    } else {
        doc.catalog.string_outs.push(string_out);
    }
    doc.catalog
        .string_outs
        .sort_by_key(|string_out| string_out.id);
}

fn remove_string_out(doc: &mut Document, id: StringOutId) -> Result<(), OpError> {
    let index = doc
        .catalog
        .string_outs
        .iter()
        .position(|string_out| string_out.id == id)
        .ok_or(OpError::MissingStringOut(id))?;
    doc.catalog.string_outs.remove(index);
    Ok(())
}

fn upsert_sync_group(doc: &mut Document, sync_group: SyncGroup) {
    if let Some(index) = doc
        .catalog
        .sync_groups
        .iter()
        .position(|existing| existing.id == sync_group.id)
    {
        doc.catalog.sync_groups[index] = sync_group;
    } else {
        doc.catalog.sync_groups.push(sync_group);
    }
    doc.catalog.sync_groups.sort_by_key(|group| group.id);
}

fn remove_sync_group(doc: &mut Document, id: SyncGroupId) -> Result<(), OpError> {
    let index = doc
        .catalog
        .sync_groups
        .iter()
        .position(|group| group.id == id)
        .ok_or(OpError::MissingSyncGroup(id))?;
    doc.catalog.sync_groups.remove(index);
    Ok(())
}

fn upsert_audio_bus(doc: &mut Document, bus: AudioBus) -> Result<(), OpError> {
    validate_audio_bus(doc.timeline(), &bus)?;
    if let Some(index) = doc
        .audio_mix
        .buses
        .iter()
        .position(|existing| existing.id == bus.id)
    {
        doc.audio_mix.buses[index] = bus;
    } else {
        doc.audio_mix.buses.push(bus);
    }
    doc.audio_mix.buses.sort_by_key(|bus| bus.id);
    Ok(())
}

/// Replace the whole master chain (AU2 §5.2).
///
/// A neutral master is stored as the default, so a document that only ever set
/// neutral serializes byte-identically to one that never touched the master.
fn set_audio_master(doc: &mut Document, master: AudioMaster) -> Result<(), OpError> {
    validate_audio_master(doc.timeline(), &master)?;
    doc.audio_mix.master = master;
    Ok(())
}

fn remove_audio_bus(doc: &mut Document, id: AudioBusId) -> Result<(), OpError> {
    let index = doc
        .audio_mix
        .buses
        .iter()
        .position(|bus| bus.id == id)
        .ok_or(OpError::MissingAudioBus(id))?;
    doc.audio_mix.buses.remove(index);
    Ok(())
}

fn add_clip(
    doc: &mut Document,
    track_id: TrackId,
    asset_id: AssetId,
    at: TimeCode,
    source: std::ops::Range<TimeCode>,
) -> Result<(), OpError> {
    if at < TimeCode::ZERO {
        return Err(OpError::NegativeTimelinePosition(at));
    }
    let asset = doc.asset(asset_id).ok_or(OpError::MissingAsset(asset_id))?;
    // MO1 R9: a Media range over a still is invalid — stills enter via
    // `AddFreezeFrame` as `Freeze { source_frame: 0 }`, never here.
    if asset.kind == crate::MediaKind::Image {
        return Err(OpError::InvalidSourceRange {
            start: source.start.0,
            end: source.end.0,
        });
    }
    validate_source_range(asset, &source)?;
    let track_index = doc
        .tracks
        .iter()
        .position(|track| track.id == track_id)
        .ok_or(OpError::MissingTrack(track_id))?;
    validate_track_compatibility(asset, &doc.tracks[track_index])?;

    let clip = Clip {
        enabled: true,
        enabled_curve: None,
        id: doc.next_clip_id()?,
        asset: asset_id,
        source_range: source,
        content: ClipContent::Media,
        timeline_start: at,
        effects: Vec::new(),
        transition_in: None,
        link: None,
        picture_only: false,
        audio_gain_tenth_db: 0,
        audio_fade_in_frames: TimeCode::ZERO,
        audio_fade_out_frames: TimeCode::ZERO,
        speed_percent: 100,
        audio_gain_curve: None,
        blend_mode: BlendMode::Normal,
        track_matte: None,
        parent: None,
        time_remap: None,
    };
    doc.tracks[track_index].clips.push(clip);
    doc.tracks[track_index]
        .clips
        .sort_by_key(Clip::placement_key);
    Ok(())
}

fn add_title(
    doc: &mut Document,
    track_id: TrackId,
    at: TimeCode,
    duration: TimeCode,
    title: Title,
) -> Result<(), OpError> {
    if at < TimeCode::ZERO {
        return Err(OpError::NegativeTimelinePosition(at));
    }
    if duration <= TimeCode::ZERO {
        return Err(OpError::InvalidTitleDuration(duration));
    }
    let track_index = doc
        .tracks
        .iter()
        .position(|track| track.id == track_id)
        .ok_or(OpError::MissingTrack(track_id))?;
    if doc.tracks[track_index].kind != TrackKind::Video {
        return Err(OpError::TitleOnAudioTrack(track_id));
    }
    let clip_id = doc.next_clip_id()?;
    validate_title(clip_id, &title, duration)?;
    doc.tracks[track_index].clips.push(Clip {
        enabled: true,
        enabled_curve: None,
        id: clip_id,
        asset: AssetId::default(),
        source_range: TimeCode::ZERO..duration,
        content: ClipContent::Title(title),
        timeline_start: at,
        effects: Vec::new(),
        transition_in: None,
        link: None,
        picture_only: false,
        audio_gain_tenth_db: 0,
        audio_fade_in_frames: TimeCode::ZERO,
        audio_fade_out_frames: TimeCode::ZERO,
        speed_percent: 100,
        audio_gain_curve: None,
        blend_mode: BlendMode::Normal,
        track_matte: None,
        parent: None,
        time_remap: None,
    });
    doc.tracks[track_index]
        .clips
        .sort_by_key(Clip::placement_key);
    Ok(())
}

fn add_freeze_frame(
    doc: &mut Document,
    track_id: TrackId,
    at: TimeCode,
    duration: TimeCode,
    asset_id: AssetId,
    source_frame: TimeCode,
) -> Result<(), OpError> {
    if at < TimeCode::ZERO {
        return Err(OpError::NegativeTimelinePosition(at));
    }
    if duration <= TimeCode::ZERO {
        return Err(OpError::InvalidFreezeDuration(duration));
    }
    let track_index = doc
        .tracks
        .iter()
        .position(|track| track.id == track_id)
        .ok_or(OpError::MissingTrack(track_id))?;
    if doc.tracks[track_index].kind != TrackKind::Video {
        return Err(OpError::FreezeOnAudioTrack(track_id));
    }
    let asset = doc.asset(asset_id).ok_or(OpError::MissingAsset(asset_id))?;
    validate_track_compatibility(asset, &doc.tracks[track_index])?;
    validate_freeze_source_frame(asset, source_frame)?;
    let clip_id = doc.next_clip_id()?;
    doc.tracks[track_index].clips.push(Clip {
        enabled: true,
        enabled_curve: None,
        id: clip_id,
        asset: asset_id,
        source_range: TimeCode::ZERO..duration,
        content: ClipContent::Freeze(FreezeFrame { source_frame }),
        timeline_start: at,
        effects: Vec::new(),
        transition_in: None,
        link: None,
        picture_only: false,
        audio_gain_tenth_db: 0,
        audio_fade_in_frames: TimeCode::ZERO,
        audio_fade_out_frames: TimeCode::ZERO,
        speed_percent: 100,
        audio_gain_curve: None,
        blend_mode: BlendMode::Normal,
        track_matte: None,
        parent: None,
        time_remap: None,
    });
    doc.tracks[track_index]
        .clips
        .sort_by_key(Clip::placement_key);
    Ok(())
}

fn split_clip(
    doc: &mut Document,
    clip_id: ClipId,
    at: TimeCode,
    ends: TitleEnds,
) -> Result<ClipId, OpError> {
    split_clip_beside(doc, clip_id, at, &HashSet::new(), ends)
}

/// The same while the clips in `pasted` are being put on the tracks.
fn split_clip_beside(
    doc: &mut Document,
    clip_id: ClipId,
    at: TimeCode,
    pasted: &HashSet<ClipId>,
    ends: TitleEnds,
) -> Result<ClipId, OpError> {
    let (track_index, clip_index) = find_clip(doc, clip_id)?;
    let original = doc.tracks[track_index].clips[clip_index].clone();
    let end = doc.clip_end(&original)?;
    if at <= original.timeline_start || at >= end {
        return Err(OpError::SplitOutsideClip { clip: clip_id, at });
    }

    let offset = at
        .checked_sub(original.timeline_start)
        .ok_or(OpError::TimeOverflow)?;
    let whole = doc.clip_duration(&original)?;
    let source_split = if let Some(source) = doc.clip_source(&original)? {
        match crate::clip_time_map(source.fps, &original).map_err(OpError::TimeMapping)? {
            // Both halves keep the curve, and their ranges follow from it.
            ClipTimeMap::Remap(_) => None,
            ClipTimeMap::Constant(effective) => {
                let playing = original.content.composite().and_then(|_| {
                    playing_boundary(&original.source_range, offset, effective, doc.fps)
                });
                let split = playing.or_else(|| {
                    find_source_boundary(original.source_range.clone(), offset, effective, doc.fps)
                });
                Some(split.ok_or(OpError::UnrepresentableSplit { clip: clip_id, at })?)
            }
        }
    } else {
        let split = original.source_range.start.checked_add(offset);
        Some(split.ok_or(OpError::TimeOverflow)?)
    };
    let new_id = doc.next_clip_id()?;

    let left = &mut doc.tracks[track_index].clips[clip_index];
    let mut right = original;
    if let Some(source_split) = source_split {
        left.source_range.end = source_split;
        right.source_range.start = source_split;
    }
    remap::set_length(left, offset);
    remap::set_length(
        &mut right,
        end.checked_sub(at).ok_or(OpError::TimeOverflow)?,
    );
    for part in [left, &mut right] {
        for effect in &mut part.effects {
            for curve in effect
                .keyframes
                .values_mut()
                .chain(&mut effect.enabled_curve)
            {
                curve.motion = None;
            }
        }
    }
    right.id = new_id;
    right.timeline_start = at;
    right.transition_in = None;
    if let ClipContent::Title(title) = &mut doc.tracks[track_index].clips[clip_index].content {
        let parts = title.divided_by_a_cut();
        *parts.fade_in_frames = (*parts.fade_in_frames).min(offset);
        *parts.fade_out_frames = TimeCode::ZERO;
        ends.apply(title, TimeCode::ZERO, TimeCode(end.0 - at.0), whole);
    }
    if let ClipContent::Title(title) = &mut right.content {
        let right_duration = end.checked_sub(at).ok_or(OpError::TimeOverflow)?;
        let parts = title.divided_by_a_cut();
        *parts.fade_in_frames = TimeCode::ZERO;
        *parts.fade_out_frames = (*parts.fade_out_frames).min(right_duration);
        ends.apply(title, offset, TimeCode::ZERO, whole);
    }
    doc.tracks[track_index].clips[clip_index].audio_fade_out_frames = TimeCode::ZERO;
    right.audio_fade_in_frames = TimeCode::ZERO;
    let right_duration = doc.clip_duration(&right)?;
    rebase_clip_automation(&mut right, offset, right_duration);
    clamp_clip_audio_fades(&mut right, right_duration);
    doc.tracks[track_index].clips.push(right);
    doc.tracks[track_index]
        .clips
        .sort_by_key(Clip::placement_key);
    let left_index = doc.tracks[track_index]
        .clips
        .iter()
        .position(|clip| clip.id == clip_id)
        .ok_or(OpError::MissingClip(clip_id))?;
    survive_clip_edit(doc, track_index, left_index, TimeCode::ZERO)?;
    let (track_index, right_index) = find_clip(doc, new_id)?;
    remap::refresh_source(doc, track_index, right_index)?;
    crate::parenting::after_split(doc, clip_id, new_id, at, pasted);
    Ok(new_id)
}

fn trim_clip(
    doc: &mut Document,
    clip_id: ClipId,
    new_source: std::ops::Range<TimeCode>,
) -> Result<(), OpError> {
    let (track_index, clip_index) = find_clip(doc, clip_id)?;
    let original = doc.tracks[track_index].clips[clip_index].clone();
    let source_fps = match doc.clip_source(&original)? {
        Some(source) => {
            match crate::clip_time_map(source.fps, &original).map_err(OpError::TimeMapping)? {
                ClipTimeMap::Constant(rate) => rate,
                ClipTimeMap::Remap(_) => {
                    return Err(crate::time_remap::refused(
                        &original,
                        "it has a speed curve; use trim_remapped_clip",
                    ));
                }
            }
        }
        None => doc.fps,
    };
    validate_clip_range(doc, &original, &new_source)?;
    let shifted_start = match new_source.start.cmp(&original.source_range.start) {
        std::cmp::Ordering::Greater => {
            let offset = map_source_range_to_project(
                original.source_range.start..new_source.start,
                source_fps,
                doc.fps,
            )?;
            original
                .timeline_start
                .checked_add(offset)
                .ok_or(OpError::TimeOverflow)?
        }
        std::cmp::Ordering::Less => {
            let offset = map_source_range_to_project(
                new_source.start..original.source_range.start,
                source_fps,
                doc.fps,
            )?;
            original
                .timeline_start
                .checked_sub(offset)
                .ok_or(OpError::TimeOverflow)?
        }
        std::cmp::Ordering::Equal => original.timeline_start,
    };
    if shifted_start < TimeCode::ZERO {
        return Err(OpError::NegativeTimelinePosition(shifted_start));
    }
    let duration = new_source
        .end
        .checked_sub(new_source.start)
        .ok_or(OpError::TimeOverflow)?;
    let start_moved = new_source.start != original.source_range.start;
    let end_moved = new_source.end != original.source_range.end;
    doc.tracks[track_index].clips[clip_index].timeline_start = shifted_start;
    doc.tracks[track_index].clips[clip_index].source_range = new_source;
    if let ClipContent::Title(title) = &mut doc.tracks[track_index].clips[clip_index].content {
        title.fade_in_frames = title.fade_in_frames.min(duration);
        title.fade_out_frames = title.fade_out_frames.min(duration);
    }
    let delta_local = TimeCode(shifted_start.0 - original.timeline_start.0);
    survive_clip_edit(doc, track_index, clip_index, delta_local)?;
    edges::moved(doc, clip_id, start_moved, end_moved)
}

fn move_clip(
    doc: &mut Document,
    clip_id: ClipId,
    target_track_id: TrackId,
    to: TimeCode,
) -> Result<(), OpError> {
    if to < TimeCode::ZERO {
        return Err(OpError::NegativeTimelinePosition(to));
    }
    let (source_track_index, clip_index) = find_clip(doc, clip_id)?;
    let target_track_index = doc
        .tracks
        .iter()
        .position(|track| track.id == target_track_id)
        .ok_or(OpError::MissingTrack(target_track_id))?;
    match &doc.tracks[source_track_index].clips[clip_index].content {
        ClipContent::SampleAudio(_) => {
            return Err(crate::sample_audio::invalid(
                clip_id,
                "move this recording in samples",
            ));
        }
        ClipContent::Media => {
            let asset_id = doc.tracks[source_track_index].clips[clip_index].asset;
            let asset = doc.asset(asset_id).ok_or(OpError::MissingAsset(asset_id))?;
            validate_track_compatibility(asset, &doc.tracks[target_track_index])?;
        }
        ClipContent::Title(_) => {
            if doc.tracks[target_track_index].kind != TrackKind::Video {
                return Err(OpError::TitleOnAudioTrack(target_track_id));
            }
        }
        ClipContent::Freeze(_) => {
            if doc.tracks[target_track_index].kind != TrackKind::Video {
                return Err(OpError::FreezeOnAudioTrack(target_track_id));
            }
        }
        ClipContent::Adjustment => {
            if doc.tracks[target_track_index].kind != TrackKind::Video {
                return Err(OpError::AdjustmentOnAudioTrack(target_track_id));
            }
        }
        ClipContent::Solid(_) => {
            if doc.tracks[target_track_index].kind != TrackKind::Video {
                return Err(OpError::SolidOnAudioTrack(target_track_id));
            }
        }
        ClipContent::Shape(_) => {
            if doc.tracks[target_track_index].kind != TrackKind::Video {
                return Err(OpError::ShapeOnAudioTrack(target_track_id));
            }
        }
        ClipContent::Particles(_) => {
            if doc.tracks[target_track_index].kind != TrackKind::Video {
                return Err(OpError::ParticleOnAudioTrack(target_track_id));
            }
        }
        ClipContent::Model(_) => {
            if doc.tracks[target_track_index].kind != TrackKind::Video {
                return Err(OpError::ModelOnAudioTrack(target_track_id));
            }
        }
        // A shot has both a picture and sound, so either kind of track fits.
        ClipContent::Composite(_) => {}
    }

    let mut clip = doc.tracks[source_track_index].clips.remove(clip_index);
    clip.timeline_start = to;
    // On an audio track the sound is all there is of it.
    clip.picture_only &= doc.tracks[target_track_index].kind == TrackKind::Video;
    if doc.tracks[target_track_index].kind != TrackKind::Video {
        clip.track_matte = None;
        clip.parent = None;
    }
    let changed_kind = doc.tracks[source_track_index].kind != doc.tracks[target_track_index].kind;
    let link = clip.link;
    doc.tracks[target_track_index].clips.push(clip);
    if changed_kind && let Some(link) = link {
        separate_linked_sound(doc, link);
    }
    doc.tracks[target_track_index]
        .clips
        .sort_by_key(Clip::placement_key);
    Ok(())
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn three_point_edit(
    doc: &mut Document,
    cuts: &mut CompoundCuts,
    track_id: TrackId,
    asset_id: AssetId,
    source_in: Option<TimeCode>,
    source_out: Option<TimeCode>,
    timeline_in: Option<TimeCode>,
    timeline_out: Option<TimeCode>,
    mode: ThreePointMode,
) -> Result<(), OpError> {
    validate_three_point_selection(source_in, source_out, timeline_in, timeline_out)?;
    let asset = doc
        .asset(asset_id)
        .ok_or(OpError::MissingAsset(asset_id))?
        .clone();
    let track = doc
        .tracks
        .iter()
        .find(|track| track.id == track_id)
        .ok_or(OpError::MissingTrack(track_id))?;
    validate_track_compatibility(&asset, track)?;

    let (source, timeline) = derive_three_point_ranges(
        doc.fps,
        &asset,
        source_in,
        source_out,
        timeline_in,
        timeline_out,
    )?;
    let duration = timeline_duration(&timeline)?;

    match mode {
        ThreePointMode::Insert => {
            let straddling = doc
                .tracks
                .iter()
                .filter(|track| track.id == track_id || track.sync_lock)
                .filter_map(|track| {
                    track.clips.iter().find_map(|clip| {
                        let end = doc.clip_end(clip).ok()?;
                        (clip.timeline_start < timeline.start && timeline.start < end)
                            .then_some(clip.id)
                    })
                })
                .collect::<Vec<_>>();
            for clip in straddling {
                cuts.split(
                    clip,
                    split_clip(doc, clip, timeline.start, TitleEnds::Restart)?,
                );
            }
            ripple_insert_gap(doc, track_id, timeline.start, duration)?;
        }
        ThreePointMode::Overwrite => {
            clear_track_range_with_cuts(doc, cuts, track_id, timeline.clone(), TitleEnds::Restart)?;
            // The new clip may take the id of one that is gone.
            crate::parenting::validate(doc.timeline())?;
        }
    }
    add_clip(doc, track_id, asset_id, timeline.start, source)
}

fn validate_three_point_selection(
    source_in: Option<TimeCode>,
    source_out: Option<TimeCode>,
    timeline_in: Option<TimeCode>,
    timeline_out: Option<TimeCode>,
) -> Result<(), OpError> {
    let marks = [source_in, source_out, timeline_in, timeline_out]
        .into_iter()
        .flatten()
        .count();
    if marks == 3 {
        Ok(())
    } else {
        Err(OpError::InvalidThreePointSelection)
    }
}

#[allow(clippy::too_many_arguments)]
fn derive_three_point_ranges(
    fps: crate::Rational,
    asset: &MediaAsset,
    source_in: Option<TimeCode>,
    source_out: Option<TimeCode>,
    timeline_in: Option<TimeCode>,
    timeline_out: Option<TimeCode>,
) -> Result<(std::ops::Range<TimeCode>, std::ops::Range<TimeCode>), OpError> {
    let (source, timeline) = match (source_in, source_out, timeline_in, timeline_out) {
        (Some(source_in), Some(source_out), Some(timeline_in), None) => {
            let source = source_in..source_out;
            validate_source_range(asset, &source)?;
            let duration = map_source_range_to_project(source.clone(), asset.fps, fps)?;
            let timeline_out = timeline_in
                .checked_add(duration)
                .ok_or(OpError::TimeOverflow)?;
            (source, timeline_in..timeline_out)
        }
        (Some(source_in), Some(source_out), None, Some(timeline_out)) => {
            let source = source_in..source_out;
            validate_source_range(asset, &source)?;
            let duration = map_source_range_to_project(source.clone(), asset.fps, fps)?;
            let timeline_in = timeline_out
                .checked_sub(duration)
                .ok_or(OpError::TimeOverflow)?;
            (source, timeline_in..timeline_out)
        }
        (Some(source_in), None, Some(timeline_in), Some(timeline_out)) => {
            validate_timeline_range(timeline_in, timeline_out)?;
            let duration = timeline_out
                .checked_sub(timeline_in)
                .ok_or(OpError::TimeOverflow)?;
            let source_out = source_end_for_project_duration(
                source_in,
                asset.duration,
                asset.fps,
                fps,
                duration,
            )
            .ok_or(OpError::InvalidThreePointSource {
                start: source_in,
                end: asset.duration,
            })?;
            (source_in..source_out, timeline_in..timeline_out)
        }
        (None, Some(source_out), Some(timeline_in), Some(timeline_out)) => {
            validate_timeline_range(timeline_in, timeline_out)?;
            let duration = timeline_out
                .checked_sub(timeline_in)
                .ok_or(OpError::TimeOverflow)?;
            let source_in = source_start_for_project_duration(
                TimeCode::ZERO,
                source_out,
                asset.fps,
                fps,
                duration,
            )
            .ok_or(OpError::InvalidThreePointSource {
                start: TimeCode::ZERO,
                end: source_out,
            })?;
            (source_in..source_out, timeline_in..timeline_out)
        }
        _ => return Err(OpError::InvalidThreePointSelection),
    };
    validate_source_range(asset, &source)?;
    validate_timeline_range(timeline.start, timeline.end)?;
    let duration = timeline_duration(&timeline)?;
    let mapped = map_source_range_to_project(source.clone(), asset.fps, fps)?;
    if mapped != duration {
        return Err(OpError::InvalidThreePointSource {
            start: source.start,
            end: source.end,
        });
    }
    Ok((source, timeline))
}

fn timeline_duration(range: &std::ops::Range<TimeCode>) -> Result<TimeCode, OpError> {
    range
        .end
        .checked_sub(range.start)
        .ok_or(OpError::TimeOverflow)
}

#[allow(clippy::too_many_arguments)]
fn patched_three_point_edit(
    doc: &mut Document,
    cuts: &mut CompoundCuts,
    asset_id: AssetId,
    source_in: Option<TimeCode>,
    source_out: Option<TimeCode>,
    timeline_in: Option<TimeCode>,
    timeline_out: Option<TimeCode>,
    mode: ThreePointMode,
    video_track: Option<TrackId>,
    audio_track: Option<TrackId>,
) -> Result<(), OpError> {
    validate_three_point_selection(source_in, source_out, timeline_in, timeline_out)?;
    let asset = doc
        .asset(asset_id)
        .ok_or(OpError::MissingAsset(asset_id))?
        .clone();
    let target_tracks = validate_source_patch_routes(doc, &asset, video_track, audio_track)?;
    let (source, timeline) = derive_three_point_ranges(
        doc.fps,
        &asset,
        source_in,
        source_out,
        timeline_in,
        timeline_out,
    )?;
    let duration = timeline_duration(&timeline)?;

    match mode {
        ThreePointMode::Insert => {
            let target_set = target_tracks.iter().copied().collect::<HashSet<_>>();
            let straddling = doc
                .tracks
                .iter()
                .filter(|track| target_set.contains(&track.id) || track.sync_lock)
                .filter_map(|track| {
                    track.clips.iter().find_map(|clip| {
                        let end = doc.clip_end(clip).ok()?;
                        (clip.timeline_start < timeline.start && timeline.start < end)
                            .then_some(clip.id)
                    })
                })
                .collect::<Vec<_>>();
            for clip in straddling {
                cuts.split(
                    clip,
                    split_clip(doc, clip, timeline.start, TitleEnds::Restart)?,
                );
            }
            ripple_insert_gap_for_tracks(doc, &target_tracks, timeline.start, duration)?;
        }
        ThreePointMode::Overwrite => {
            for track_id in &target_tracks {
                clear_track_range_with_cuts(
                    doc,
                    cuts,
                    *track_id,
                    timeline.clone(),
                    TitleEnds::Restart,
                )?;
            }
            // A new clip may take the id of one that is gone.
            crate::parenting::validate(doc.timeline())?;
        }
    }

    let mut clip_ids = Vec::with_capacity(target_tracks.len());
    for track_id in target_tracks {
        let clip_id = doc.next_clip_id()?;
        add_clip(doc, track_id, asset_id, timeline.start, source.clone())?;
        clip_ids.push(clip_id);
    }
    if clip_ids.len() == 2 {
        link_clips(doc, &clip_ids)?;
    } else if audio_track.is_none()
        && (asset.kind.supports(TrackKind::Audio) || has_estimated_metadata(doc, &asset))
    {
        // A video-only patch leaves out any audio, even if an offline source
        // first reveals that audio on relink. A known silent source needs no flag.
        for id in clip_ids {
            let (track, clip) = find_clip(doc, id)?;
            doc.tracks[track].clips[clip].picture_only = true;
        }
    }
    Ok(())
}

fn validate_source_patch_routes(
    doc: &Document,
    asset: &MediaAsset,
    video_track: Option<TrackId>,
    audio_track: Option<TrackId>,
) -> Result<Vec<TrackId>, OpError> {
    let mut routes = Vec::with_capacity(2);
    let mut seen = HashSet::new();
    for (component, expected, track_id) in [
        ("video", TrackKind::Video, video_track),
        ("audio", TrackKind::Audio, audio_track),
    ]
    .into_iter()
    .filter_map(|(component, expected, track_id)| {
        track_id.map(|track_id| (component, expected, track_id))
    }) {
        if !seen.insert(track_id) {
            return Err(OpError::DuplicateSourcePatchTrack(track_id));
        }
        let track = doc
            .tracks
            .iter()
            .find(|track| track.id == track_id)
            .ok_or(OpError::MissingTrack(track_id))?;
        if track.kind != expected {
            return Err(OpError::InvalidSourcePatchRouteKind {
                component,
                expected,
                actual: track.kind,
                track_id,
            });
        }
        validate_track_compatibility(asset, track)?;
        routes.push(track_id);
    }
    if routes.is_empty() {
        return Err(OpError::EmptySourcePatch);
    }
    Ok(routes)
}

fn validate_timeline_range(start: TimeCode, end: TimeCode) -> Result<(), OpError> {
    if start < TimeCode::ZERO || end <= start {
        return Err(OpError::InvalidThreePointTimeline { start, end });
    }
    Ok(())
}

pub(crate) fn clear_track_range(
    doc: &mut Document,
    track_id: TrackId,
    range: std::ops::Range<TimeCode>,
    ends: TitleEnds,
) -> Result<(), OpError> {
    clear_track_range_with_cuts(doc, &mut CompoundCuts::default(), track_id, range, ends)
}

fn clear_track_range_with_cuts(
    doc: &mut Document,
    cuts: &mut CompoundCuts,
    track_id: TrackId,
    range: std::ops::Range<TimeCode>,
    ends: TitleEnds,
) -> Result<(), OpError> {
    for boundary in [range.end, range.start] {
        let candidate = doc
            .tracks
            .iter()
            .find(|track| track.id == track_id)
            .ok_or(OpError::MissingTrack(track_id))?
            .clips
            .iter()
            .find_map(|clip| {
                let end = doc.clip_end(clip).ok()?;
                (clip.timeline_start < boundary && boundary < end).then_some(clip.id)
            });
        if let Some(clip) = candidate {
            cuts.split(clip, split_clip(doc, clip, boundary, ends)?);
        }
    }

    let remove = doc
        .tracks
        .iter()
        .find(|track| track.id == track_id)
        .ok_or(OpError::MissingTrack(track_id))?
        .clips
        .iter()
        .filter_map(|clip| {
            let end = doc.clip_end(clip).ok()?;
            (clip.timeline_start >= range.start && end <= range.end).then_some(clip.id)
        })
        .collect::<HashSet<_>>();
    cuts.remove(&remove);
    delete_clips(doc, &remove, &HashSet::new());
    crate::motion_track::drop_dangling_links(doc);
    crate::composite::drop_missing_template_fields(doc);
    Ok(())
}

fn slip_clip(doc: &mut Document, clip_id: ClipId, new_source_in: TimeCode) -> Result<(), OpError> {
    let (track_index, clip_index) = find_clip(doc, clip_id)?;
    let clip = &doc.tracks[track_index].clips[clip_index];
    if clip.content.is_span() {
        return Err(OpError::EditorialRequiresMedia(clip_id));
    }
    // A curve's range can stop at the end of the source, so only the slipped
    // curve tells what it needs.
    if clip.time_remap.is_some() {
        remap::slip(
            &mut doc.tracks[track_index].clips[clip_index],
            new_source_in,
        )?;
        return remap::refresh_source(doc, track_index, clip_index);
    }
    let span = clip
        .source_range
        .end
        .checked_sub(clip.source_range.start)
        .ok_or(OpError::TimeOverflow)?;
    let mut new_source_out = new_source_in
        .checked_add(span)
        .ok_or(OpError::TimeOverflow)?;
    validate_clip_range(doc, clip, &(new_source_in..new_source_out))?;
    // The same number of source frames can round to another length from another
    // start. Slipping a shot never changes how long it is on the timeline; a
    // recording's result stays as it was, for the histories already saved.
    let duration = doc.clip_duration(clip)?;
    let mut slipped = clip.clone();
    slipped.source_range = new_source_in..new_source_out;
    if clip.content.composite().is_some() && doc.clip_duration(&slipped)? != duration {
        new_source_out = resized_source_end(doc, &slipped, duration)?.ok_or(
            OpError::UnrepresentableEditBoundary {
                clip: clip_id,
                at: clip.timeline_start,
            },
        )?;
        validate_clip_range(doc, clip, &(new_source_in..new_source_out))?;
    }
    doc.tracks[track_index].clips[clip_index].source_range = new_source_in..new_source_out;
    let new_duration = doc.clip_duration(&doc.tracks[track_index].clips[clip_index])?;
    if new_duration != duration {
        refit_motion(
            clip_id,
            &mut doc.tracks[track_index].clips[clip_index].effects,
            new_duration,
        )?;
    }
    Ok(())
}

fn roll_edit(
    doc: &mut Document,
    left_id: ClipId,
    right_id: ClipId,
    to: TimeCode,
) -> Result<(), OpError> {
    let (track_index, left_index) = find_clip(doc, left_id)?;
    let (right_track_index, right_index) = find_clip(doc, right_id)?;
    if track_index != right_track_index || right_index != left_index + 1 {
        return Err(OpError::ClipsNotAdjacent {
            left: left_id,
            right: right_id,
        });
    }
    let left = doc.tracks[track_index].clips[left_index].clone();
    let right = doc.tracks[track_index].clips[right_index].clone();
    // MO1 R9: Media, Title, and Freeze all roll — spans move in project
    // frames below, so no `require_media` gate remains here.
    let left_end = doc.clip_end(&left)?;
    let right_end = doc.clip_end(&right)?;
    if left_end != right.timeline_start || to <= left.timeline_start || to >= right_end {
        return Err(OpError::ClipsNotAdjacent {
            left: left_id,
            right: right_id,
        });
    }

    let left_duration = to
        .checked_sub(left.timeline_start)
        .ok_or(OpError::TimeOverflow)?;
    let left_source_out = resized_source_end(doc, &left, left_duration)?.ok_or(
        OpError::UnrepresentableEditBoundary {
            clip: left_id,
            at: to,
        },
    )?;

    let right_duration = right_end.checked_sub(to).ok_or(OpError::TimeOverflow)?;
    let right_source_in = match doc.clip_source(&right)? {
        Some(source) => resized_source_start(&right, source.fps, doc.fps, right_duration)?,
        None if matches!(right.content, ClipContent::Model(_)) => right
            .source_range
            .end
            .checked_sub(right_duration)
            .filter(|start| *start >= TimeCode::ZERO),
        // MO1 R9: spans have no earlier source and must stay non-negative,
        // so the origin never moves — the window resizes around it below.
        None => Some(right.source_range.start),
    }
    .ok_or(OpError::UnrepresentableEditBoundary {
        clip: right_id,
        at: to,
    })?;
    if right.content.is_span() && !matches!(right.content, ClipContent::Model(_)) {
        let span_end = right
            .source_range
            .start
            .checked_add(right_duration)
            .filter(|end| *end > right.source_range.start)
            .ok_or(OpError::UnrepresentableEditBoundary {
                clip: right_id,
                at: to,
            })?;
        doc.tracks[track_index].clips[right_index].source_range.end = span_end;
    }

    remap::set_length(
        &mut doc.tracks[track_index].clips[left_index],
        left_duration,
    );
    remap::set_length(
        &mut doc.tracks[track_index].clips[right_index],
        right_duration,
    );
    doc.tracks[track_index].clips[left_index].source_range.end = left_source_out;
    doc.tracks[track_index].clips[right_index]
        .source_range
        .start = right_source_in;
    doc.tracks[track_index].clips[right_index].timeline_start = to;
    survive_clip_edit(doc, track_index, left_index, TimeCode::ZERO)?;
    let right_delta = TimeCode(to.0 - right.timeline_start.0);
    survive_clip_edit(doc, track_index, right_index, right_delta)?;
    if to != right.timeline_start {
        edges::moved(doc, left_id, false, true)?;
        edges::moved(doc, right_id, true, false)?;
    }
    Ok(())
}

fn slide_clip(doc: &mut Document, clip_id: ClipId, to: TimeCode) -> Result<(), OpError> {
    let (track_index, clip_index) = find_clip(doc, clip_id)?;
    let track_len = doc.tracks[track_index].clips.len();
    if clip_index == 0 || clip_index + 1 >= track_len {
        return Err(OpError::SlideRequiresNeighbors { clip: clip_id });
    }
    let left = doc.tracks[track_index].clips[clip_index - 1].clone();
    let middle = doc.tracks[track_index].clips[clip_index].clone();
    let right = doc.tracks[track_index].clips[clip_index + 1].clone();
    // MO1 R9: Media, Title, and Freeze all slide — the neighbours resize in
    // project frames below and the middle only moves its window, so no
    // `require_media` gate remains here.
    let left_end = doc.clip_end(&left)?;
    let middle_duration = doc.clip_duration(&middle)?;
    let middle_end = doc.clip_end(&middle)?;
    let right_end = doc.clip_end(&right)?;
    let new_end = to
        .checked_add(middle_duration)
        .ok_or(OpError::TimeOverflow)?;
    if left_end != middle.timeline_start
        || middle_end != right.timeline_start
        || to <= left.timeline_start
        || new_end >= right_end
    {
        return Err(OpError::SlideRequiresNeighbors { clip: clip_id });
    }

    let left_duration = to
        .checked_sub(left.timeline_start)
        .ok_or(OpError::TimeOverflow)?;
    let left_source_out = resized_source_end(doc, &left, left_duration)?.ok_or(
        OpError::UnrepresentableEditBoundary {
            clip: left.id,
            at: to,
        },
    )?;

    let right_duration = right_end
        .checked_sub(new_end)
        .ok_or(OpError::TimeOverflow)?;
    let right_source_in = match doc.clip_source(&right)? {
        Some(source) => resized_source_start(&right, source.fps, doc.fps, right_duration)?,
        None => right.source_range.end.checked_sub(right_duration),
    }
    .ok_or(OpError::UnrepresentableEditBoundary {
        clip: right.id,
        at: new_end,
    })?;

    remap::set_length(
        &mut doc.tracks[track_index].clips[clip_index - 1],
        left_duration,
    );
    remap::set_length(
        &mut doc.tracks[track_index].clips[clip_index + 1],
        right_duration,
    );
    doc.tracks[track_index].clips[clip_index - 1]
        .source_range
        .end = left_source_out;
    doc.tracks[track_index].clips[clip_index].timeline_start = to;
    doc.tracks[track_index].clips[clip_index + 1]
        .source_range
        .start = right_source_in;
    doc.tracks[track_index].clips[clip_index + 1].timeline_start = new_end;
    survive_clip_edit(doc, track_index, clip_index - 1, TimeCode::ZERO)?;
    let right_delta = TimeCode(to.0 - middle.timeline_start.0);
    survive_clip_edit(doc, track_index, clip_index + 1, right_delta)?;
    if to != middle.timeline_start {
        edges::moved(doc, left.id, false, true)?;
        edges::moved(doc, right.id, true, false)?;
    }
    Ok(())
}

fn replace_clip(
    doc: &mut Document,
    clip_id: ClipId,
    asset_id: AssetId,
    source: std::ops::Range<TimeCode>,
    fit_to_fill: bool,
) -> Result<(), OpError> {
    let (track_index, clip_index) = find_clip(doc, clip_id)?;
    let original = doc.tracks[track_index].clips[clip_index].clone();
    require_media(&original)?;
    let required = doc.clip_duration(&original)?;
    let asset = doc.asset(asset_id).ok_or(OpError::MissingAsset(asset_id))?;
    validate_source_range(asset, &source)?;
    validate_track_compatibility(asset, &doc.tracks[track_index])?;

    let speed_percent = if fit_to_fill {
        let real_time_duration = map_source_range_to_project(source.clone(), asset.fps, doc.fps)?.0;
        let ideal_speed = real_time_duration
            .checked_mul(100)
            .and_then(|value| value.checked_add(required.0 / 2))
            .and_then(|value| value.checked_div(required.0))
            .and_then(|value| u32::try_from(value).ok())
            .ok_or(OpError::TimeOverflow)?;
        (CLIP_SPEED_MIN_PERCENT..=CLIP_SPEED_MAX_PERCENT)
            .filter_map(|speed| {
                let effective = crate::speed_scaled_fps(asset.fps, speed).ok()?;
                let duration =
                    map_source_range_to_project(source.clone(), effective, doc.fps).ok()?;
                (duration == required).then_some(speed)
            })
            .min_by_key(|speed| speed.abs_diff(ideal_speed))
            .ok_or(OpError::FitToFillUnrepresentable { clip: clip_id })?
    } else {
        let actual = map_source_range_to_project(source.clone(), asset.fps, doc.fps)?;
        if actual != required {
            return Err(OpError::ReplacementDurationMismatch {
                clip: clip_id,
                required,
                actual,
            });
        }
        100
    };

    // Another camera of a synced set changes the picture. A shot that was
    // silent stays so, or its own microphone would join the one underneath.
    let stays_silent = !doc.clip_plays_media(&original)
        && (asset.kind.supports(TrackKind::Audio) || has_estimated_metadata(doc, asset))
        && doc.catalog.sync_groups.iter().any(|group| {
            let holds = |id| group.members.iter().any(|member| member.asset == id);
            holds(original.asset) && holds(asset_id)
        });
    let clip = &mut doc.tracks[track_index].clips[clip_index];
    clip.picture_only |= stays_silent;
    clip.asset = asset_id;
    clip.source_range = source;
    clip.content = ClipContent::Media;
    clip.speed_percent = speed_percent;
    clip.time_remap = None;
    if let Some(link) = clip.link {
        separate_linked_sound(doc, link);
    }
    Ok(())
}

fn refit_motion(clip: ClipId, effects: &mut [Effect], duration: TimeCode) -> Result<(), OpError> {
    for effect in effects {
        for (name, curve) in effect
            .keyframes
            .iter_mut()
            .map(|(n, c)| (n.as_str(), c))
            .chain(
                effect
                    .enabled_curve
                    .iter_mut()
                    .map(|c| (ENABLED_CURVE_NAME, c)),
            )
        {
            curve
                .refit_motion(duration)
                .map_err(|reason| OpError::InvalidEffectAutomation {
                    effect: effect.name.clone(),
                    name: name.to_owned(),
                    reason: format!("{reason} Keep clip {clip} longer or choose Detach on this channel in the Inspector."),
                })?;
        }
    }
    Ok(())
}

fn rebase_clip_automation(clip: &mut Clip, delta_local: TimeCode, new_duration: TimeCode) {
    if let Some(curve) = clip.audio_gain_curve.as_deref_mut() {
        *curve = crate::rebase_clip_curve(curve, delta_local, new_duration);
    }
    for effect in &mut clip.effects {
        for curve in effect
            .keyframes
            .values_mut()
            .chain(&mut effect.enabled_curve)
        {
            if curve.motion.is_none() {
                *curve = crate::rebase_clip_curve_keep_outside(curve, delta_local);
            }
        }
    }
    if let Some(curve) = &clip.enabled_curve {
        clip.enabled_curve = Some(Box::new(crate::rebase_clip_curve_keep_outside(
            curve,
            delta_local,
        )));
    }
    remap::rebase(clip, delta_local);
    if let ClipContent::Title(title) = &mut clip.content {
        let parts = title.divided_by_a_cut();
        let words = parts.words_revealed_curve.as_deref_mut();
        let spacing = parts.lettering.as_deref_mut();
        let spacing = spacing.and_then(|lettering| lettering.spacing_curve.as_mut());
        for curve in words.into_iter().chain(spacing) {
            *curve = crate::rebase_clip_curve_keep_outside(curve, delta_local);
        }
    }
}

/// AU4 §2.4 rule 26.1: clamp a clip's audio fades against its new **project**
/// duration, reducing the fade-out first and then the fade-in if the sum still
/// exceeds it.
///
/// Deliberately not the title clamp beside it (`trim_clip`): the title clamp's
/// local `duration` is in **source** frames, which the §2.4 preamble says is
/// not `new_duration`. The two coincide for Title and Freeze clips and diverge
/// for a Media clip.
fn clamp_clip_audio_fades(clip: &mut Clip, new_duration: TimeCode) {
    let duration = new_duration.0.max(0);
    let mut fade_in = clip.audio_fade_in_frames.0.clamp(0, duration);
    let mut fade_out = clip.audio_fade_out_frames.0.clamp(0, duration);
    if fade_in.saturating_add(fade_out) > duration {
        fade_out = duration - fade_in;
        if fade_in.saturating_add(fade_out) > duration {
            fade_in = duration - fade_out;
        }
    }
    clip.audio_fade_in_frames = TimeCode(fade_in);
    clip.audio_fade_out_frames = TimeCode(fade_out);
}

/// AU4 §2.4: rebase one clip in place and clamp its fades, reading the clip's
/// post-rewrite project duration back out of the document.
fn survive_clip_edit(
    doc: &mut Document,
    track_index: usize,
    clip_index: usize,
    delta_local: TimeCode,
) -> Result<(), OpError> {
    let new_duration = doc.clip_duration(&doc.tracks[track_index].clips[clip_index])?;
    let clip = &mut doc.tracks[track_index].clips[clip_index];
    refit_motion(clip.id, &mut clip.effects, new_duration)?;
    rebase_clip_automation(clip, delta_local, new_duration);
    clamp_clip_audio_fades(clip, new_duration);
    remap::refresh_source(doc, track_index, clip_index)?;
    Ok(())
}

/// AU4 §2.4 rule 22: ripple delete, three ordered steps on one project-frame
/// curve.
fn ripple_delete_curve(
    curve: &AutomationCurve,
    start: TimeCode,
    ripple_point: TimeCode,
    duration: TimeCode,
) -> AutomationCurve {
    let removed = |at: TimeCode| at >= start && at < ripple_point;
    let mut keys: BTreeMap<i64, Keyframe> = BTreeMap::new();
    if start > TimeCode::ZERO && curve.keyframes.iter().any(|key| removed(key.at)) {
        let at = TimeCode(start.0 - 1);
        if let Some(value) = curve.value_at(at) {
            keys.insert(
                at.0,
                Keyframe {
                    at,
                    value,
                    interpolation: curve.segment_interpolation_at(at),
                    tangent_in: 0,
                    tangent_out: 0,
                },
            );
        }
    }
    for key in &curve.keyframes {
        if removed(key.at) {
            continue;
        }
        let at = if key.at >= ripple_point {
            TimeCode(key.at.0 - duration.0)
        } else {
            key.at
        };
        keys.insert(at.0, Keyframe { at, ..*key });
    }
    if keys.is_empty()
        && let Some(value) = curve.value_at(ripple_point)
    {
        keys.insert(
            start.0,
            Keyframe {
                at: start,
                value,
                interpolation: curve.segment_interpolation_at(ripple_point),
                tangent_in: 0,
                tangent_out: 0,
            },
        );
    }
    AutomationCurve {
        motion: None,
        keyframes: keys.into_values().collect(),
    }
}

/// AU4 §2.4 rule 23: ripple insert, one step — shift keys at `>= at` right and
/// insert nothing, because the gap is empty on every shifted track by
/// construction.
///
/// The shifted curve is then clamped into `project_duration`. A ripple grows
/// the project by `duration` only when the rippled tracks carry its last clip;
/// when they do not, a key past the old end would shift past the *unchanged*
/// end and rule 20 — no ripple may fail because of automation — would break
/// (AU4 §0 E2). `clamp_project_curve` returns its input unchanged whenever
/// nothing over-runs, which is the ordinary case.
fn ripple_insert_curve(
    curve: &AutomationCurve,
    at: TimeCode,
    duration: TimeCode,
    project_duration: TimeCode,
) -> AutomationCurve {
    let shifted = AutomationCurve {
        motion: None,
        keyframes: curve
            .keyframes
            .iter()
            .map(|key| {
                if key.at >= at {
                    Keyframe {
                        at: TimeCode(key.at.0 + duration.0),
                        ..*key
                    }
                } else {
                    *key
                }
            })
            .collect(),
    };
    crate::clamp_project_curve(&shifted, project_duration)
}

/// Apply `rewrite` to both track automation curves on every track in
/// `track_ids`. No bus or master curve ripples (AU4 §2.4 rule 24).
fn ripple_track_automation(
    doc: &mut Document,
    track_ids: &HashSet<TrackId>,
    rewrite: impl Fn(&AutomationCurve) -> AutomationCurve,
) {
    for entry in &mut doc.audio_mix.tracks {
        if !track_ids.contains(&entry.track) {
            continue;
        }
        for slot in [&mut entry.gain_curve, &mut entry.pan_curve] {
            if let Some(curve) = slot {
                *slot = Some(rewrite(curve));
            }
        }
    }
}

/// Media-only paths (`ReplaceClip`/`FitToFill`): Title/Freeze clips refuse
/// with `EditorialRequiresMedia`. Roll/slide relaxed to span-or-media under
/// MO1 R9 and no longer call this.
fn require_media(clip: &Clip) -> Result<(), OpError> {
    clip.require_frame_edit()?;
    if clip.content.is_media() {
        Ok(())
    } else {
        Err(OpError::EditorialRequiresMedia(clip.id))
    }
}

/// Where a clip's source range must end for it to last `duration`, or `None`
/// when no source frame lands there exactly.
///
/// MO1 R9: a span carries project frames, so its edge moves with no fps
/// mapping and a held frame is untouched.
fn resized_source_end(
    doc: &Document,
    clip: &Clip,
    duration: TimeCode,
) -> Result<Option<TimeCode>, OpError> {
    let start = clip.source_range.start;
    let Some(source) = doc.clip_source(clip)? else {
        return Ok(start.checked_add(duration));
    };
    Ok(match crate::clip_time_map(source.fps, clip)? {
        ClipTimeMap::Constant(rate) => source_end_for_project_duration(
            start,
            source.search_end(start, duration, doc.fps, clip.speed_percent),
            rate,
            doc.fps,
            duration,
        ),
        // Its range follows from its curve once its new length is set.
        ClipTimeMap::Remap(_) => Some(clip.source_range.end),
    })
}

/// Where a clip's source range must start for it to last `duration` and end
/// where it does, or `None` when no source frame lands there exactly.
fn resized_source_start(
    clip: &Clip,
    source_fps: crate::Rational,
    project_fps: crate::Rational,
    duration: TimeCode,
) -> Result<Option<TimeCode>, OpError> {
    Ok(match crate::clip_time_map(source_fps, clip)? {
        ClipTimeMap::Constant(rate) => source_start_for_project_duration(
            TimeCode::ZERO,
            clip.source_range.end,
            rate,
            project_fps,
            duration,
        ),
        ClipTimeMap::Remap(_) => Some(clip.source_range.start),
    })
}

fn source_end_for_project_duration(
    source_start: TimeCode,
    maximum_end: TimeCode,
    source_fps: crate::Rational,
    project_fps: crate::Rational,
    project_duration: TimeCode,
) -> Option<TimeCode> {
    let mut low = source_start.0.checked_add(1)?;
    let mut high = maximum_end.0;
    while low <= high {
        let middle = low + (high - low) / 2;
        let candidate = TimeCode(middle);
        let mapped =
            map_source_range_to_project(source_start..candidate, source_fps, project_fps).ok()?;
        match mapped.cmp(&project_duration) {
            std::cmp::Ordering::Less => low = middle.checked_add(1)?,
            std::cmp::Ordering::Greater => high = middle.checked_sub(1)?,
            std::cmp::Ordering::Equal => return Some(candidate),
        }
    }
    None
}

fn source_start_for_project_duration(
    minimum_start: TimeCode,
    source_end: TimeCode,
    source_fps: crate::Rational,
    project_fps: crate::Rational,
    project_duration: TimeCode,
) -> Option<TimeCode> {
    let mut low = minimum_start.0;
    let mut high = source_end.0.checked_sub(1)?;
    while low <= high {
        let middle = low + (high - low) / 2;
        let candidate = TimeCode(middle);
        let mapped =
            map_source_range_to_project(candidate..source_end, source_fps, project_fps).ok()?;
        match mapped.cmp(&project_duration) {
            std::cmp::Ordering::Greater => low = middle.checked_add(1)?,
            std::cmp::Ordering::Less => high = middle.checked_sub(1)?,
            std::cmp::Ordering::Equal => return Some(candidate),
        }
    }
    None
}

fn delete_clip(doc: &mut Document, clip_id: ClipId) -> Result<(), OpError> {
    find_clip(doc, clip_id)?;
    delete_clips(doc, &HashSet::from([clip_id]), &HashSet::new());
    Ok(())
}

/// Take clips off their tracks in one edit. Layers that followed one follow a
/// part of it that stays, never one of the clips just `pasted`.
fn delete_clips(doc: &mut Document, gone: &HashSet<ClipId>, pasted: &HashSet<ClipId>) {
    crate::parenting::hand_over(doc, gone, pasted);
    for track in &mut doc.tracks {
        track.clips.retain(|clip| !gone.contains(&clip.id));
    }
}

fn ripple_delete_clip(doc: &mut Document, clip_id: ClipId) -> Result<(), OpError> {
    let (track_index, clip_index) = find_clip(doc, clip_id)?;
    let removed = doc.tracks[track_index].clips[clip_index].clone();
    removed.require_frame_edit()?;
    let duration = doc.clip_duration(&removed)?;
    let ripple_point = removed
        .timeline_start
        .checked_add(duration)
        .ok_or(OpError::TimeOverflow)?;
    let source_track = doc.tracks[track_index].id;
    delete_clip(doc, clip_id)?;
    let mut rippled = HashSet::new();
    for track in &mut doc.tracks {
        if track.id != source_track && !track.sync_lock {
            continue;
        }
        rippled.insert(track.id);
        for clip in track
            .clips
            .iter_mut()
            .filter(|clip| clip.timeline_start >= ripple_point)
        {
            clip.require_frame_edit()?;
            clip.timeline_start = clip
                .timeline_start
                .checked_sub(duration)
                .ok_or(OpError::TimeOverflow)?;
        }
    }
    let start = removed.timeline_start;
    ripple_track_automation(doc, &rippled, |curve| {
        ripple_delete_curve(curve, start, ripple_point, duration)
    });
    shift_markers_left(&mut doc.markers, ripple_point, duration)?;
    Ok(())
}

fn ripple_insert_gap(
    doc: &mut Document,
    track_id: TrackId,
    at: TimeCode,
    duration: TimeCode,
) -> Result<(), OpError> {
    ripple_insert_gap_for_tracks(doc, &[track_id], at, duration)
}

fn ripple_insert_gap_for_tracks(
    doc: &mut Document,
    target_track_ids: &[TrackId],
    at: TimeCode,
    duration: TimeCode,
) -> Result<(), OpError> {
    ripple_insert_for_tracks(doc, target_track_ids, at, duration, |_| Ok(()))
}

/// Open a gap and `fill` it. Track automation moves last, because it is
/// clamped to the end of the project with the filled gap.
fn ripple_insert_for_tracks(
    doc: &mut Document,
    target_track_ids: &[TrackId],
    at: TimeCode,
    duration: TimeCode,
    fill: impl FnOnce(&mut Document) -> Result<(), OpError>,
) -> Result<(), OpError> {
    if at < TimeCode::ZERO {
        return Err(OpError::NegativeTimelinePosition(at));
    }
    if duration <= TimeCode::ZERO {
        return Err(OpError::InvalidRippleDuration(duration));
    }
    let target_tracks = target_track_ids.iter().copied().collect::<HashSet<_>>();
    for track_id in &target_tracks {
        if !doc.tracks.iter().any(|track| track.id == *track_id) {
            return Err(OpError::MissingTrack(*track_id));
        }
    }
    let mut rippled = HashSet::new();
    for track in &mut doc.tracks {
        if !target_tracks.contains(&track.id) && !track.sync_lock {
            continue;
        }
        rippled.insert(track.id);
        for clip in track
            .clips
            .iter_mut()
            .filter(|clip| clip.timeline_start >= at)
        {
            clip.require_frame_edit()?;
            clip.timeline_start = clip
                .timeline_start
                .checked_add(duration)
                .ok_or(OpError::TimeOverflow)?;
        }
    }
    fill(doc)?;
    // A paste that also removes clips can end sooner than before. Keys move
    // first, so that none is cut off at the place it leaves.
    let project_duration = doc.clips_end()?;
    ripple_track_automation(doc, &rippled, |curve| {
        ripple_insert_curve(curve, at, duration, project_duration)
    });
    doc.recompute_duration()?;
    shift_markers_right(&mut doc.markers, at, duration)?;
    Ok(())
}

fn shift_markers_left(
    markers: &mut [Marker],
    boundary: TimeCode,
    duration: TimeCode,
) -> Result<(), OpError> {
    for marker in markers
        .iter_mut()
        .filter(|marker| marker.position >= boundary)
    {
        marker.position = marker
            .position
            .checked_sub(duration)
            .ok_or(OpError::TimeOverflow)?
            .max(TimeCode::ZERO);
    }
    markers.sort_by_key(|marker| (marker.position, marker.id));
    Ok(())
}

fn shift_markers_right(
    markers: &mut [Marker],
    boundary: TimeCode,
    duration: TimeCode,
) -> Result<(), OpError> {
    for marker in markers
        .iter_mut()
        .filter(|marker| marker.position >= boundary)
    {
        marker.position = marker
            .position
            .checked_add(duration)
            .ok_or(OpError::TimeOverflow)?;
    }
    markers.sort_by_key(|marker| (marker.position, marker.id));
    Ok(())
}

pub(crate) fn validate_clip_selection(
    doc: &Document,
    clips: &[ClipId],
    minimum: usize,
) -> Result<(), OpError> {
    if clips.len() < minimum {
        return Err(OpError::TooFewLinkedClips { minimum });
    }
    let mut selected = HashSet::new();
    for clip in clips {
        if !selected.insert(*clip) {
            return Err(OpError::DuplicateClipSelection(*clip));
        }
        find_clip(doc, *clip)?;
    }
    Ok(())
}

fn link_clips(doc: &mut Document, clips: &[ClipId]) -> Result<(), OpError> {
    validate_clip_selection(doc, clips, 2)?;
    let link = doc.next_link_id()?;
    let selected = clips.iter().copied().collect::<HashSet<_>>();
    for clip in doc.tracks.iter_mut().flat_map(|track| &mut track.clips) {
        if selected.contains(&clip.id) {
            clip.link = Some(link);
        }
    }
    separate_linked_sound(doc, link);
    Ok(())
}

// A replacement can bring two previously unrelated recordings into agreement.
// Preserve the routing decision even if the audio is later unlinked or removed.
fn separate_linked_sound(doc: &mut Document, link: LinkId) {
    let heard = doc
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Audio)
        .flat_map(|track| &track.clips)
        .filter(|clip| {
            clip.link == Some(link) && (clip.content.is_media() || clip.sample_audio().is_some())
        })
        .map(|clip| clip.asset)
        .collect::<HashSet<_>>();
    for track in doc
        .tracks
        .iter_mut()
        .filter(|track| track.kind == TrackKind::Video)
    {
        for clip in &mut track.clips {
            if clip.link == Some(link) && clip.content.is_media() && heard.contains(&clip.asset) {
                clip.picture_only = true;
            }
        }
    }
}

fn unlink_clips(doc: &mut Document, clips: &[ClipId]) -> Result<(), OpError> {
    validate_clip_selection(doc, clips, 1)?;
    let selected = clips.iter().copied().collect::<HashSet<_>>();
    for clip in doc.tracks.iter_mut().flat_map(|track| &mut track.clips) {
        if selected.contains(&clip.id) {
            clip.link = None;
        }
    }
    Ok(())
}

fn add_marker(doc: &mut Document, marker: Marker) -> Result<(), OpError> {
    if doc.marker(marker.id).is_some() {
        return Err(OpError::DuplicateMarker(marker.id));
    }
    validate_marker(&marker)?;
    doc.markers.push(marker);
    doc.markers
        .sort_by_key(|marker| (marker.position, marker.id));
    Ok(())
}

fn remove_marker(doc: &mut Document, marker_id: MarkerId) -> Result<(), OpError> {
    let index = doc
        .markers
        .iter()
        .position(|marker| marker.id == marker_id)
        .ok_or(OpError::MissingMarker(marker_id))?;
    doc.markers.remove(index);
    Ok(())
}

fn move_marker(doc: &mut Document, marker_id: MarkerId, to: TimeCode) -> Result<(), OpError> {
    if to < TimeCode::ZERO {
        return Err(OpError::NegativeMarkerPosition(to));
    }
    let marker = doc
        .markers
        .iter_mut()
        .find(|marker| marker.id == marker_id)
        .ok_or(OpError::MissingMarker(marker_id))?;
    marker.position = to;
    doc.markers
        .sort_by_key(|marker| (marker.position, marker.id));
    Ok(())
}

fn set_marker_param(
    doc: &mut Document,
    marker_id: MarkerId,
    name: &str,
    value: ParamValue,
) -> Result<(), OpError> {
    let marker = doc
        .markers
        .iter_mut()
        .find(|marker| marker.id == marker_id)
        .ok_or(OpError::MissingMarker(marker_id))?;
    match (name, value) {
        ("label", ParamValue::Text(label)) => marker.label = label,
        ("color_token", ParamValue::Integer(token)) => {
            marker.color_token = u8::try_from(token).map_err(|_| OpError::InvalidMarkerColor {
                actual: u8::MAX,
                maximum_exclusive: MARKER_COLOR_TOKEN_COUNT,
            })?;
        }
        ("position", ParamValue::Integer(position)) => marker.position = TimeCode(position),
        ("label" | "color_token" | "position", _) => {
            return Err(OpError::InvalidMarkerParamType {
                marker: marker_id,
                name: name.to_owned(),
            });
        }
        _ => {
            return Err(OpError::UnknownMarkerParam {
                marker: marker_id,
                name: name.to_owned(),
            });
        }
    }
    validate_marker(marker)?;
    doc.markers
        .sort_by_key(|marker| (marker.position, marker.id));
    Ok(())
}

fn add_effect(doc: &mut Document, clip_id: ClipId, effect: Effect) -> Result<(), OpError> {
    insert_effect(doc, clip_id, None, effect)
}

/// Place one effect on a clip, appending when `index` is `None` (CC4 §2.7).
///
/// `AddEffect` and `InsertEffect` share every check so a stack that one path
/// accepts can never be one the other rejects; the only difference is where
/// the effect lands and the additional bounds error.
fn insert_effect(
    doc: &mut Document,
    clip_id: ClipId,
    index: Option<usize>,
    effect: Effect,
) -> Result<(), OpError> {
    validate_effect(&effect)?;
    if is_audio_effect(&effect.name) {
        return Err(OpError::AudioEffectOnClip {
            clip: clip_id,
            effect: effect.name,
        });
    }
    check_new_effect(&effect)?;
    validate_color_curve_points(&effect)?;
    let (track_index, clip_index) = find_clip(doc, clip_id)?;
    let clip_duration = doc.clip_duration(&doc.tracks[track_index].clips[clip_index])?;
    validate_effect_automation(clip_id, clip_duration, &effect)?;
    validate_lut_node_references(doc, clip_id, &effect)?;
    let clip = &doc.tracks[track_index].clips[clip_index];
    if clip.effects.iter().any(|existing| existing.id == effect.id) {
        return Err(OpError::DuplicateEffect {
            clip: clip_id,
            effect: effect.id,
        });
    }
    let position = match index {
        None => clip.effects.len(),
        Some(index) => {
            if index > clip.effects.len() {
                return Err(OpError::EffectIndexOutOfRange {
                    clip: clip_id,
                    index,
                    len: clip.effects.len(),
                });
            }
            index
        }
    };
    if crate::is_managed_color_node(&effect.name) {
        let existing = crate::managed_color_node_count(&clip.effects);
        if existing >= crate::COLOR_NODE_LIMIT_PER_LAYER {
            return Err(OpError::TooManyColorNodes {
                clip: clip_id,
                limit: crate::COLOR_NODE_LIMIT_PER_LAYER,
                actual: existing + 1,
            });
        }
    }
    if crate::is_lut_color_node(&effect.name) {
        let existing = crate::lut_node_count(&clip.effects);
        if existing >= crate::LUT_NODE_LIMIT_PER_LAYER {
            return Err(OpError::TooManyLutNodes {
                clip: clip_id,
                limit: crate::LUT_NODE_LIMIT_PER_LAYER,
                actual: existing + 1,
            });
        }
    }
    if let Some(violation) = crate::effect::color_stage_order_violation_over(
        prospective_color_nodes(&clip.effects, position, Some(&effect)),
    ) {
        return Err(stage_order_error(clip_id, &violation));
    }
    doc.tracks[track_index].clips[clip_index]
        .effects
        .insert(position, effect);
    Ok(())
}

/// The managed-node subsequence a clip would carry once `replacement` is
/// placed at `position`.
///
/// `replacement` is `Some` for an insertion and for a conversion that swaps
/// one effect for another; the existing effect at `position` is displaced by
/// an insertion, which the caller expresses by passing the untouched slice.
fn prospective_color_nodes<'a>(
    effects: &'a [Effect],
    position: usize,
    replacement: Option<&'a Effect>,
) -> Vec<(usize, EffectId, crate::ColorNodeKind)> {
    let mut nodes = Vec::new();
    let mut push = |index: usize, effect: &Effect| {
        if let Some(kind) = crate::ColorNodeKind::from_effect_name(&effect.name) {
            nodes.push((index, effect.id, kind));
        }
    };
    for (index, effect) in effects.iter().enumerate() {
        if index == position
            && let Some(replacement) = replacement
        {
            push(position, replacement);
        }
        push(if index < position { index } else { index + 1 }, effect);
    }
    if position == effects.len()
        && let Some(replacement) = replacement
    {
        push(position, replacement);
    }
    nodes
}

/// Convert a CC4 §3.2 violation into the typed rejection, which names both
/// nodes and both stages so a hand-written plan is diagnosable.
fn stage_order_error(clip: ClipId, violation: &crate::ColorStageOrderViolation) -> OpError {
    OpError::ColorStageOrderViolation {
        clip,
        effect: violation.effect,
        kind: violation.kind.effect_name().to_owned(),
        color_stage_rank: violation.color_stage.rank(),
        previous_effect: violation.previous_effect,
        previous_kind: violation.previous_kind.effect_name().to_owned(),
        previous_color_stage_rank: violation.previous_color_stage.rank(),
    }
}

/// Reject a LUT node whose stored or `Hold`-keyframed `lut_asset_id` does not
/// name a registered asset (CC4 §2.7, §3.3).
///
/// `0` is rejected with the rest: it is the unbound sentinel that keeps a
/// resolved node from indexing a missing asset, and a valid document never
/// stores it. An omitted `lut_asset_id` resolves to `0` and is rejected here,
/// which is why a LUT node's reset batch must exclude the parameter.
fn validate_lut_node_references(
    doc: &Document,
    clip: ClipId,
    effect: &Effect,
) -> Result<(), OpError> {
    if !crate::is_lut_color_node(&effect.name) {
        return Ok(());
    }
    let referenced = |value: i64| -> Result<(), OpError> {
        let lut_asset = LutAssetId(u64::try_from(value).unwrap_or_default());
        if lut_asset.0 == 0 || doc.lut_asset(lut_asset).is_none() {
            return Err(OpError::MissingLutAsset {
                clip,
                effect: effect.id,
                lut_asset,
            });
        }
        Ok(())
    };
    let stored = crate::LutNodeParams::from_effect(effect);
    referenced(i64::try_from(stored.lut_asset_id.0).unwrap_or_default())?;
    if let Some(curve) = effect.keyframes.get(crate::LUT_ASSET_ID_PARAMETER) {
        for keyframe in &curve.keyframes {
            referenced(keyframe.value)?;
        }
    }
    Ok(())
}

fn add_lut_asset(doc: &mut Document, asset: LutAsset) -> Result<(), OpError> {
    crate::validate_lut_asset(&asset)?;
    if doc
        .lut_assets
        .iter()
        .any(|existing| existing.id == asset.id)
    {
        return Err(OpError::DuplicateLutAsset(asset.id));
    }
    doc.lut_assets.push(asset);
    Ok(())
}

fn remove_lut_asset(doc: &mut Document, lut_asset: LutAssetId) -> Result<(), OpError> {
    if let Some(&(clip, effect)) = doc.lut_asset_references(lut_asset).first() {
        return Err(OpError::LutAssetInUse {
            lut_asset,
            clip,
            effect,
        });
    }
    let index = doc
        .lut_assets
        .iter()
        .position(|asset| asset.id == lut_asset)
        .ok_or(OpError::UnknownLutAsset(lut_asset))?;
    doc.lut_assets.remove(index);
    Ok(())
}

/// Replace one legacy LUT stage with a managed `creative_look` (CC4 §9).
fn convert_legacy_look(
    doc: &mut Document,
    clip_id: ClipId,
    effect_id: EffectId,
    lut_asset: LutAssetId,
    mix_basis_points: i64,
) -> Result<(), OpError> {
    let (track_index, clip_index) = find_clip(doc, clip_id)?;
    let clip = &doc.tracks[track_index].clips[clip_index];
    let position = clip
        .effects
        .iter()
        .position(|effect| effect.id == effect_id)
        .ok_or(OpError::MissingEffect {
            clip: clip_id,
            effect: effect_id,
        })?;
    let legacy = &clip.effects[position];
    if !crate::POST_PRIMARY_LUT_EFFECT_NAMES.contains(&legacy.name.as_str()) {
        return Err(OpError::NotALegacyLook {
            clip: clip_id,
            effect: effect_id,
            name: legacy.name.clone(),
        });
    }
    if doc.lut_asset(lut_asset).is_none() {
        return Err(OpError::MissingLutAsset {
            clip: clip_id,
            effect: effect_id,
            lut_asset,
        });
    }
    // MO1 review F2: conversion carries the legacy enable state — a
    // disabled look converts disabled, curve and all.
    let converted = Effect {
        enabled: legacy.enabled,
        enabled_curve: legacy.enabled_curve.clone(),
        id: effect_id,
        name: crate::ColorNodeKind::CreativeLook.effect_name().to_owned(),
        parameters: BTreeMap::from([
            (
                crate::LUT_ASSET_ID_PARAMETER.to_owned(),
                ParamValue::Integer(i64::try_from(lut_asset.0).unwrap_or(i64::MAX)),
            ),
            (
                crate::LUT_MIX_PARAMETER.to_owned(),
                ParamValue::Integer(mix_basis_points),
            ),
        ]),
        keyframes: BTreeMap::new(),
    };
    validate_effect(&converted)?;
    let managed = crate::managed_color_node_count(&clip.effects);
    if managed >= crate::COLOR_NODE_LIMIT_PER_LAYER {
        return Err(OpError::TooManyColorNodes {
            clip: clip_id,
            limit: crate::COLOR_NODE_LIMIT_PER_LAYER,
            actual: managed + 1,
        });
    }
    let luts = crate::lut_node_count(&clip.effects);
    if luts >= crate::LUT_NODE_LIMIT_PER_LAYER {
        return Err(OpError::TooManyLutNodes {
            clip: clip_id,
            limit: crate::LUT_NODE_LIMIT_PER_LAYER,
            actual: luts + 1,
        });
    }
    let mut prospective: Vec<(usize, EffectId, crate::ColorNodeKind)> = clip
        .effects
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != position)
        .filter_map(|(index, effect)| {
            crate::ColorNodeKind::from_effect_name(&effect.name)
                .map(|kind| (index, effect.id, kind))
        })
        .collect();
    let insert_at = prospective
        .iter()
        .position(|(index, _, _)| *index > position)
        .unwrap_or(prospective.len());
    prospective.insert(
        insert_at,
        (position, effect_id, crate::ColorNodeKind::CreativeLook),
    );
    if let Some(violation) = crate::effect::color_stage_order_violation_over(prospective) {
        return Err(stage_order_error(clip_id, &violation));
    }
    doc.tracks[track_index].clips[clip_index].effects[position] = converted;
    Ok(())
}

fn remove_effect(doc: &mut Document, clip_id: ClipId, effect_id: EffectId) -> Result<(), OpError> {
    let (track_index, clip_index) = find_clip(doc, clip_id)?;
    let clip = &mut doc.tracks[track_index].clips[clip_index];
    let effect_index = clip
        .effects
        .iter()
        .position(|effect| effect.id == effect_id)
        .ok_or(OpError::MissingEffect {
            clip: clip_id,
            effect: effect_id,
        })?;
    clip.effects.remove(effect_index);
    Ok(())
}

/// Refuse a change that would leave a saved track following a shape that is no
/// longer there.
fn check_followed_windows(
    doc: &Document,
    clip: ClipId,
    before: &Effect,
    after: &Effect,
) -> Result<(), OpError> {
    let stored = |effect: &Effect| {
        effect
            .static_integer_parameter(crate::window_count_parameter(&effect.name))
            .unwrap_or_default()
    };
    // A mask that follows as a single shape has no window to hand the track to.
    let from_single_shape =
        crate::mask_window_reach(before) == 0 && crate::mask_window_reach(after) > 0;
    if (stored(after) < stored(before) || from_single_shape)
        && doc.has_linked_windows(clip, before.id)
    {
        return Err(OpError::LinkedColourWindows);
    }
    Ok(())
}

/// Refuse a window's value on a mask that never shows a window: nothing would
/// change until windows appeared, and then it would show without being asked.
fn check_window_shows(effect: &Effect, name: &str) -> Result<(), OpError> {
    if crate::mask_windows::is_unused_window_value(effect, name) {
        return Err(OpError::MaskHasNoWindows {
            name: name.to_owned(),
        });
    }
    Ok(())
}

fn check_new_effect(effect: &Effect) -> Result<(), OpError> {
    match crate::mask_windows::unused_window_value(effect) {
        Some(name) => check_window_shows(effect, name),
        None => Ok(()),
    }
}

fn set_effect_param(
    doc: &mut Document,
    clip_id: ClipId,
    effect_id: EffectId,
    name: &str,
    value: ParamValue,
) -> Result<(), OpError> {
    let (track_index, clip_index) = find_clip(doc, clip_id)?;
    let clip = &doc.tracks[track_index].clips[clip_index];
    let effect_index = clip
        .effects
        .iter()
        .position(|effect| effect.id == effect_id)
        .ok_or(OpError::MissingEffect {
            clip: clip_id,
            effect: effect_id,
        })?;
    let effect = &clip.effects[effect_index];
    validate_effect_parameter(&effect.name, name, &value)?;
    check_window_shows(effect, name)?;
    if name == crate::window_count_parameter(&effect.name) {
        let mut prospective = effect.clone();
        prospective
            .parameters
            .insert(name.to_owned(), value.clone());
        check_followed_windows(doc, clip_id, effect, &prospective)?;
        if effect.name == "mask" {
            crate::mask_windows::settle_window_count(effect, &mut prospective);
            doc.tracks[track_index].clips[clip_index].effects[effect_index] = prospective;
            return Ok(());
        }
    }
    if crate::classify_color_node(effect) == Some(crate::ColorNodeKind::Curves) {
        let mut prospective = effect.clone();
        prospective
            .parameters
            .insert(name.to_owned(), value.clone());
        validate_color_curve_points(&prospective)?;
    }
    if crate::is_lut_color_node(&effect.name) && name == crate::LUT_ASSET_ID_PARAMETER {
        let lut_asset = match value {
            ParamValue::Integer(stored) => LutAssetId(u64::try_from(stored).unwrap_or_default()),
            ParamValue::Boolean(_) | ParamValue::Text(_) => LutAssetId(0),
        };
        if lut_asset.0 == 0 || doc.lut_asset(lut_asset).is_none() {
            return Err(OpError::MissingLutAsset {
                clip: clip_id,
                effect: effect_id,
                lut_asset,
            });
        }
    }
    doc.tracks[track_index].clips[clip_index].effects[effect_index]
        .parameters
        .insert(name.to_owned(), value);
    Ok(())
}

fn effect_curve<'a>(effect: &'a Effect, name: &str) -> Option<&'a AutomationCurve> {
    if name == ENABLED_CURVE_NAME {
        effect.enabled_curve.as_ref()
    } else {
        effect.keyframes.get(name)
    }
}

fn set_effect_keyframes(
    doc: &mut Document,
    clip_id: ClipId,
    effect_id: EffectId,
    name: &str,
    mut curve: AutomationCurve,
) -> Result<(), OpError> {
    let (track_index, clip_index) = find_clip(doc, clip_id)?;
    let clip_duration = doc.clip_duration(&doc.tracks[track_index].clips[clip_index])?;
    let effect = doc.tracks[track_index].clips[clip_index]
        .effects
        .iter_mut()
        .find(|effect| effect.id == effect_id)
        .ok_or(OpError::MissingEffect {
            clip: clip_id,
            effect: effect_id,
        })?;
    if let Some(previous) = effect_curve(effect, name) {
        curve.reanchor_moved_keys(previous, clip_duration);
    }
    if name == ENABLED_CURVE_NAME {
        validate_enabled_curve(&effect.name, &curve, clip_duration)?;
        effect.enabled_curve = Some(curve);
        return Ok(());
    }
    let descriptor = crate::effect_descriptor(&effect.name)
        .and_then(|descriptor| descriptor.parameter(name))
        .ok_or_else(|| OpError::UnknownEffectParam {
            effect: effect.name.clone(),
            name: name.to_owned(),
        })?;
    validate_curve(
        clip_id,
        clip_duration,
        effect_id,
        &effect.name,
        descriptor,
        name,
        &curve,
    )?;
    check_window_shows(effect, name)?;
    if crate::classify_color_node(effect) == Some(crate::ColorNodeKind::Curves) {
        let mut prospective = effect.keyframes.clone();
        prospective.insert(name.to_owned(), curve.clone());
        validate_curve_keyframe_policy(&effect.name, &prospective)?;
    }
    if name == crate::MASK_WINDOW_COUNT_PARAMETER && effect.name == "mask" {
        let before = effect.clone();
        effect.keyframes.insert(name.to_owned(), curve);
        crate::mask_windows::settle_window_count(&before, effect);
        let after = effect.clone();
        return check_followed_windows(doc, clip_id, &before, &after);
    }
    effect.keyframes.insert(name.to_owned(), curve);
    Ok(())
}

fn clear_effect_keyframes(
    doc: &mut Document,
    clip_id: ClipId,
    effect_id: EffectId,
    name: &str,
) -> Result<(), OpError> {
    let (track_index, clip_index) = find_clip(doc, clip_id)?;
    let effect = doc.tracks[track_index].clips[clip_index]
        .effects
        .iter_mut()
        .find(|effect| effect.id == effect_id)
        .ok_or(OpError::MissingEffect {
            clip: clip_id,
            effect: effect_id,
        })?;
    if name == ENABLED_CURVE_NAME {
        effect.enabled_curve = None;
        return Ok(());
    }
    if crate::effect_descriptor(&effect.name)
        .and_then(|descriptor| descriptor.parameter(name))
        .is_none()
    {
        return Err(OpError::UnknownEffectParam {
            effect: effect.name.clone(),
            name: name.to_owned(),
        });
    }
    let before = (name == crate::MASK_WINDOW_COUNT_PARAMETER).then(|| effect.clone());
    effect.keyframes.remove(name);
    if let Some(before) = before {
        crate::mask_windows::settle_window_count(&before, effect);
    }
    Ok(())
}

/// The R4 sibling's routing name shared by the single-key operations.
const ENABLED_CURVE_NAME: &str = "enabled";

/// Insert `key` into a sorted key vector, replacing the key at the same frame.
fn insert_key_sorted(keys: &mut Vec<Keyframe>, key: Keyframe) {
    match keys.binary_search_by_key(&key.at.0, |existing| existing.at.0) {
        Ok(index) => keys[index] = key,
        Err(index) => keys.insert(index, key),
    }
}

/// MO1 R15: upsert one key through the whole-curve validation chain.
///
/// The prospective curve (existing keys plus `key`) runs `validate_curve` —
/// descriptor range, hold-only legality, the owner-class structural check,
/// the R13 outside rule — plus the keyframe policy for curves nodes, exactly
/// as `SetEffectKeyframes`. `"enabled"` routes to the R4 sibling through
/// `validate_enabled_curve` instead.
fn upsert_effect_keyframe(
    doc: &mut Document,
    clip_id: ClipId,
    effect_id: EffectId,
    name: &str,
    key: Keyframe,
) -> Result<(), OpError> {
    let (track_index, clip_index) = find_clip(doc, clip_id)?;
    let effect = doc.tracks[track_index].clips[clip_index]
        .effects
        .iter()
        .find(|effect| effect.id == effect_id)
        .ok_or(OpError::MissingEffect {
            clip: clip_id,
            effect: effect_id,
        })?;
    let mut curve = effect_curve(effect, name)
        .cloned()
        .unwrap_or(AutomationCurve {
            motion: None,
            keyframes: Vec::new(),
        });
    insert_key_sorted(&mut curve.keyframes, key);
    set_effect_keyframes(doc, clip_id, effect_id, name, curve)
}

/// MO1 R16: remove one key; a missing key is success with no change.
///
/// Removing the last key writes its value into the static parameter (S8 —
/// the `enabled` sibling writes the static flag through the ≥ 1 test), then
/// clears the curve. The static write validates before anything mutates, so a
/// parameter that cannot hold the value fails atomically with the curve intact.
fn remove_effect_keyframe(
    doc: &mut Document,
    clip_id: ClipId,
    effect_id: EffectId,
    name: &str,
    at: TimeCode,
) -> Result<(), OpError> {
    let (track_index, clip_index) = find_clip(doc, clip_id)?;
    let clip_duration = doc.clip_duration(&doc.tracks[track_index].clips[clip_index])?;
    let effect = doc.tracks[track_index].clips[clip_index]
        .effects
        .iter_mut()
        .find(|effect| effect.id == effect_id)
        .ok_or(OpError::MissingEffect {
            clip: clip_id,
            effect: effect_id,
        })?;
    if name == ENABLED_CURVE_NAME {
        let Some(mut sibling) = effect.enabled_curve.clone() else {
            return Ok(());
        };
        let Some(position) = sibling.keyframes.iter().position(|key| key.at == at) else {
            return Ok(());
        };
        let removed = sibling.keyframes.remove(position);
        if sibling.keyframes.is_empty() {
            effect.enabled = removed.value >= 1;
            effect.enabled_curve = None;
        } else {
            sibling.reanchor_motion(clip_duration);
            effect.enabled_curve = Some(sibling);
        }
        return Ok(());
    }
    if crate::effect_descriptor(&effect.name)
        .and_then(|descriptor| descriptor.parameter(name))
        .is_none()
    {
        return Err(OpError::UnknownEffectParam {
            effect: effect.name.clone(),
            name: name.to_owned(),
        });
    }
    let Some(mut curve) = effect.keyframes.get(name).cloned() else {
        return Ok(());
    };
    let Some(position) = curve.keyframes.iter().position(|key| key.at == at) else {
        return Ok(());
    };
    let removed = curve.keyframes.remove(position);
    if curve.keyframes.is_empty() && check_window_shows(effect, name).is_err() {
        effect.keyframes.remove(name);
    } else if curve.keyframes.is_empty() {
        set_effect_param(
            doc,
            clip_id,
            effect_id,
            name,
            ParamValue::Integer(removed.value),
        )?;
        clear_effect_keyframes(doc, clip_id, effect_id, name)?;
    } else {
        curve.reanchor_motion(clip_duration);
        let before = (name == crate::MASK_WINDOW_COUNT_PARAMETER).then(|| effect.clone());
        effect.keyframes.insert(name.to_owned(), curve);
        if let Some(before) = before {
            crate::mask_windows::settle_window_count(&before, effect);
        }
    }
    Ok(())
}

/// MO1 R17: write the static R4 flag. No descriptor, no curve — the effect
/// only has to exist.
fn set_effect_enabled(
    doc: &mut Document,
    clip_id: ClipId,
    effect_id: EffectId,
    enabled: bool,
) -> Result<(), OpError> {
    let (track_index, clip_index) = find_clip(doc, clip_id)?;
    let effect = doc.tracks[track_index].clips[clip_index]
        .effects
        .iter_mut()
        .find(|effect| effect.id == effect_id)
        .ok_or(OpError::MissingEffect {
            clip: clip_id,
            effect: effect_id,
        })?;
    effect.enabled = enabled;
    Ok(())
}

/// MO1 R17: write the static R5 flag, per-clip — linked pairs toggle via an
/// atomic batch of two of these, never by link-following here.
fn set_clip_enabled(doc: &mut Document, clip_id: ClipId, enabled: bool) -> Result<(), OpError> {
    let (track_index, clip_index) = find_clip(doc, clip_id)?;
    doc.tracks[track_index].clips[clip_index].enabled = enabled;
    Ok(())
}

/// MO1 R18: replace or clear the clip enable curve through the AU4
/// nullable-required shape (`None` clears). Values 0..1, any interpolation,
/// ordered-only with negatives legal, no outside check.
fn set_clip_enabled_curve(
    doc: &mut Document,
    clip_id: ClipId,
    curve: Option<&AutomationCurve>,
) -> Result<(), OpError> {
    let (track_index, clip_index) = find_clip(doc, clip_id)?;
    if let Some(curve) = curve {
        validate_clip_enabled_curve(clip_id, curve)?;
    }
    doc.tracks[track_index].clips[clip_index].enabled_curve = curve.cloned().map(Box::new);
    Ok(())
}

/// MO1 R19: copy whole effects across clips by (name, occurrence).
///
/// The k-th same-named in-scope source effect replaces the k-th same-named
/// target effect wholesale in place — values, `enabled`, `enabled_curve`,
/// and `keyframes` iff `include_keyframes` — keeping the target `EffectId`
/// for stable references. Source occurrences past the target's run are
/// appended after its existing effects in source order with fresh ids
/// (max-plus-one within the target clip). Requested names unknown to the
/// registry fail with `UnknownEffect` before anything moves; requested names
/// absent on the source are skipped. Copying onto a shorter clip is legal:
/// keep-outside owners carry no outside check (S2).
fn copy_clip_attributes(
    doc: &mut Document,
    from_id: ClipId,
    to_id: ClipId,
    names: Option<&[String]>,
    include_keyframes: bool,
) -> Result<(), OpError> {
    let (from_track, from_index) = find_clip(doc, from_id)?;
    let (to_track, to_index) = find_clip(doc, to_id)?;
    if let Some(names) = names {
        for name in names {
            if crate::effect_descriptor(name).is_none() {
                return Err(OpError::UnknownEffect(name.clone()));
            }
        }
    }
    // By default, copy a look only to clips that can carry it.
    let destination = &doc.tracks[to_track].clips[to_index].content;
    let in_scope = |effect_name: &str| match names {
        Some(list) => list.iter().any(|name| name == effect_name),
        None => match effect_name {
            crate::SHAPE_EFFECT => matches!(destination, ClipContent::Shape(_)),
            crate::PARTICLE_EFFECT => matches!(destination, ClipContent::Particles(_)),
            crate::MODEL_EFFECT | crate::MODEL_FLOOR_EFFECT | crate::MODEL_SHUTTER_EFFECT => {
                matches!(destination, ClipContent::Model(_))
            }
            _ => true,
        },
    };
    // Destination count keys could otherwise reveal dormant values in a
    // single shape copied from an older project.
    let mut source = doc.tracks[from_track].clips[from_index].effects.clone();
    for effect in &mut source {
        crate::drop_unused_mask_windows(effect);
    }
    let mut result = doc.tracks[to_track].clips[to_index].effects.clone();
    let mut slots: std::collections::BTreeMap<String, Vec<usize>> =
        std::collections::BTreeMap::new();
    for (index, effect) in result.iter().enumerate() {
        slots.entry(effect.name.clone()).or_default().push(index);
    }
    let mut seen: std::collections::BTreeMap<&str, usize> = std::collections::BTreeMap::new();
    let mut next_id = result.iter().map(|effect| effect.id.0).max().unwrap_or(0);
    for effect in &source {
        if !in_scope(&effect.name) {
            continue;
        }
        let occurrence = seen.entry(effect.name.as_str()).or_insert(0);
        let slot = slots
            .get(effect.name.as_str())
            .and_then(|indices| indices.get(*occurrence))
            .copied();
        *occurrence += 1;
        if let Some(index) = slot {
            let id = result[index].id;
            let keyframes = if include_keyframes {
                effect.keyframes.clone()
            } else {
                let mut kept = result[index].clone();
                crate::drop_unused_mask_windows(&mut kept);
                kept.keyframes
            };
            let mut copied = Effect {
                id,
                name: effect.name.clone(),
                parameters: effect.parameters.clone(),
                keyframes,
                enabled: effect.enabled,
                enabled_curve: effect.enabled_curve.clone(),
            };
            crate::drop_unused_mask_windows(&mut copied);
            check_followed_windows(doc, to_id, &result[index], &copied)?;
            result[index] = copied;
        } else {
            next_id = next_id.checked_add(1).ok_or(OpError::TimeOverflow)?;
            let mut copied = Effect {
                id: EffectId(next_id),
                name: effect.name.clone(),
                parameters: effect.parameters.clone(),
                keyframes: if include_keyframes {
                    effect.keyframes.clone()
                } else {
                    std::collections::BTreeMap::new()
                },
                enabled: effect.enabled,
                enabled_curve: effect.enabled_curve.clone(),
            };
            crate::drop_unused_mask_windows(&mut copied);
            result.push(copied);
        }
    }
    refit_motion(
        to_id,
        &mut result,
        doc.clip_duration(&doc.tracks[to_track].clips[to_index])?,
    )?;
    doc.tracks[to_track].clips[to_index].effects = result;
    Ok(())
}

fn set_title_param(
    doc: &mut Document,
    clip_id: ClipId,
    name: &str,
    value: ParamValue,
) -> Result<(), OpError> {
    let (track_index, clip_index) = find_clip(doc, clip_id)?;
    let duration = doc.clip_duration(&doc.tracks[track_index].clips[clip_index])?;
    let ClipContent::Title(title) = &mut doc.tracks[track_index].clips[clip_index].content else {
        return Err(OpError::NotTitleClip(clip_id));
    };
    validate_title_parameter(name, &value)?;
    match (name, value) {
        ("text", ParamValue::Text(value)) => title.set_text(value),
        ("font_size_token", ParamValue::Integer(value)) => {
            title.font_size_token =
                u8::try_from(value).map_err(|_| OpError::TitleParamOutOfRange {
                    name: name.to_owned(),
                    min: 0,
                    max: i64::from(u8::MAX),
                    actual: value,
                })?;
            title.caption_preset = None;
        }
        ("color_token", ParamValue::Integer(value)) => {
            title.color_token = u8::try_from(value).map_err(|_| OpError::TitleParamOutOfRange {
                name: name.to_owned(),
                min: 0,
                max: i64::from(u8::MAX),
                actual: value,
            })?;
            title.caption_preset = None;
        }
        ("position", ParamValue::Text(value)) => {
            title.position = value.parse().map_err(|()| OpError::InvalidTitleParamType {
                name: name.to_owned(),
            })?;
            title.caption_preset = None;
        }
        ("alignment", ParamValue::Text(value)) => {
            title.alignment = value.parse().map_err(|()| OpError::InvalidTitleParamType {
                name: name.to_owned(),
            })?;
            title.caption_preset = None;
        }
        ("caption_preset", ParamValue::Text(value)) => {
            if value == "none" {
                title.caption_preset = None;
            } else {
                let preset = value.parse::<CaptionPreset>().map_err(|()| {
                    OpError::InvalidTitleParamType {
                        name: name.to_owned(),
                    }
                })?;
                let resolved = preset.title(title.text.clone());
                title.font_size_token = resolved.font_size_token;
                title.color_token = resolved.color_token;
                title.position = resolved.position;
                title.alignment = resolved.alignment;
                title.background_scrim = resolved.background_scrim;
                title.caption_preset = Some(preset);
            }
        }
        ("background_scrim", ParamValue::Boolean(value)) => {
            title.background_scrim = value;
            title.caption_preset = None;
        }
        ("fade_in_frames", ParamValue::Integer(value)) => {
            title.fade_in_frames = TimeCode(value);
        }
        ("fade_out_frames", ParamValue::Integer(value)) => {
            title.fade_out_frames = TimeCode(value);
        }
        ("words_revealed", ParamValue::Integer(value)) => {
            title.words_revealed =
                u16::try_from(value).map_err(|_| OpError::TitleParamOutOfRange {
                    name: name.to_owned(),
                    min: 0,
                    max: i64::from(crate::TITLE_MAX_WORDS),
                    actual: value,
                })?;
        }
        ("letter_spacing", ParamValue::Integer(value)) => {
            let spacing = i16::try_from(value).map_err(|_| OpError::TitleParamOutOfRange {
                name: name.to_owned(),
                min: crate::LETTER_SPACING_MIN,
                max: crate::LETTER_SPACING_MAX,
                actual: value,
            })?;
            title.set_lettering(|lettering| lettering.spacing = spacing);
        }
        _ => {
            return Err(OpError::InvalidTitleParamType {
                name: name.to_owned(),
            });
        }
    }
    validate_title(clip_id, title, duration)
}

fn set_title_reveal_curve(
    doc: &mut Document,
    clip_id: ClipId,
    curve: Option<&AutomationCurve>,
) -> Result<(), OpError> {
    let (track_index, clip_index) = find_clip(doc, clip_id)?;
    let ClipContent::Title(title) = &mut doc.tracks[track_index].clips[clip_index].content else {
        return Err(OpError::NotTitleClip(clip_id));
    };
    if let Some(curve) = curve {
        validate_title_curve(clip_id, "words_revealed", curve)?;
    }
    title.words_revealed_curve = curve.cloned().map(Box::new);
    Ok(())
}

fn set_title_animation(
    doc: &mut Document,
    clip_id: ClipId,
    animation: &TitleAnimation,
) -> Result<(), OpError> {
    let (track_index, clip_index) = find_clip(doc, clip_id)?;
    let duration = doc.clip_duration(&doc.tracks[track_index].clips[clip_index])?;
    let ClipContent::Title(title) = &mut doc.tracks[track_index].clips[clip_index].content else {
        return Err(OpError::NotTitleClip(clip_id));
    };
    match animation {
        TitleAnimation::Entrance(text_move) => title.set_move(false, *text_move, duration),
        TitleAnimation::Exit(text_move) => title.set_move(true, *text_move, duration),
        TitleAnimation::LetterSpacing(curve) => {
            title.set_lettering(|lettering| lettering.spacing_curve.clone_from(curve));
        }
    }
    validate_title(clip_id, title, duration)
}

fn add_transition(
    doc: &mut Document,
    clip_id: ClipId,
    transition: Transition,
) -> Result<(), OpError> {
    let (track_index, clip_index) = find_clip(doc, clip_id)?;
    let clip = &doc.tracks[track_index].clips[clip_index];
    if clip.transition_in.is_some() {
        return Err(OpError::DuplicateTransition(clip_id));
    }
    validate_transition(clip, doc.clip_duration(clip)?, &transition)?;
    doc.tracks[track_index].clips[clip_index].transition_in = Some(transition);
    Ok(())
}

fn remove_transition(doc: &mut Document, clip_id: ClipId) -> Result<(), OpError> {
    let (track_index, clip_index) = find_clip(doc, clip_id)?;
    let transition = doc.tracks[track_index].clips[clip_index]
        .transition_in
        .take();
    if transition.is_none() {
        return Err(OpError::MissingTransition(clip_id));
    }
    Ok(())
}

/// Bounds for [`crate::Clip::speed_percent`]: 0.1x through 10x real time.
pub const CLIP_SPEED_MIN_PERCENT: u32 = 10;
pub const CLIP_SPEED_MAX_PERCENT: u32 = 1000;

fn set_clip_speed(doc: &mut Document, clip_id: ClipId, speed_percent: u32) -> Result<(), OpError> {
    validate_clip_speed(speed_percent)?;
    let (track_index, clip_index) = find_clip(doc, clip_id)?;
    if doc.tracks[track_index].clips[clip_index].content.is_span() {
        return Err(OpError::SpeedOnNonMediaClip(clip_id));
    }
    let clip = &mut doc.tracks[track_index].clips[clip_index];
    clip.source_range = crate::time_remap::range_at_one_speed(clip);
    clip.speed_percent = speed_percent;
    clip.time_remap = None;
    survive_clip_edit(doc, track_index, clip_index, TimeCode::ZERO)?;
    Ok(())
}

fn validate_clip_speed(speed_percent: u32) -> Result<(), OpError> {
    if !(CLIP_SPEED_MIN_PERCENT..=CLIP_SPEED_MAX_PERCENT).contains(&speed_percent) {
        return Err(OpError::ClipSpeedOutOfRange(speed_percent));
    }
    Ok(())
}

fn set_clip_audio(
    doc: &mut Document,
    clip_id: ClipId,
    gain_tenth_db: i32,
    fade_in_frames: TimeCode,
    fade_out_frames: TimeCode,
) -> Result<(), OpError> {
    let (track_index, clip_index) = find_clip(doc, clip_id)?;
    let clip = &doc.tracks[track_index].clips[clip_index];
    match clip.content {
        ClipContent::Title(_) => return Err(OpError::TitleClipHasNoAudio(clip_id)),
        ClipContent::Freeze(_) => return Err(OpError::FreezeClipHasNoAudio(clip_id)),
        ClipContent::Adjustment => return Err(OpError::AdjustmentClipHasNoAudio(clip_id)),
        ClipContent::Solid(_) => return Err(OpError::SolidClipHasNoAudio(clip_id)),
        ClipContent::Shape(_) => return Err(OpError::ShapeClipHasNoAudio(clip_id)),
        ClipContent::Model(_) => return Err(OpError::ModelClipHasNoAudio(clip_id)),
        ClipContent::Particles(_) => return Err(OpError::ParticleClipHasNoAudio(clip_id)),
        ClipContent::Media if clip.picture_only => {
            return Err(OpError::PictureOnlyClipHasNoAudio(clip_id));
        }
        ClipContent::Media | ClipContent::SampleAudio(_) | ClipContent::Composite(_) => {}
    }
    let clip_duration = doc.clip_duration(clip)?;
    validate_clip_audio_values(
        clip_id,
        gain_tenth_db,
        fade_in_frames,
        fade_out_frames,
        clip_duration,
    )?;
    let clip = &mut doc.tracks[track_index].clips[clip_index];
    clip.audio_gain_tenth_db = gain_tenth_db;
    clip.audio_fade_in_frames = fade_in_frames;
    clip.audio_fade_out_frames = fade_out_frames;
    Ok(())
}

fn model_clip_mut(doc: &mut Document, clip: ClipId) -> Result<&mut ModelClip, OpError> {
    let (track, index) = find_clip(doc, clip)?;
    match &mut doc.tracks[track].clips[index].content {
        ClipContent::Model(model) => Ok(model),
        _ => Err(OpError::InvalidModel {
            clip,
            reason: "only a model clip can have a screen or camera",
        }),
    }
}

pub(crate) fn find_clip(doc: &Document, id: ClipId) -> Result<(usize, usize), OpError> {
    doc.tracks
        .iter()
        .enumerate()
        .find_map(|(track_index, track)| {
            track
                .clips
                .iter()
                .position(|clip| clip.id == id)
                .map(|clip_index| (track_index, clip_index))
        })
        .ok_or(OpError::MissingClip(id))
}

/// The source frame that plays at `project_offset`, when a split can fall there,
/// so that the two halves go on showing exactly what the whole did.
///
/// Several frames map to the same offset when the source runs faster than the
/// timeline, and [`find_source_boundary`] may choose a neighbour. It must keep
/// doing so for recordings: saved histories are checked by applying their edits
/// again, so an edit's result cannot change.
fn playing_boundary(
    source: &std::ops::Range<TimeCode>,
    project_offset: TimeCode,
    source_fps: crate::Rational,
    project_fps: crate::Rational,
) -> Option<TimeCode> {
    let offset = map_frames_with_rounding(
        project_offset,
        project_fps,
        source_fps,
        FrameRounding::Floor,
    )
    .ok()?;
    let at = source.start.checked_add(offset)?;
    let left = map_source_range_to_project(source.start..at, source_fps, project_fps).ok()?;
    (source.start < at && at < source.end && left == project_offset).then_some(at)
}

pub(crate) fn find_source_boundary(
    source: std::ops::Range<TimeCode>,
    project_offset: TimeCode,
    source_fps: crate::Rational,
    project_fps: crate::Rational,
) -> Option<TimeCode> {
    let mut low = source.start.0.checked_add(1)?;
    let mut high = source.end.0.checked_sub(1)?;
    while low <= high {
        let middle = low + (high - low) / 2;
        let candidate = TimeCode(middle);
        let mapped =
            map_source_range_to_project(source.start..candidate, source_fps, project_fps).ok()?;
        match mapped.cmp(&project_offset) {
            std::cmp::Ordering::Less => low = middle.checked_add(1)?,
            std::cmp::Ordering::Greater => high = middle.checked_sub(1)?,
            std::cmp::Ordering::Equal => return Some(candidate),
        }
    }
    None
}

fn validate_asset(asset: &MediaAsset) -> Result<(), OpError> {
    if !asset.fps.is_valid() {
        return Err(OpError::InvalidAssetRate(asset.id));
    }
    if asset.duration <= TimeCode::ZERO {
        return Err(OpError::InvalidAssetDuration(asset.id));
    }
    if asset
        .resolution
        .is_some_and(|(width, height)| width == 0 || height == 0)
    {
        return Err(OpError::InvalidResolution);
    }
    validate_source_fingerprint(asset.id, &asset.source_fingerprint)?;
    validate_color_description(&asset.color_description)?;
    // IN1 §4.4 rule 30: guards the programmatic path, for the same reason the
    // line above it exists. A hand-edited project file is caught one layer
    // earlier, at `deserialize_confidence_basis_points`.
    if let Some(assumed_from) = &asset.assumed_from {
        validate_color_description(assumed_from)?;
    }
    Ok(())
}

fn validate_source_fingerprint(
    asset: AssetId,
    fingerprint: &MediaSourceFingerprint,
) -> Result<(), OpError> {
    match (&fingerprint.content_sha256, fingerprint.byte_len) {
        (None, None) => Ok(()),
        (Some(_), None) | (None, Some(_)) => Err(OpError::SourceFingerprintIncomplete { asset }),
        (Some(hash), Some(byte_len)) => {
            if hash.len() != 64
                || !hash
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            {
                return Err(OpError::InvalidSourceFingerprintHash { asset });
            }
            if byte_len == 0 {
                return Err(OpError::InvalidSourceFingerprintByteLength { asset });
            }
            Ok(())
        }
    }
}

fn validate_color_description(color_description: &ColorDescription) -> Result<(), OpError> {
    if color_description.confidence_basis_points > COLOR_CONFIDENCE_MAX_BASIS_POINTS {
        return Err(OpError::ColorConfidenceOutOfRange {
            actual: color_description.confidence_basis_points,
        });
    }
    Ok(())
}

fn validate_freeze_source_frame(asset: &MediaAsset, source_frame: TimeCode) -> Result<(), OpError> {
    if source_frame < TimeCode::ZERO || source_frame >= asset.duration {
        return Err(OpError::FreezeSourceFrameOutOfRange {
            asset: asset.id,
            source_frame,
            duration: asset.duration,
        });
    }
    Ok(())
}

fn validate_effect(effect: &Effect) -> Result<(), OpError> {
    let Some(descriptor) = crate::effect_descriptor(&effect.name) else {
        return Err(OpError::UnknownEffect(effect.name.clone()));
    };
    if effect.name == "cube_lut"
        && !matches!(effect.parameters.get("path"), Some(ParamValue::Text(path)) if !path.trim().is_empty())
    {
        return Err(OpError::MissingCubeLutPath);
    }
    for (name, value) in &effect.parameters {
        if effect.name == "cube_lut" && name == "path" {
            continue;
        }
        validate_described_effect_parameter(descriptor, name, value)?;
    }
    for name in effect.keyframes.keys() {
        if descriptor.parameter(name).is_none() {
            return Err(OpError::UnknownEffectParam {
                effect: effect.name.clone(),
                name: name.clone(),
            });
        }
    }
    Ok(())
}

fn validate_effect_automation(
    clip: ClipId,
    clip_duration: TimeCode,
    effect: &Effect,
) -> Result<(), OpError> {
    let descriptor = crate::effect_descriptor(&effect.name)
        .ok_or_else(|| OpError::UnknownEffect(effect.name.clone()))?;
    for (name, curve) in &effect.keyframes {
        let parameter = descriptor
            .parameter(name)
            .ok_or_else(|| OpError::UnknownEffectParam {
                effect: effect.name.clone(),
                name: name.clone(),
            })?;
        validate_curve(
            clip,
            clip_duration,
            effect.id,
            &effect.name,
            parameter,
            name,
            curve,
        )?;
    }
    if let Some(curve) = &effect.enabled_curve {
        validate_enabled_curve(&effect.name, curve, clip_duration)?;
    }
    validate_curve_keyframe_policy(&effect.name, &effect.keyframes)?;
    Ok(())
}

/// MO1 R4/R13: the sibling `enabled_curve` carries values 0..1 under every
/// interpolation — non-`Hold` kinds act as a step (the ≥ 1 test in
/// `is_enabled_at`), so no hold-only refusal applies. As a keep-outside
/// owner it validates ordered-only with no outside check.
fn validate_enabled_curve(
    effect_name: &str,
    curve: &AutomationCurve,
    duration: TimeCode,
) -> Result<(), OpError> {
    validate_motion_curve(effect_name, ENABLED_CURVE_NAME, curve, duration)?;
    curve
        .validate_ordered()
        .map_err(|error| OpError::InvalidEffectAutomation {
            effect: effect_name.to_owned(),
            name: "enabled".to_owned(),
            reason: error.to_string(),
        })?;
    for keyframe in &curve.keyframes {
        if !(0..=1).contains(&keyframe.value) {
            return Err(OpError::EffectParamOutOfRange {
                effect: effect_name.to_owned(),
                name: "enabled".to_owned(),
                min: 0,
                max: 1,
                actual: keyframe.value,
            });
        }
    }
    Ok(())
}

/// MO1 R5/R13/R18: the clip sibling `enabled_curve` validates ordered-only
/// with no outside check, and values 0..1 exactly as the R4 sibling — R5's
/// "(values 0..1...)" and R18's "Values 0..1" both bind; the ≥ 1 test still
/// resolves every value at read time. Violations reuse the effect-scoped
/// variants verbatim — R30 admits no fitting clip-scoped variant, and nothing
/// downstream parses the `effect` field, so the clip identifier rides there
/// (`"clip 1"`) with the `"enabled"` name.
fn validate_clip_enabled_curve(clip: ClipId, curve: &AutomationCurve) -> Result<(), OpError> {
    if curve.motion.is_some() {
        return Err(OpError::InvalidEffectAutomation {
            effect: format!("clip {}", clip.0),
            name: ENABLED_CURVE_NAME.to_owned(),
            reason: crate::AutomationCurveError::InvalidMotionOwner.to_string(),
        });
    }
    curve
        .validate_ordered()
        .map_err(|error| OpError::InvalidEffectAutomation {
            effect: format!("clip {}", clip.0),
            name: "enabled".to_owned(),
            reason: error.to_string(),
        })?;
    for keyframe in &curve.keyframes {
        if !(0..=1).contains(&keyframe.value) {
            return Err(OpError::EffectParamOutOfRange {
                effect: format!("clip {}", clip.0),
                name: "enabled".to_owned(),
                min: 0,
                max: 1,
                actual: keyframe.value,
            });
        }
    }
    Ok(())
}

fn validate_motion_curve(
    effect: &str,
    name: &str,
    curve: &AutomationCurve,
    duration: TimeCode,
) -> Result<(), OpError> {
    if curve.motion.is_none() {
        return Ok(());
    }
    let invalid = |reason| OpError::InvalidEffectAutomation {
        effect: effect.to_owned(),
        name: name.to_owned(),
        reason,
    };
    if !crate::MOTION_EFFECT_NAMES.contains(&effect) {
        return Err(invalid(
            "Only motion effects support fitting to clip length.".into(),
        ));
    }
    curve.validate_motion(duration).map_err(invalid)
}

#[allow(clippy::too_many_arguments)]
fn validate_curve(
    clip: ClipId,
    clip_duration: TimeCode,
    effect_id: EffectId,
    effect_name: &str,
    descriptor: &crate::EffectParameterDescriptor,
    name: &str,
    curve: &AutomationCurve,
) -> Result<(), OpError> {
    // MO1 R13: keep-outside owners (every clip effect — clips reject audio
    // effects outright) validate ordered-only with no outside check, so
    // negative `at` from a trim-in and keys past a trimmed end both pass;
    // audio owners keep strict `validate` and the outside arm, so
    // `EffectKeyframeOutsideClip` is raised only for audio-effect owners.
    // Hold-only and value-range policies apply exactly as today, both sides.
    validate_motion_curve(effect_name, name, curve, clip_duration)?;
    let audio_owner = crate::is_audio_effect(effect_name);
    let structural = if audio_owner {
        curve.validate()
    } else {
        curve.validate_ordered()
    };
    structural.map_err(|error| OpError::InvalidEffectAutomation {
        effect: effect_name.to_owned(),
        name: name.to_owned(),
        reason: error.to_string(),
    })?;
    if is_hold_only_parameter(effect_name, name) {
        for keyframe in &curve.keyframes {
            if keyframe.interpolation != KeyframeInterpolation::Hold {
                return Err(OpError::NonHoldKeyframeParameter {
                    effect: effect_name.to_owned(),
                    name: name.to_owned(),
                });
            }
        }
    }
    for keyframe in &curve.keyframes {
        if audio_owner && keyframe.at >= clip_duration {
            return Err(OpError::EffectKeyframeOutsideClip {
                clip,
                effect: effect_id,
                name: name.to_owned(),
                at: keyframe.at,
                duration: clip_duration,
            });
        }
        validate_described_effect_parameter(
            crate::effect_descriptor(effect_name).expect("registered effect"),
            name,
            &ParamValue::Integer(keyframe.value),
        )?;
        debug_assert!((descriptor.min..=descriptor.max).contains(&keyframe.value));
    }
    Ok(())
}

/// Whether one effect parameter accepts `Hold` keyframes only.
///
/// CC3 §6 policy 1 covers `{curve}_point_count`, which switches a whole curve
/// discontinuously. CC4 §6 adds a LUT node's `lut_asset_id` and
/// `input_encoding_token`: interpolating between two asset ids or two transfer
/// functions is meaningless, so the same typed rejection applies. CC5 §5.1
/// generalizes the same rule to a matte's tokens and counts — `matte_enabled`,
/// `matte_window_count`, `matte_combine_token`, `matte_invert`, and each
/// window's `shape_token` and `invert` — on the four matte-capable kinds.
/// Every other matte control, including the mix, the window geometry, and
/// every qualifier scalar, keeps every interpolation.
///
/// A mask's `window_count` and `combine_token`, and each of its windows'
/// `shape_token` and `invert`, follow the matte rule, and so does a chroma
/// key's `method_token`.
///
/// AU2 §2.2 adds an audio branch: on any [`is_audio_effect`] name, `bypass`,
/// `detector`, and `true_peak` are hold-only and nothing else is — a frequency,
/// a gain, a Q, and a time constant all keep every interpolation.
/// AU5 §2.2 rule 12 adds `harmonic_count` to that branch: a fractional number
/// of hum notches is meaningless, so the cascade's section count is a switch.
/// AU4 §2.6 rule 38: `pub` and re-exported from `lib.rs` so the mixer chain
/// pane's parameter combo can filter with it — its first reader outside core.
/// AU4 adds no new entry to it: none of the five curve owners is a switch.
#[must_use]
pub fn is_hold_only_parameter(effect_name: &str, name: &str) -> bool {
    // A seed selects a complete pattern. Interpolating it would replace
    // the field on every frame and exceed the proven curve value range.
    if effect_name == crate::PARTICLE_EFFECT {
        return name == "seed";
    }
    if crate::is_audio_effect(effect_name) {
        return matches!(name, "bypass" | "detector" | "true_peak" | "harmonic_count");
    }
    if effect_name == "mask" {
        return crate::mask_windows::is_hold_only_mask_parameter(name);
    }
    if effect_name == "chroma_key" {
        return name == crate::KEY_METHOD_PARAMETER;
    }
    let Some(kind) = crate::ColorNodeKind::from_effect_name(effect_name) else {
        return false;
    };
    if kind == crate::ColorNodeKind::Curves
        && crate::ColorCurveChannel::ALL
            .into_iter()
            .any(|curve| curve.point_count_parameter() == name)
    {
        return true;
    }
    if kind.is_lut()
        && (name == crate::LUT_ASSET_ID_PARAMETER || name == crate::LUT_INPUT_ENCODING_PARAMETER)
    {
        return true;
    }
    kind.supports_matte() && crate::is_hold_only_matte_parameter(name)
}

/// Reject a `color_curves` node whose stored static points are not strictly
/// increasing in `x` over a curve's active prefix (CC3 §2.3).
///
/// Points at index `>= point_count` are ignored, so their colliding
/// `(10000, 10000)` neutrals stay legal.
fn validate_color_curve_points(effect: &Effect) -> Result<(), OpError> {
    if let Some(violation) = crate::color_curve_order_violation(effect) {
        return Err(OpError::InvalidCurvePoints {
            effect: effect.name.clone(),
            curve: violation.curve.name().to_owned(),
            index: violation.index,
            previous_x: violation.previous_x,
            x: violation.x,
        });
    }
    Ok(())
}

/// Enforce the CC3 §6 curve keyframing policies over a complete automation map.
///
/// Whole-curve steps keyframe `{curve}_point_count`; point-wise interpolation
/// keyframes coordinates at a constant point count. Mixing them - a
/// `point_count` with more than one keyframe while any coordinate of the same
/// curve is animated - would resolve point lists nobody authored.
fn validate_curve_keyframe_policy(
    effect_name: &str,
    keyframes: &BTreeMap<String, AutomationCurve>,
) -> Result<(), OpError> {
    if crate::ColorNodeKind::from_effect_name(effect_name) != Some(crate::ColorNodeKind::Curves) {
        return Ok(());
    }
    for curve in crate::ColorCurveChannel::ALL {
        let animated_point_count = keyframes
            .get(curve.point_count_parameter())
            .is_some_and(|automation| automation.keyframes.len() > 1);
        if !animated_point_count {
            continue;
        }
        let animated_coordinate = curve.parameter_names().iter().skip(1).any(|name| {
            keyframes
                .get(*name)
                .is_some_and(|automation| !automation.keyframes.is_empty())
        });
        if animated_coordinate {
            return Err(OpError::CurvePointCountAnimatedWithPoints {
                effect: effect_name.to_owned(),
                curve: curve.name().to_owned(),
            });
        }
    }
    Ok(())
}

fn validate_effect_parameter(effect: &str, name: &str, value: &ParamValue) -> Result<(), OpError> {
    if effect == "cube_lut" && name == "path" {
        return match value {
            ParamValue::Text(path) if !path.trim().is_empty() => Ok(()),
            ParamValue::Text(_) | ParamValue::Integer(_) | ParamValue::Boolean(_) => {
                Err(OpError::MissingCubeLutPath)
            }
        };
    }
    let Some(descriptor) = crate::effect_descriptor(effect) else {
        return Err(OpError::UnknownEffect(effect.to_owned()));
    };
    validate_described_effect_parameter(descriptor, name, value)
}

fn validate_described_effect_parameter(
    effect: crate::EffectDescriptor,
    name: &str,
    value: &ParamValue,
) -> Result<(), OpError> {
    let Some(parameter) = effect.parameter(name) else {
        return Err(OpError::UnknownEffectParam {
            effect: effect.name.to_owned(),
            name: name.to_owned(),
        });
    };
    let ParamValue::Integer(actual) = value else {
        return Err(OpError::InvalidEffectParamType {
            effect: effect.name.to_owned(),
            name: name.to_owned(),
        });
    };
    if !(parameter.min..=parameter.max).contains(actual) {
        return Err(OpError::EffectParamOutOfRange {
            effect: effect.name.to_owned(),
            name: name.to_owned(),
            min: parameter.min,
            max: parameter.max,
            actual: *actual,
        });
    }
    Ok(())
}

fn validate_transition(
    clip: &Clip,
    clip_duration: TimeCode,
    transition: &Transition,
) -> Result<(), OpError> {
    let Some(descriptor) = crate::transition_descriptor(&transition.name) else {
        return Err(OpError::UnknownTransition(transition.name.to_string()));
    };
    // MO2 R18: an opaque colour fade would occlude the below-stack the
    // adjustment's look needs.
    if clip.content == ClipContent::Adjustment
        && matches!(
            descriptor.shading,
            crate::TransitionShading::FadeFromColor { .. }
        )
    {
        return Err(OpError::TransitionUnsupportedOnAdjustment {
            clip: clip.id,
            transition: transition.name.to_string(),
        });
    }
    if transition.duration <= TimeCode::ZERO {
        return Err(OpError::InvalidTransitionDuration {
            clip: clip.id,
            duration: transition.duration,
        });
    }
    if transition.duration > clip_duration {
        return Err(OpError::TransitionTooLong {
            clip: clip.id,
            duration: transition.duration,
            clip_duration,
        });
    }
    Ok(())
}

fn validate_clip_audio(clip: &Clip, clip_duration: TimeCode) -> Result<(), OpError> {
    if !clip.content.can_carry_audio()
        && (clip.audio_gain_tenth_db != 0
            || clip.audio_fade_in_frames != TimeCode::ZERO
            || clip.audio_fade_out_frames != TimeCode::ZERO
            || clip.audio_gain_curve.is_some())
    {
        return match clip.content {
            ClipContent::Title(_) => Err(OpError::TitleClipHasNoAudio(clip.id)),
            ClipContent::Freeze(_) => Err(OpError::FreezeClipHasNoAudio(clip.id)),
            ClipContent::Adjustment => Err(OpError::AdjustmentClipHasNoAudio(clip.id)),
            ClipContent::Solid(_) => Err(OpError::SolidClipHasNoAudio(clip.id)),
            ClipContent::Shape(_) => Err(OpError::ShapeClipHasNoAudio(clip.id)),
            ClipContent::Model(_) => Err(OpError::ModelClipHasNoAudio(clip.id)),
            ClipContent::Particles(_) => Err(OpError::ParticleClipHasNoAudio(clip.id)),
            ClipContent::Media | ClipContent::SampleAudio(_) | ClipContent::Composite(_) => Ok(()),
        };
    }
    if let Some(curve) = &clip.audio_gain_curve {
        validate_clip_gain_curve(clip.id, curve, clip_duration)?;
    }
    validate_clip_audio_values(
        clip.id,
        clip.audio_gain_tenth_db,
        clip.audio_fade_in_frames,
        clip.audio_fade_out_frames,
        clip_duration,
    )
}

fn validate_clip_audio_values(
    clip: ClipId,
    gain_tenth_db: i32,
    fade_in_frames: TimeCode,
    fade_out_frames: TimeCode,
    clip_duration: TimeCode,
) -> Result<(), OpError> {
    if !(crate::CLIP_GAIN_MIN..=crate::CLIP_GAIN_MAX).contains(&gain_tenth_db) {
        return Err(OpError::AudioGainOutOfRange {
            clip,
            gain_tenth_db,
        });
    }
    for (name, frames) in [("fade-in", fade_in_frames), ("fade-out", fade_out_frames)] {
        if frames < TimeCode::ZERO {
            return Err(OpError::NegativeAudioFade { clip, name, frames });
        }
    }
    let fade_total = fade_in_frames
        .checked_add(fade_out_frames)
        .ok_or(OpError::TimeOverflow)?;
    if fade_total > clip_duration {
        return Err(OpError::AudioFadesTooLong {
            clip,
            fade_in_frames,
            fade_out_frames,
            fade_total,
            clip_duration,
        });
    }
    Ok(())
}

fn validate_marker(marker: &Marker) -> Result<(), OpError> {
    if marker.position < TimeCode::ZERO {
        return Err(OpError::NegativeMarkerPosition(marker.position));
    }
    if marker.color_token >= MARKER_COLOR_TOKEN_COUNT {
        return Err(OpError::InvalidMarkerColor {
            actual: marker.color_token,
            maximum_exclusive: MARKER_COLOR_TOKEN_COUNT,
        });
    }
    Ok(())
}

fn validate_title_parameter(name: &str, value: &ParamValue) -> Result<(), OpError> {
    let descriptor = title_parameter_descriptor(name)
        .ok_or_else(|| OpError::UnknownTitleParam(name.to_owned()))?;
    match (descriptor.kind, value) {
        (TitleParameterKind::Text { maximum_characters }, ParamValue::Text(text)) => {
            if text.chars().count() > maximum_characters {
                return Err(OpError::TitleTextTooLong {
                    maximum: maximum_characters,
                });
            }
        }
        (TitleParameterKind::Integer { min, max }, ParamValue::Integer(actual)) => {
            if !(min..=max).contains(actual) {
                return Err(OpError::TitleParamOutOfRange {
                    name: name.to_owned(),
                    min,
                    max,
                    actual: *actual,
                });
            }
        }
        (TitleParameterKind::Boolean, ParamValue::Boolean(_)) => {}
        (TitleParameterKind::Position, ParamValue::Text(position)) => {
            if position.parse::<TitlePosition>().is_err() {
                return Err(OpError::InvalidTitleParamType {
                    name: name.to_owned(),
                });
            }
        }
        (TitleParameterKind::Alignment, ParamValue::Text(alignment)) => {
            if alignment.parse::<TitleAlignment>().is_err() {
                return Err(OpError::InvalidTitleParamType {
                    name: name.to_owned(),
                });
            }
        }
        (TitleParameterKind::CaptionPreset, ParamValue::Text(preset)) => {
            if preset != "none" && preset.parse::<CaptionPreset>().is_err() {
                return Err(OpError::InvalidTitleParamType {
                    name: name.to_owned(),
                });
            }
        }
        _ => {
            return Err(OpError::InvalidTitleParamType {
                name: name.to_owned(),
            });
        }
    }
    Ok(())
}

/// A curve of title values, each held to the range of the parameter `name`.
fn validate_title_curve(clip: ClipId, name: &str, curve: &AutomationCurve) -> Result<(), OpError> {
    let ordered = if curve.motion.is_some() {
        Err(crate::AutomationCurveError::InvalidMotionOwner)
    } else {
        curve.validate_ordered()
    };
    ordered.map_err(|error| OpError::InvalidEffectAutomation {
        effect: format!("title clip {clip}"),
        name: name.to_owned(),
        reason: error.to_string(),
    })?;
    curve
        .keyframes
        .iter()
        .try_for_each(|key| validate_title_parameter(name, &ParamValue::Integer(key.value)))
}

fn validate_title(clip: ClipId, title: &Title, duration: TimeCode) -> Result<(), OpError> {
    if let Some(curve) = title.words_revealed_curve.as_deref() {
        validate_title_curve(clip, "words_revealed", curve)?;
    }
    if let Some(lettering) = &title.lettering {
        if let Some(curve) = &lettering.spacing_curve {
            validate_title_curve(clip, "letter_spacing", curve)?;
        }
        lettering
            .validate()
            .map_err(|bad| OpError::TitleParamOutOfRange {
                name: bad.name.to_owned(),
                min: bad.min,
                max: bad.max,
                actual: bad.actual,
            })?;
    }
    for descriptor in crate::TITLE_PARAMETER_DESCRIPTORS {
        let value = crate::title_parameter_value(title, descriptor.name)
            .expect("every title descriptor has a typed value");
        validate_title_parameter(descriptor.name, &value)?;
    }
    if let Some(preset) = title.caption_preset {
        // A preset supplies the default position. Caption plans can place
        // the same typography above a subject or an existing lower third.
        let resolved = preset.title("");
        if title.font_size_token != resolved.font_size_token
            || title.color_token != resolved.color_token
            || title.alignment != resolved.alignment
            || title.background_scrim != resolved.background_scrim
        {
            return Err(OpError::CaptionPresetMismatch { clip, preset });
        }
    }
    for (name, frames) in [
        ("fade_in_frames", title.fade_in_frames),
        ("fade_out_frames", title.fade_out_frames),
    ] {
        if frames > duration {
            return Err(OpError::TitleFadeTooLong {
                clip,
                name,
                frames,
                duration,
            });
        }
    }
    Ok(())
}

fn validate_title_range(source: &std::ops::Range<TimeCode>) -> Result<(), OpError> {
    if source.start < TimeCode::ZERO || source.end <= source.start {
        return Err(OpError::InvalidSourceRange {
            start: source.start.0,
            end: source.end.0,
        });
    }
    Ok(())
}

fn validate_source_range(
    asset: &MediaAsset,
    source: &std::ops::Range<TimeCode>,
) -> Result<(), OpError> {
    if source.start < TimeCode::ZERO || source.end <= source.start {
        return Err(OpError::InvalidSourceRange {
            start: source.start.0,
            end: source.end.0,
        });
    }
    if source.end > asset.duration {
        return Err(OpError::SourceOutOfBounds {
            asset: asset.id,
            end: source.end,
            duration: asset.duration,
        });
    }
    Ok(())
}

/// Whether a clip may use this source range: inside its asset for media, and
/// merely non-empty and non-negative for everything else.
fn validate_clip_range(
    doc: &Document,
    clip: &Clip,
    source: &std::ops::Range<TimeCode>,
) -> Result<(), OpError> {
    if clip.content.is_media() {
        let asset = doc
            .asset(clip.asset)
            .ok_or(OpError::MissingAsset(clip.asset))?;
        validate_source_range(asset, source)
    } else {
        validate_title_range(source)
    }
}

fn validate_track_compatibility(asset: &MediaAsset, track: &crate::Track) -> Result<(), OpError> {
    if asset.kind.supports(track.kind) {
        Ok(())
    } else {
        Err(OpError::IncompatibleTrack {
            asset: asset.id,
            track: match track.kind {
                crate::TrackKind::Video => "video",
                crate::TrackKind::Audio => "audio",
            },
            track_id: track.id,
        })
    }
}

#[allow(clippy::too_many_lines)]
pub(crate) fn validate_document(doc: &Document) -> Result<(), OpError> {
    #[cfg(feature = "history-metrics")]
    crate::undo::metrics::validation();
    if !doc.fps.is_valid() {
        return Err(OpError::InvalidProjectRate);
    }
    if doc.resolution.0 == 0 || doc.resolution.1 == 0 {
        return Err(OpError::InvalidResolution);
    }
    if doc.imported_from.len() > crate::DOCUMENT_MAX_IMPORT_RECORDS {
        return Err(OpError::InvalidImportRecord("too many records"));
    }
    for record in &doc.imported_from {
        record.validate().map_err(OpError::InvalidImportRecord)?;
    }
    for color_description in [
        &doc.color_context.working,
        &doc.color_context.monitoring,
        &doc.color_context.delivery,
    ] {
        validate_color_description(color_description)?;
    }

    doc.color_context.validate_management()?;
    let management = &doc.color_context.management;
    let mut asset_ids = HashSet::new();
    for asset in &doc.media_pool {
        if !asset_ids.insert(asset.id) {
            return Err(OpError::DuplicateAsset(asset.id));
        }
        validate_asset(asset)?;
        if matches!(
            management.sources.get(&asset.id),
            Some(crate::SourceInterpretation::Explicit { .. })
        ) {
            management.resolve_source(asset)?;
        }
        if asset.remote_locator.is_some()
            && (!asset.path.as_os_str().is_empty()
                || !asset.source_fingerprint.is_unknown()
                || !doc
                    .imported_from
                    .iter()
                    .any(|record| record.estimated_asset(asset.id)))
        {
            return Err(OpError::InvalidImportRecord(
                "a preserved remote locator requires an estimated asset, empty playback path and unknown fingerprint",
            ));
        }
    }

    if let Some(&asset) = management.sources.keys().find(|id| !asset_ids.contains(id)) {
        return Err(OpError::InvalidColorManagement {
            field: "sources",
            observed: asset.to_string(),
            allowed: "an asset in the media pool",
            asset: Some(asset),
        });
    }

    doc.validate_blender_scenes()?;
    let model_assets = doc.validate_model_assets()?;
    let mut lut_asset_ids = HashSet::new();
    for asset in &doc.lut_assets {
        if !lut_asset_ids.insert(asset.id) {
            return Err(OpError::DuplicateLutAsset(asset.id));
        }
        crate::validate_lut_asset(asset)?;
    }

    validate_catalog(doc)?;
    for timeline in doc.timelines() {
        crate::track_matte::validate(timeline)?;
        crate::parenting::validate(timeline)?;
    }
    validate_composites(doc)?;

    let mut track_ids = HashSet::new();
    let mut clip_ids = HashSet::new();
    let mut link_ids = HashMap::new();
    let mut decoded = HashMap::new();
    for timeline in doc.timelines() {
        validate_timeline(timeline, &mut track_ids, &mut clip_ids, &model_assets)?;
        for clip in timeline.tracks.iter().flat_map(|track| &track.clips) {
            if let Some(audio) = clip.sample_audio()
                && decoded
                    .insert(clip.asset, audio.decoded_frames)
                    .is_some_and(|n| n != audio.decoded_frames)
            {
                return Err(crate::sample_audio::invalid(
                    clip.id,
                    "decoded lengths disagree for this recording",
                ));
            }
            let Some(link) = clip.link else { continue };
            if *link_ids.entry(link).or_insert(timeline.id) != timeline.id {
                return Err(OpError::LinkAcrossTimelines(link));
            }
        }
    }
    crate::motion_track::validate(doc)?;
    Ok(())
}

/// One timeline's tracks, clips, markers, duration and mix. Track and clip ids
/// are collected across calls because they are unique across the project.
#[allow(clippy::too_many_lines)]
fn validate_timeline(
    timeline: Timeline<'_>,
    track_ids: &mut HashSet<TrackId>,
    clip_ids: &mut HashSet<ClipId>,
    model_assets: &HashMap<ModelAssetId, &ModelAsset>,
) -> Result<(), OpError> {
    let doc = timeline.project;
    if !timeline.fps.is_valid() {
        return Err(OpError::InvalidProjectRate);
    }
    if timeline.resolution.0 == 0 || timeline.resolution.1 == 0 {
        return Err(OpError::InvalidResolution);
    }
    let mut expected_duration = TimeCode::ZERO;
    for track in timeline.tracks {
        if !track_ids.insert(track.id) {
            return Err(OpError::DuplicateTrack(track.id));
        }
        if track
            .name
            .as_ref()
            .is_some_and(|name| name.len() > crate::TRACK_NAME_MAX_BYTES)
        {
            return Err(OpError::TrackNameTooLong(track.id));
        }
        let mut previous: Option<(&Clip, TimeCode)> = None;
        for clip in &track.clips {
            if !clip_ids.insert(clip.id) {
                return Err(OpError::DuplicateClip(clip.id));
            }
            if clip.picture_only && (track.kind != TrackKind::Video || !clip.content.is_media()) {
                return Err(OpError::InvalidPictureOnlyClip(clip.id));
            }
            if clip.timeline_start < TimeCode::ZERO {
                return Err(OpError::NegativeTimelinePosition(clip.timeline_start));
            }
            match &clip.content {
                ClipContent::SampleAudio(audio) => sample::validate(timeline, track, clip, audio)?,
                ClipContent::Media => {
                    let asset = doc
                        .asset(clip.asset)
                        .ok_or(OpError::MissingAsset(clip.asset))?;
                    validate_track_compatibility(asset, track)?;
                    validate_source_range(asset, &clip.source_range)?;
                    validate_clip_speed(clip.speed_percent)?;
                }
                ClipContent::Title(title) => {
                    if track.kind != TrackKind::Video {
                        return Err(OpError::TitleOnAudioTrack(track.id));
                    }
                    validate_title_range(&clip.source_range)?;
                    let duration = timeline.clip_duration(clip)?;
                    validate_title(clip.id, title, duration)?;
                }
                ClipContent::Freeze(freeze) => {
                    if track.kind != TrackKind::Video {
                        return Err(OpError::FreezeOnAudioTrack(track.id));
                    }
                    let asset = doc
                        .asset(clip.asset)
                        .ok_or(OpError::MissingAsset(clip.asset))?;
                    validate_track_compatibility(asset, track)?;
                    validate_freeze_source_frame(asset, freeze.source_frame)?;
                    validate_title_range(&clip.source_range)?;
                }
                ClipContent::Adjustment => {
                    if track.kind != TrackKind::Video {
                        return Err(OpError::AdjustmentOnAudioTrack(track.id));
                    }
                    validate_title_range(&clip.source_range)?;
                }
                ClipContent::Solid(_) => {
                    if track.kind != TrackKind::Video {
                        return Err(OpError::SolidOnAudioTrack(track.id));
                    }
                    validate_title_range(&clip.source_range)?;
                }
                ClipContent::Shape(_) => {
                    if track.kind != TrackKind::Video {
                        return Err(OpError::ShapeOnAudioTrack(track.id));
                    }
                    validate_title_range(&clip.source_range)?;
                }
                ClipContent::Model(model) => {
                    model.validate(clip.id, model_assets.get(&model.asset()).copied())?;
                    if track.kind != TrackKind::Video {
                        return Err(OpError::ModelOnAudioTrack(track.id));
                    }
                    validate_title_range(&clip.source_range)?;
                }
                ClipContent::Particles(_) => {
                    if track.kind != TrackKind::Video {
                        return Err(OpError::ParticleOnAudioTrack(track.id));
                    }
                    validate_title_range(&clip.source_range)?;
                }
                ClipContent::Composite(_) => {
                    validate_title_range(&clip.source_range)?;
                    validate_clip_speed(clip.speed_percent)?;
                }
            }
            if clip.content.is_span() && clip.speed_percent != 100 {
                return Err(OpError::SpeedOnNonMediaClip(clip.id));
            }
            remap::validate(timeline, clip, track.kind)?;
            let clip_duration = timeline.clip_duration(clip)?;
            if clip_duration <= TimeCode::ZERO {
                return Err(OpError::ZeroProjectDuration(clip.id));
            }
            let clip_end = clip
                .timeline_start
                .checked_add(clip_duration)
                .ok_or(OpError::TimeOverflow)?;
            let mut effect_ids = HashSet::new();
            for effect in &clip.effects {
                if !effect_ids.insert(effect.id) {
                    return Err(OpError::DuplicateEffect {
                        clip: clip.id,
                        effect: effect.id,
                    });
                }
                if is_audio_effect(&effect.name) {
                    return Err(OpError::AudioEffectOnClip {
                        clip: clip.id,
                        effect: effect.name.clone(),
                    });
                }
                // MO2 R8/R18: a document invariant, so initial effects,
                // Add/InsertEffect, CopyClipAttributes, load and replay all
                // refuse it — disabled or not.
                if clip.content == ClipContent::Adjustment
                    && matches!(effect.name.as_str(), "chroma_key" | "corner_pin")
                {
                    return Err(OpError::EffectUnsupportedOnAdjustment {
                        clip: clip.id,
                        effect: effect.name.clone(),
                    });
                }
                validate_effect(effect)?;
                validate_lut_node_references(doc, clip.id, effect)?;
                validate_color_curve_points(effect)?;
                validate_effect_automation(clip.id, clip_duration, effect)?;
                if doc.color_context.management.working_reference.space
                    == crate::WorkingSpace::Hdr2020
                {
                    crate::color_domain::validate_qualifier(clip, effect, clip_duration)?;
                }
            }
            crate::shape::validate(clip)?;
            crate::particles::validate(clip)?;
            crate::model_look::validate(clip)?;
            let color_nodes = crate::managed_color_node_count(&clip.effects);
            if color_nodes > crate::COLOR_NODE_LIMIT_PER_LAYER {
                return Err(OpError::TooManyColorNodes {
                    clip: clip.id,
                    limit: crate::COLOR_NODE_LIMIT_PER_LAYER,
                    actual: color_nodes,
                });
            }
            let lut_nodes = crate::lut_node_count(&clip.effects);
            if lut_nodes > crate::LUT_NODE_LIMIT_PER_LAYER {
                return Err(OpError::TooManyLutNodes {
                    clip: clip.id,
                    limit: crate::LUT_NODE_LIMIT_PER_LAYER,
                    actual: lut_nodes,
                });
            }
            if let Some(violation) = crate::color_stage_order_violation(&clip.effects) {
                return Err(stage_order_error(clip.id, &violation));
            }
            if let Some(transition) = &clip.transition_in {
                validate_transition(clip, clip_duration, transition)?;
            }
            validate_clip_audio(clip, clip_duration)?;
            if let Some(curve) = &clip.enabled_curve {
                validate_clip_enabled_curve(clip.id, curve)?;
            }
            if let Some((previous_clip, previous_end)) = previous {
                sample::check_order(previous_clip, previous_end, clip, track.id, timeline.fps)?;
            }
            previous = Some((clip, clip_end));
            expected_duration = expected_duration.max(clip_end);
        }
    }

    let mut marker_ids = HashSet::new();
    let mut previous_marker: Option<&Marker> = None;
    for marker in timeline.markers {
        if !marker_ids.insert(marker.id) {
            return Err(OpError::DuplicateMarker(marker.id));
        }
        validate_marker(marker)?;
        if let Some(previous) = previous_marker
            && marker.position < previous.position
        {
            return Err(OpError::MarkersUnsorted {
                previous: previous.id,
                next: marker.id,
            });
        }
        previous_marker = Some(marker);
    }

    if timeline.duration != expected_duration {
        return Err(OpError::IncorrectDocumentDuration {
            expected: expected_duration,
            actual: timeline.duration,
        });
    }
    validate_track_mix(timeline)?;
    validate_audio_mix(timeline)?;
    Ok(())
}

/// Reject hand-edited track mix tables (AU1 §2.3). Entries must be strictly
/// ascending by track id, reference existing tracks, and stay in range. A
/// stored neutral entry is accepted: Core never writes one and it is harmless.
fn validate_track_mix(timeline: Timeline<'_>) -> Result<(), OpError> {
    let mut previous: Option<TrackId> = None;
    for entry in &timeline.audio_mix.tracks {
        if let Some(previous) = previous {
            if entry.track == previous {
                return Err(OpError::DuplicateTrackMix(entry.track));
            }
            if entry.track < previous {
                return Err(OpError::TrackMixUnsorted);
            }
        }
        previous = Some(entry.track);
        if !timeline.tracks.iter().any(|track| track.id == entry.track) {
            return Err(OpError::MissingTrack(entry.track));
        }
        validate_track_mix_values(entry)?;
        validate_track_mix_automation(entry, timeline.duration)?;
    }
    Ok(())
}

fn validate_audio_mix(timeline: Timeline<'_>) -> Result<(), OpError> {
    let mut bus_ids = HashSet::new();
    let mut routed_tracks = std::collections::HashMap::new();
    for bus in &timeline.audio_mix.buses {
        if !bus_ids.insert(bus.id) {
            return Err(OpError::DuplicateAudioBus(bus.id));
        }
        validate_audio_bus(timeline, bus)?;
        for track in &bus.tracks {
            if let Some(first) = routed_tracks.insert(*track, bus.id) {
                return Err(OpError::TrackInMultipleAudioBuses {
                    track: *track,
                    first,
                    second: bus.id,
                });
            }
        }
    }
    validate_audio_master(timeline, &timeline.audio_mix.master)?;
    Ok(())
}

/// Validate the master chain against the AU2 §5.4 rules.
///
/// Mirrors [`validate_audio_bus`] with master-flavoured errors: the master has
/// no routed tracks and no sidechain, so `audio_ducking` is rejected outright
/// rather than conditioned on a sidechain list.
fn validate_audio_master(timeline: Timeline<'_>, master: &AudioMaster) -> Result<(), OpError> {
    if !(AUDIO_MASTER_GAIN_MIN..=AUDIO_MASTER_GAIN_MAX).contains(&master.gain_tenth_db) {
        return Err(OpError::AudioMasterGainOutOfRange {
            gain_tenth_db: master.gain_tenth_db,
        });
    }
    if let Some(curve) = &master.gain_curve {
        validate_audio_fader_curve(
            curve,
            timeline.duration,
            AUDIO_MASTER_GAIN_MIN..=AUDIO_MASTER_GAIN_MAX,
            &mut |at, duration| OpError::AudioMasterGainKeyframeOutsideProject { at, duration },
        )
        .map_err(|error| match error {
            FaderCurveError::Structure(reason) => OpError::InvalidEffectAutomation {
                effect: "audio_master".to_owned(),
                name: "gain_tenth_db".to_owned(),
                reason,
            },
            FaderCurveError::Range(value) => OpError::AudioMasterGainOutOfRange {
                gain_tenth_db: i32::try_from(value).unwrap_or(i32::MAX),
            },
            FaderCurveError::Outside(error) => error,
        })?;
    }
    let mut effect_ids = HashSet::new();
    for effect in &master.effects {
        if !effect_ids.insert(effect.id) {
            return Err(OpError::DuplicateAudioMasterEffect { effect: effect.id });
        }
        if !is_audio_effect(&effect.name) {
            return Err(OpError::VisualEffectOnAudioMaster {
                effect: effect.name.clone(),
            });
        }
        if !effect.enabled || effect.enabled_curve.is_some() {
            return Err(OpError::DisabledEffectOnAudioChain {
                chain: AudioChain::Master,
                effect: effect.id,
            });
        }
        validate_effect(effect)?;
        if effect.name == "audio_ducking" {
            return Err(OpError::AudioMasterDuckingUnsupported);
        }
        validate_audio_chain_automation(timeline.duration, AudioChain::Master, effect)?;
    }
    let lookahead = crate::chain_lookahead_milliseconds(&master.effects);
    if lookahead > crate::CHAIN_LOOKAHEAD_MILLISECONDS {
        return Err(OpError::AudioMasterLookaheadExceeded {
            milliseconds: lookahead,
        });
    }
    Ok(())
}

fn validate_audio_bus(timeline: Timeline<'_>, bus: &AudioBus) -> Result<(), OpError> {
    if bus.name.trim().is_empty() || bus.tracks.is_empty() {
        return Err(OpError::InvalidAudioBus(bus.id));
    }
    if !(AUDIO_BUS_GAIN_MIN..=AUDIO_BUS_GAIN_MAX).contains(&bus.gain_tenth_db) {
        return Err(OpError::AudioBusGainOutOfRange {
            bus: bus.id,
            gain_tenth_db: bus.gain_tenth_db,
        });
    }
    // AU4 §2.6 rule 37, as for the master fader above.
    if let Some(curve) = &bus.gain_curve {
        validate_audio_fader_curve(
            curve,
            timeline.duration,
            AUDIO_BUS_GAIN_MIN..=AUDIO_BUS_GAIN_MAX,
            &mut |at, duration| OpError::AudioBusGainKeyframeOutsideProject {
                bus: bus.id,
                at,
                duration,
            },
        )
        .map_err(|error| match error {
            FaderCurveError::Structure(reason) => OpError::InvalidEffectAutomation {
                effect: "audio_bus".to_owned(),
                name: "gain_tenth_db".to_owned(),
                reason,
            },
            FaderCurveError::Range(value) => OpError::AudioBusGainOutOfRange {
                bus: bus.id,
                gain_tenth_db: i32::try_from(value).unwrap_or(i32::MAX),
            },
            FaderCurveError::Outside(error) => error,
        })?;
    }
    let on_timeline = |track: TrackId| timeline.tracks.iter().any(|on| on.id == track);
    let mut tracks = HashSet::new();
    for track in &bus.tracks {
        if !tracks.insert(*track) {
            return Err(OpError::TrackInMultipleAudioBuses {
                track: *track,
                first: bus.id,
                second: bus.id,
            });
        }
        if !on_timeline(*track) {
            return Err(OpError::AudioBusMissingTrack {
                bus: bus.id,
                track: *track,
            });
        }
    }
    let mut sidechains = HashSet::new();
    for track in &bus.ducking_sidechain_tracks {
        if !sidechains.insert(*track) || !on_timeline(*track) {
            return Err(OpError::AudioBusMissingTrack {
                bus: bus.id,
                track: *track,
            });
        }
    }
    let mut effect_ids = HashSet::new();
    for effect in &bus.effects {
        if !effect_ids.insert(effect.id) {
            return Err(OpError::DuplicateAudioBusEffect {
                bus: bus.id,
                effect: effect.id,
            });
        }
        if !is_audio_effect(&effect.name) {
            return Err(OpError::VisualEffectOnAudioBus {
                bus: bus.id,
                effect: effect.name.clone(),
            });
        }
        if !effect.enabled || effect.enabled_curve.is_some() {
            return Err(OpError::DisabledEffectOnAudioChain {
                chain: AudioChain::Bus(bus.id),
                effect: effect.id,
            });
        }
        validate_effect(effect)?;
        if effect.name == "audio_ducking" && bus.ducking_sidechain_tracks.is_empty() {
            return Err(OpError::AudioBusDuckingWithoutSidechain(bus.id));
        }
        validate_audio_chain_automation(timeline.duration, AudioChain::Bus(bus.id), effect)?;
    }
    let lookahead = crate::chain_lookahead_milliseconds(&bus.effects);
    if lookahead > crate::CHAIN_LOOKAHEAD_MILLISECONDS {
        return Err(OpError::AudioBusLookaheadExceeded {
            bus: bus.id,
            milliseconds: lookahead,
        });
    }
    Ok(())
}

/// The three ways a bus or master fader curve can be rejected, in AU4 §2.6
/// rule 37's order. Each chain flavours them with its own `OpError`.
enum FaderCurveError {
    Structure(String),
    Range(i64),
    Outside(OpError),
}

/// AU4 §2.6 rule 37: the shared bus/master fader-curve check — structure,
/// value range, then the relaxed project bound. Only the rejections are
/// chain-flavoured, exactly as [`validate_audio_chain_automation`] is.
fn validate_audio_fader_curve(
    curve: &AutomationCurve,
    duration: TimeCode,
    range: std::ops::RangeInclusive<i32>,
    outside: &mut dyn FnMut(TimeCode, TimeCode) -> OpError,
) -> Result<(), FaderCurveError> {
    curve
        .validate()
        .map_err(|error| FaderCurveError::Structure(error.to_string()))?;
    let range = i64::from(*range.start())..=i64::from(*range.end());
    for keyframe in &curve.keyframes {
        if !range.contains(&keyframe.value) {
            return Err(FaderCurveError::Range(keyframe.value));
        }
        if !project_frame_in_range(keyframe.at, duration) {
            return Err(FaderCurveError::Outside(outside(keyframe.at, duration)));
        }
    }
    Ok(())
}

/// Validate one chain effect's automation against the AU2 §2.2 keyframe rules,
/// the project range, and the parameter's descriptor domain.
///
/// The bus and master paths cannot reuse `validate_curve`, which is
/// clip-scoped, so they apply the same predicates directly. Shared between the
/// two chains (AU2 §5.4) so the two §2.2 rules can never drift apart; only the
/// project-range rejection is chain-flavoured.
fn validate_audio_chain_automation(
    duration: TimeCode,
    chain: AudioChain,
    effect: &Effect,
) -> Result<(), OpError> {
    let descriptor = crate::effect_descriptor(&effect.name).expect("registered effect");
    for (name, curve) in &effect.keyframes {
        if crate::is_static_audio_parameter(&effect.name, name) {
            let reason = if name == crate::effect::AUDIO_LOOKAHEAD_PARAMETER {
                "sets processing latency and cannot be keyframed"
            } else {
                "is read when the chain is built or retuned and cannot be keyframed"
            };
            return Err(OpError::InvalidEffectAutomation {
                effect: effect.name.clone(),
                name: name.clone(),
                reason: reason.to_owned(),
            });
        }
        curve
            .validate()
            .map_err(|error| OpError::InvalidEffectAutomation {
                effect: effect.name.clone(),
                name: name.clone(),
                reason: error.to_string(),
            })?;
        // AU2 §2.2 rule 1.
        if is_hold_only_parameter(&effect.name, name)
            && curve
                .keyframes
                .iter()
                .any(|keyframe| keyframe.interpolation != KeyframeInterpolation::Hold)
        {
            return Err(OpError::NonHoldKeyframeParameter {
                effect: effect.name.clone(),
                name: name.clone(),
            });
        }
        for keyframe in &curve.keyframes {
            if !project_frame_in_range(keyframe.at, duration) {
                return Err(match chain {
                    AudioChain::Bus(bus) => OpError::AudioBusKeyframeOutsideProject {
                        bus,
                        effect: effect.id,
                        name: name.clone(),
                        at: keyframe.at,
                        duration,
                    },
                    AudioChain::Master => OpError::AudioMasterKeyframeOutsideProject {
                        effect: effect.id,
                        name: name.clone(),
                        at: keyframe.at,
                        duration,
                    },
                });
            }
            validate_described_effect_parameter(
                descriptor,
                name,
                &ParamValue::Integer(keyframe.value),
            )?;
        }
    }
    Ok(())
}

fn validate_catalog(doc: &Document) -> Result<(), OpError> {
    let mut bin_ids = HashSet::new();
    let mut asset_bins = std::collections::HashMap::new();
    for bin in &doc.catalog.bins {
        if !bin_ids.insert(bin.id) {
            return Err(OpError::DuplicateBin(bin.id));
        }
        if bin.name.trim().is_empty() {
            return Err(OpError::EmptyBinName(bin.id));
        }
        if bin.parent == Some(bin.id) {
            return Err(OpError::BinSelfParent(bin.id));
        }
        let mut assets = HashSet::new();
        for asset in &bin.assets {
            if doc.asset(*asset).is_none() {
                return Err(OpError::MissingAsset(*asset));
            }
            if !assets.insert(*asset) {
                return Err(OpError::DuplicateBinAsset {
                    bin: bin.id,
                    asset: *asset,
                });
            }
            if let Some(first) = asset_bins.insert(*asset, bin.id) {
                return Err(OpError::AssetInMultipleBins {
                    asset: *asset,
                    first,
                    second: bin.id,
                });
            }
        }
    }
    for bin in &doc.catalog.bins {
        if let Some(parent) = bin.parent
            && !bin_ids.contains(&parent)
        {
            return Err(OpError::MissingBin(parent));
        }
        let mut seen = HashSet::new();
        let mut cursor = Some(bin.id);
        while let Some(id) = cursor {
            if !seen.insert(id) {
                return Err(OpError::BinCycle(id));
            }
            cursor = doc
                .catalog
                .bins
                .iter()
                .find(|candidate| candidate.id == id)
                .and_then(|candidate| candidate.parent);
        }
    }

    let mut string_out_ids = HashSet::new();
    for string_out in &doc.catalog.string_outs {
        if !string_out_ids.insert(string_out.id) {
            return Err(OpError::DuplicateStringOut(string_out.id));
        }
        if string_out.name.trim().is_empty() || string_out.selects.is_empty() {
            return Err(OpError::InvalidStringOut(string_out.id));
        }
        for select in &string_out.selects {
            let asset = doc
                .asset(select.asset)
                .ok_or(OpError::MissingAsset(select.asset))?;
            validate_source_range(asset, &select.source)?;
        }
    }
    validate_sync_groups(doc)
}

fn validate_sync_groups(doc: &Document) -> Result<(), OpError> {
    let mut sync_group_ids = HashSet::new();
    // Offsets are in the main timeline's frames, whichever timeline is open.
    let main = (doc.timelines()).find(|timeline| timeline.id == crate::MAIN_TIMELINE);
    let fps = main.map_or(doc.fps, |main| main.fps);
    if !fps.is_valid() {
        return Err(OpError::InvalidProjectRate);
    }
    let offsets = crate::sync_offset_limit(fps);
    for group in &doc.catalog.sync_groups {
        if !sync_group_ids.insert(group.id) {
            return Err(OpError::DuplicateSyncGroup(group.id));
        }
        if group.name.trim().is_empty() || group.members.len() < 2 {
            return Err(OpError::InvalidSyncGroup(group.id));
        }
        let mut assets = HashSet::new();
        for member in &group.members {
            if doc.asset(member.asset).is_none() {
                return Err(OpError::MissingAsset(member.asset));
            }
            if !assets.insert(member.asset) {
                return Err(OpError::DuplicateSyncGroupAsset {
                    group: group.id,
                    asset: member.asset,
                });
            }
            if member.angle_name.trim().is_empty() {
                return Err(OpError::EmptySyncAngle {
                    group: group.id,
                    asset: member.asset,
                });
            }
            if !(-offsets.0..=offsets.0).contains(&member.offset.0) {
                return Err(OpError::SyncOffsetTooFar {
                    group: group.id,
                    asset: member.asset,
                });
            }
        }
    }
    Ok(())
}

/// What must change for the same request to succeed (`IN1b` §3.1 rule 1).
///
/// Every `OpError` variant belongs to exactly one family; the family, not the
/// variant, is the incident code, because no `OpError` variant carries a
/// distinct recovery.
///
/// `Serialize` is on the derive list because `IN1b` §3.4 rule 23 puts a
/// `family` field inside `IncidentEvidence`, which serialises; the rendering is
/// serde's `snake_case` short name (`"bounds"`), never the code string, so the
/// family and the incident's own `code` do not say the same word twice
/// (erratum `IN1b`-A-R3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[serde(deny_unknown_fields)]
pub enum IncidentFamily {
    /// Set the value inside the range the message names.
    Bounds,
    /// Supply the missing or correctly typed field.
    Malformed,
    /// Use a fresh id, or drop the second entry.
    Duplicate,
    /// Choose a target of the right kind.
    Placement,
    /// Re-read state; the id is stale.
    Missing,
    /// Change the other object first.
    Structure,
    /// Relink, or relink with the explicit unverified-source option.
    Relink,
    /// Choose another frame or another duration.
    Unrepresentable,
    /// Search the capability registry for the accepted spelling.
    UnknownName,
    /// Nothing the person can do — report it.
    Internal,
    /// IN1's own colour card.
    ColorPolicy,
}

impl IncidentFamily {
    /// The family's stable code string (`IN1b` §3.1 rule 5).
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Bounds => "operation_bounds",
            Self::Malformed => "operation_malformed",
            Self::Duplicate => "operation_duplicate",
            Self::Placement => "operation_placement",
            Self::Missing => "operation_missing",
            Self::Structure => "operation_structure",
            Self::Relink => "operation_relink",
            Self::Unrepresentable => "operation_unrepresentable",
            Self::UnknownName => "operation_unknown_name",
            Self::Internal => "operation_internal",
            Self::ColorPolicy => "operation_color_policy",
        }
    }
}

impl OpError {
    /// The family this rejection belongs to (`IN1b` §3.1 rules 2–4).
    ///
    /// Arms are grouped by family with `|` patterns, which is what removes
    /// `clippy::match_same_arms` honestly (`IN1b` §3.1 rule 3, N1.5 §8).
    #[must_use]
    // 154 arms at 156 lines against clippy's 100: grouping saves none of them,
    // because rustfmt puts every `|` alternative on its own line. This is the
    // one allow `IN1b` §3.1 rule 3 mandates.
    #[allow(clippy::too_many_lines)]
    pub const fn incident_family(&self) -> IncidentFamily {
        match self {
            Self::AudioBusLookaheadExceeded { .. }
            | Self::AudioBusKeyframeOutsideProject { .. }
            | Self::AudioBusGainOutOfRange { .. }
            | Self::AudioMasterGainOutOfRange { .. }
            | Self::AudioMasterKeyframeOutsideProject { .. }
            | Self::AudioMasterLookaheadExceeded { .. }
            | Self::SourceOutOfBounds { .. }
            | Self::NegativeTimelinePosition { .. }
            | Self::SplitOutsideClip { .. }
            | Self::NegativeMarkerPosition { .. }
            | Self::InvalidMarkerColor { .. }
            | Self::InvalidRippleDuration { .. }
            | Self::InvalidTitleDuration { .. }
            | Self::InvalidFreezeDuration { .. }
            | Self::FreezeSourceFrameOutOfRange { .. }
            | Self::TitleParamOutOfRange { .. }
            | Self::TitleTextTooLong { .. }
            | Self::TitleFadeTooLong { .. }
            | Self::EffectParamOutOfRange { .. }
            | Self::TooManyColorNodes { .. }
            | Self::TooManyLutNodes { .. }
            | Self::EffectIndexOutOfRange { .. }
            | Self::EffectKeyframeOutsideClip { .. }
            | Self::InvalidTransitionDuration { .. }
            | Self::TransitionTooLong { .. }
            | Self::AudioGainOutOfRange { .. }
            | Self::NegativeAudioFade { .. }
            | Self::AudioFadesTooLong { .. }
            | Self::ClipGainEnvelopeOutOfRange { .. }
            | Self::ClipGainEnvelopeKeyframeOutsideClip { .. }
            | Self::TrackAutomationOutOfRange { .. }
            | Self::TrackAutomationKeyframeOutsideProject { .. }
            | Self::AudioBusGainKeyframeOutsideProject { .. }
            | Self::AudioMasterGainKeyframeOutsideProject { .. }
            | Self::TrackMixGainOutOfRange { .. }
            | Self::TrackMixPanOutOfRange { .. }
            | Self::ClipSpeedOutOfRange { .. }
            | Self::SyncOffsetTooFar { .. }
            | Self::ColorConfidenceOutOfRange { .. }
            | Self::CompositeTooManyLayers { .. }
            | Self::TooManyBlenderScenes { .. }
            | Self::CompositeTooManyClips { .. }
            | Self::CompositeTooDeep { .. } => IncidentFamily::Bounds,
            Self::InvalidMotionTrack { .. }
            | Self::EmptyBinName { .. }
            | Self::InvalidStringOut { .. }
            | Self::InvalidSyncGroup { .. }
            | Self::EmptySyncAngle { .. }
            | Self::InvalidAudioBus { .. }
            | Self::InvalidSourceRange { .. }
            | Self::InvalidThreePointSelection { .. }
            | Self::EmptySourcePatch { .. }
            | Self::InvalidThreePointSource { .. }
            | Self::InvalidThreePointTimeline { .. }
            | Self::InvalidProjectRate { .. }
            | Self::InvalidImportRecord { .. }
            | Self::TrackNameTooLong { .. }
            | Self::InvalidAssetRate { .. }
            | Self::InvalidAssetDuration { .. }
            | Self::InvalidResolution { .. }
            | Self::InvalidTitleParamType { .. }
            | Self::InvalidMarkerParamType { .. }
            | Self::InvalidEffectParamType { .. }
            | Self::MissingCubeLutPath { .. }
            | Self::InvalidLutAssetHash { .. }
            | Self::InvalidLutAssetMetadata { .. }
            | Self::InvalidEffectAutomation { .. }
            | Self::InvalidClipGainEnvelope { .. }
            | Self::InvalidTrackAutomation { .. }
            | Self::TooFewLinkedClips { .. }
            | Self::NonHoldKeyframeParameter { .. }
            | Self::DisabledEffectOnAudioChain { .. }
            | Self::AdjustmentClipHasNoAudio { .. }
            | Self::SolidClipHasNoAudio { .. }
            | Self::PictureOnlyClipHasNoAudio { .. }
            | Self::InvalidPictureOnlyClip { .. }
            | Self::SolidColorOnNonSolidClip { .. }
            | Self::EffectUnsupportedOnAdjustment { .. }
            | Self::TransitionUnsupportedOnAdjustment { .. }
            | Self::InvalidCompositeName { .. }
            | Self::InvalidTemplateFields { .. }
            | Self::BlenderSceneInComposite { .. }
            | Self::NestedInComposite { .. }
            | Self::UnsupportedProjectSize { .. }
            | Self::UnsupportedProjectRate { .. }
            | Self::InvalidSampleAudio { .. }
            | Self::InvalidTimeRemap { .. }
            | Self::ShapeClipHasNoAudio { .. }
            | Self::ParticleClipHasNoAudio { .. }
            | Self::InvalidModel { .. }
            | Self::ModelClipHasNoAudio { .. }
            | Self::InvalidBlenderScene { .. }
            | Self::InvalidModelAsset { .. }
            | Self::InvalidParticle { .. }
            | Self::NotShapeClip { .. }
            | Self::InvalidShape { .. } => IncidentFamily::Malformed,
            Self::DuplicateAsset { .. }
            | Self::DuplicateBin { .. }
            | Self::DuplicateBinAsset { .. }
            | Self::AssetInMultipleBins { .. }
            | Self::DuplicateStringOut { .. }
            | Self::DuplicateSyncGroup { .. }
            | Self::DuplicateSyncGroupAsset { .. }
            | Self::DuplicateAudioBus { .. }
            | Self::TrackInMultipleAudioBuses { .. }
            | Self::DuplicateAudioBusEffect { .. }
            | Self::DuplicateAudioMasterEffect { .. }
            | Self::DuplicateTrack { .. }
            | Self::DuplicateClip { .. }
            | Self::DuplicateSourcePatchTrack { .. }
            | Self::DuplicateClipSelection { .. }
            | Self::DuplicateMarker { .. }
            | Self::DuplicateEffect { .. }
            | Self::DuplicateBlenderScene { .. }
            | Self::DuplicateModelAsset { .. }
            | Self::DuplicateModelHash { .. }
            | Self::DuplicateLutAsset { .. }
            | Self::DuplicateTransition { .. }
            | Self::DuplicateTrackMix { .. }
            | Self::DuplicateComposite { .. } => IncidentFamily::Duplicate,
            Self::VisualEffectOnAudioBus { .. }
            | Self::AudioEffectOnClip { .. }
            | Self::VisualEffectOnAudioMaster { .. }
            | Self::IncompatibleTrack { .. }
            | Self::TitleOnAudioTrack { .. }
            | Self::FreezeOnAudioTrack { .. }
            | Self::AdjustmentOnAudioTrack { .. }
            | Self::SolidOnAudioTrack { .. }
            | Self::EditorialRequiresMedia { .. }
            | Self::InvalidSourcePatchRouteKind { .. }
            | Self::NotTitleClip { .. }
            | Self::NotALegacyLook { .. }
            | Self::TitleClipHasNoAudio { .. }
            | Self::FreezeClipHasNoAudio { .. }
            | Self::SpeedOnNonMediaClip { .. }
            | Self::NotACompositeClip { .. }
            | Self::ShapeOnAudioTrack { .. }
            | Self::ModelOnAudioTrack { .. }
            | Self::ParticleOnAudioTrack { .. } => IncidentFamily::Placement,
            Self::MissingMotionTrack { .. }
            | Self::MissingBin { .. }
            | Self::MissingStringOut { .. }
            | Self::MissingSyncGroup { .. }
            | Self::MissingAudioBus { .. }
            | Self::AudioBusMissingTrack { .. }
            | Self::MissingAsset { .. }
            | Self::MissingTrack { .. }
            | Self::MissingClip { .. }
            | Self::MissingMarker { .. }
            | Self::MissingEffect { .. }
            | Self::MissingLutAsset { .. }
            | Self::UnknownBlenderScene { .. }
            | Self::UnknownModelAsset { .. }
            | Self::ModelAnimationMissing { .. }
            | Self::ModelPartMissing { .. }
            | Self::ModelCameraMissing { .. }
            | Self::UnknownLutAsset { .. }
            | Self::MissingTransition { .. }
            | Self::MissingComposite { .. } => IncidentFamily::Missing,
            Self::MotionTrackInUse { .. }
            | Self::LinkedColourWindows { .. }
            | Self::MaskHasNoWindows { .. }
            | Self::BinSelfParent { .. }
            | Self::BinCycle { .. }
            | Self::BinHasChildren { .. }
            | Self::ClipOverlap { .. }
            | Self::ClipsUnsorted { .. }
            | Self::ClipsNotAdjacent { .. }
            | Self::SlideRequiresNeighbors { .. }
            | Self::MarkersUnsorted { .. }
            | Self::CaptionPresetMismatch { .. }
            | Self::CurvePointCountAnimatedWithPoints { .. }
            | Self::StaleBlenderScene { .. }
            | Self::ModelAssetInUse { .. }
            | Self::LutAssetInUse { .. }
            | Self::ColorStageOrderViolation { .. }
            | Self::TrackMixUnsorted { .. }
            | Self::InvalidCurvePoints { .. }
            | Self::NewTrackNotEmpty { .. }
            | Self::AudioBusDuckingWithoutSidechain { .. }
            | Self::AudioMasterDuckingUnsupported { .. }
            | Self::CompositeContainsItself { .. }
            | Self::CompositeInUse { .. }
            | Self::CompositeNotMakeable { .. }
            | Self::LinkAcrossTimelines { .. }
            | Self::CompositeNotBreakable { .. }
            | Self::InvalidTrackMatte { .. }
            | Self::TrackMatteInUse { .. }
            | Self::InvalidClipParent { .. }
            | Self::MissingClipParent { .. }
            | Self::ProjectRateInUse { .. } => IncidentFamily::Structure,
            Self::SourceFingerprintIncomplete { .. }
            | Self::InvalidSourceFingerprintHash { .. }
            | Self::InvalidSourceFingerprintByteLength { .. }
            | Self::EmptyRelinkCandidatePath { .. }
            | Self::UnverifiedRelinkCandidate { .. }
            | Self::RelinkMetadataMismatch { .. }
            | Self::RelinkFingerprintMismatch { .. }
            | Self::RelinkRequiresExplicitUnverifiedSource { .. } => IncidentFamily::Relink,
            Self::ZeroProjectDuration { .. }
            | Self::UnrepresentableSplit { .. }
            | Self::UnrepresentableEditBoundary { .. }
            | Self::ReplacementDurationMismatch { .. }
            | Self::FitToFillUnrepresentable { .. }
            | Self::IncorrectDocumentDuration { .. } => IncidentFamily::Unrepresentable,
            Self::UnknownTitleParam { .. }
            | Self::UnknownMarkerParam { .. }
            | Self::UnknownEffect { .. }
            | Self::UnknownEffectParam { .. }
            | Self::UnknownTransition { .. }
            | Self::UnknownTrackAutomationParameter { .. } => IncidentFamily::UnknownName,
            Self::ClipIdExhausted { .. }
            | Self::TrackIdExhausted { .. }
            | Self::CompositeIdExhausted { .. }
            | Self::LinkIdExhausted { .. }
            | Self::ModelAssetIdExhausted { .. }
            | Self::LutAssetIdExhausted { .. }
            | Self::TimeOverflow { .. } => IncidentFamily::Internal,
            Self::InvalidColorManagement { .. }
            | Self::UnsupportedColorNodeDomain { .. }
            | Self::ZeroConfidenceColorOverride { .. }
            | Self::InvalidColorOverrideProvenance { .. }
            | Self::AssumedFromNotSuppliable { .. } => IncidentFamily::ColorPolicy,
            // IN1b §3.1 rule 4: six of the seven `TimeMappingError` variants
            // are person-fixable, so the family is the inner error's.
            Self::TimeMapping(inner) => inner.incident_family(),
        }
    }
}

impl OpError {
    /// The incident code this rejection carries (`IN1b` §3.1 rule 6).
    ///
    /// The two LUT policy errors and two colour-management refusals have
    /// specific recoveries. [`Self::incident_family`] remains total.
    #[must_use]
    pub const fn incident_code(&self) -> IncidentCode {
        match self {
            Self::InvalidLutAssetHash { .. } | Self::InvalidLutAssetMetadata { .. } => {
                IncidentCode::LutAssetPolicy
            }
            Self::UnsupportedColorNodeDomain { .. } => IncidentCode::ColorNodeDomainUnsupported,
            Self::InvalidColorManagement { .. } => IncidentCode::ColorContextInvalid,
            other => IncidentCode::Operation(other.incident_family()),
        }
    }
}

impl Operation {
    /// The narrowest subject this operation addresses (`IN1b` §3.3 rule 20).
    ///
    /// The precedence is
    /// `Clip` -> `Asset` -> `LutAsset` -> `Track` -> `Chain` -> `Project`, and
    /// `Project` where the operation addresses none of them. The subject is
    /// derived from the operation rather than chosen by the caller so that two
    /// refusals about one clip share a dedup axis whoever raised them.
    ///
    /// An operation that addresses a *set* of clips — [`Self::LinkClips`] and
    /// [`Self::UnlinkClips`] — has no single narrowest id and therefore answers
    /// `Project`. Bins, string-outs, sync groups, markers and the pan law are
    /// not subject kinds, so they answer `Project` too.
    ///
    /// [`IncidentSubject::LutAsset`] sits after `Asset` (ruling N5), which is
    /// where the enum declares it. Its position discriminates nothing on the
    /// tree: no `Operation` variant carries both an `AssetId` and a
    /// `LutAssetId`, and the one that carries a `LutAssetId` beside a `ClipId`
    /// — [`Self::ConvertLegacyLook`] — answers `Clip`, because a legacy-look
    /// conversion is a refusal about the clip it is converting. The rung is
    /// therefore a statement of where a future variant would land rather than a
    /// tie-break the current 67 exercise.
    ///
    /// `IN1b` §0.3 D3 names **five** variants that address a track and nothing
    /// narrower; applying the precedence, there are **seven** — D3's
    /// `AddTrack`, `RemoveTrack`, `SetTrackSyncLock`, `SetTrackMix` and
    /// `SetTrackAutomation`, plus [`Self::AddTitle`] and
    /// [`Self::RippleInsertGap`], which name a track and no clip or asset
    /// (erratum `IN1b`-A-R11). MO2 R8 adds two more on the `AddTitle`
    /// precedent, [`Self::AddAdjustmentClip`] and [`Self::AddSolidClip`].
    #[must_use]
    // 67 arms, one per `Operation` variant, grouped by subject kind: the list
    // is the deliverable and splitting it would hide the precedence it exists
    // to show.
    #[allow(clippy::too_many_lines)]
    pub fn incident_subject(&self) -> IncidentSubject {
        match self {
            // Clip: the narrowest id in the precedence.
            Self::EditSampleAudio { clip, .. }
            | Self::SplitClip { clip, .. }
            | Self::TrimClip { clip, .. }
            | Self::MoveClip { clip, .. }
            | Self::SlipClip { clip, .. }
            | Self::SlideClip { clip, .. }
            | Self::ReplaceClip { clip, .. }
            | Self::FitToFill { clip, .. }
            | Self::DeleteClip { clip }
            | Self::RippleDeleteClip { clip }
            | Self::AddEffect { clip, .. }
            | Self::InsertEffect { clip, .. }
            | Self::RemoveEffect { clip, .. }
            | Self::SetEffectParam { clip, .. }
            | Self::SetEffectKeyframes { clip, .. }
            | Self::ClearEffectKeyframes { clip, .. }
            | Self::UpsertEffectKeyframe { clip, .. }
            | Self::RemoveEffectKeyframe { clip, .. }
            | Self::SetEffectEnabled { clip, .. }
            | Self::SetClipEnabled { clip, .. }
            | Self::SetClipEnabledCurve { clip, .. }
            | Self::CopyClipAttributes { to_clip: clip, .. }
            | Self::ConvertLegacyLook { clip, .. }
            | Self::SetTitleParam { clip, .. }
            | Self::SetTitleRevealCurve { clip, .. }
            | Self::SetTitleAnimation { clip, .. }
            | Self::SetClipAudio { clip, .. }
            | Self::SetClipGainEnvelope { clip, .. }
            | Self::AddTransition { clip, .. }
            | Self::RemoveTransition { clip }
            | Self::SetClipSpeed { clip, .. }
            | Self::SetClipBlendMode { clip, .. }
            | Self::SetSolidColor { clip, .. }
            | Self::SetClipTrackMatte { clip, .. }
            | Self::SetClipTimeRemap { clip, .. }
            | Self::TrimRemappedClip { clip, .. }
            | Self::SetShapeKind { clip, .. }
            | Self::SetModelScreen { clip, .. }
            | Self::SetModelCamera { clip, .. }
            | Self::SetClipParent { clip, .. } => IncidentSubject::Clip(*clip),
            // A roll edit addresses two adjacent clips; the left one is the
            // edit's own anchor and is the subject both sides dedup on.
            Self::RollEdit { left_clip, .. } => IncidentSubject::Clip(*left_clip),
            // Asset: no clip id, but one media file the refusal is about.
            Self::AddAsset { asset } => IncidentSubject::Asset(asset.id),
            Self::RelinkAsset { asset, .. }
            | Self::SetAssetColorDescription { asset, .. }
            | Self::SetAssetBin { asset, .. }
            | Self::AddSampleAudio { asset, .. }
            | Self::AddClip { asset, .. }
            | Self::ThreePointEdit { asset, .. }
            | Self::PatchedThreePointEdit { asset, .. }
            | Self::AddFreezeFrame { asset, .. } => IncidentSubject::Asset(*asset),
            // LutAsset: one look in the project's store, on its own id space.
            Self::AddLutAsset { asset } => IncidentSubject::LutAsset(asset.id),
            Self::RemoveLutAsset { lut_asset } => IncidentSubject::LutAsset(*lut_asset),
            // Track: no clip and no asset, but one track. Seven variants, not
            // the five `IN1b` §0.3 D3 names: `AddTitle` and `RippleInsertGap`
            // address a track and nothing narrower too (erratum `IN1b`-A-R11).
            Self::AddTrack { track } => IncidentSubject::Track(track.id),
            Self::SwapTracks { track, .. }
            | Self::RemoveTrack { track }
            | Self::SetTrackSyncLock { track, .. }
            | Self::SetTrackMix { track, .. }
            | Self::SetTrackAutomation { track, .. }
            | Self::AddTitle { track, .. }
            | Self::AddAdjustmentClip { track, .. }
            | Self::AddSolidClip { track, .. }
            | Self::AddCompositeClip { track, .. }
            | Self::AddShapeClip { track, .. }
            | Self::AddModelClip { track, .. }
            | Self::AddParticleClip { track, .. }
            | Self::RippleInsertGap { track, .. } => IncidentSubject::Track(*track),
            // Chain: one bus, or the master.
            Self::UpsertAudioBus { bus } => IncidentSubject::Chain(AudioChain::Bus(bus.id)),
            Self::RemoveAudioBus { bus } => IncidentSubject::Chain(AudioChain::Bus(*bus)),
            Self::SetAudioMaster { .. } => IncidentSubject::Chain(AudioChain::Master),
            // Project: a document-wide edit with no narrower subject.
            Self::SetMotionTrack { .. }
            | Self::SetColorContext { .. }
            | Self::UpsertBin { .. }
            | Self::RemoveBin { .. }
            | Self::UpsertStringOut { .. }
            | Self::RemoveStringOut { .. }
            | Self::UpsertSyncGroup { .. }
            | Self::RemoveSyncGroup { .. }
            | Self::SetPanLaw { .. }
            | Self::OverwriteMove { .. }
            | Self::LinkClips { .. }
            | Self::UnlinkClips { .. }
            | Self::AddMarker { .. }
            | Self::RemoveMarker { .. }
            | Self::MoveMarker { .. }
            | Self::SetMarkerParam { .. }
            | Self::AddComposite { .. }
            | Self::RenameComposite { .. }
            | Self::SetTemplateFields { .. }
            | Self::RemoveComposite { .. }
            | Self::MakeComposite { .. }
            | Self::BreakComposite { .. }
            | Self::PasteClips { .. }
            | Self::SetBlenderScene { .. }
            | Self::AddModelAsset { .. }
            | Self::UpdateModelAsset { .. }
            | Self::RemoveModelAsset { .. }
            | Self::SetProjectFormat { .. } => IncidentSubject::Project,
            // Whatever the edit inside the shot is about.
            Self::InComposite { operation, .. } => operation.incident_subject(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_shift_left_clamps_negative_results_to_zero() {
        let mut markers = [Marker {
            id: MarkerId(1),
            position: TimeCode(5),
            label: String::new(),
            color_token: 0,
        }];

        shift_markers_left(&mut markers, TimeCode(5), TimeCode(10)).unwrap();

        assert_eq!(markers[0].position, TimeCode::ZERO);
    }

    // ------------------------------------------------------------ `IN1b` §7

    /// The source of one single-`fn` `impl` block in this file, from its
    /// signature to the block's closing brace.
    ///
    /// Reading the source is how a test asserts an **arm count**: the compiler
    /// already proves the match is exhaustive and wildcard-free over
    /// `OpError`'s 154 and `Operation`'s 63 variants, but it cannot be asked
    /// how many names each arm groups, and building 154 payload-carrying
    /// rejections to count them would be a fixture, not a measurement.
    fn single_fn_impl_body(signature: &str) -> String {
        single_fn_impl_body_in(include_str!("operation.rs"), signature)
    }

    /// [`single_fn_impl_body`] over a caller-supplied source text. Line
    /// endings are normalised first: a Windows checkout hands `include_str!`
    /// CRLF text, and the `"\n    }\n}"` needle below found nothing there
    /// (CI on the stage A commit, four failures in this module).
    fn single_fn_impl_body_in(source: &str, signature: &str) -> String {
        let source = source.replace("\r\n", "\n");
        let start = source
            .find(signature)
            .expect("the accessor is declared in this file");
        let rest = &source[start..];
        let end = rest
            .find("\n    }\n}")
            .expect("the accessor is the only item in its impl block");
        rest[..end].to_owned()
    }

    #[test]
    fn in1b_the_source_readers_are_line_ending_agnostic() {
        const SOURCE: &str = include_str!("operation.rs");
        let signature = "pub const fn incident_family(&self) -> IncidentFamily {";
        let lf = single_fn_impl_body_in(SOURCE, signature);
        let crlf = single_fn_impl_body_in(&SOURCE.replace('\n', "\r\n"), signature);
        assert_eq!(
            lf, crlf,
            "a CRLF checkout must read the same body as an LF one"
        );
        assert!(!lf.is_empty());
    }

    /// Group the `Self::Variant` names of one grouped match by the arm they
    /// belong to, keyed by the result the arm returns after `marker::`.
    fn arms_by_result(body: &str, marker: &str) -> std::collections::BTreeMap<String, Vec<String>> {
        let mut grouped: std::collections::BTreeMap<String, Vec<String>> =
            std::collections::BTreeMap::new();
        let mut pending: Vec<String> = Vec::new();
        let needle = format!("{marker}::");
        for line in body.lines() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            let mut rest = line;
            while let Some(at) = rest.find("Self::") {
                rest = &rest[at + "Self::".len()..];
                let name: String = rest
                    .chars()
                    .take_while(|character| character.is_alphanumeric() || *character == '_')
                    .collect();
                if !name.is_empty() {
                    pending.push(name);
                }
            }
            if pending.is_empty() {
                continue;
            }
            if line.contains("=> inner.incident_family()") {
                // The delegating `TimeMapping` arm, whose family is the inner
                // error's (`IN1b` §3.1 rule 4).
                grouped
                    .entry("Internal".to_owned())
                    .or_default()
                    .append(&mut std::mem::take(&mut pending));
            } else if line.contains("=> operation.incident_subject()") {
                // `InComposite` answers with the subject of the edit it holds.
                grouped
                    .entry("Inner".to_owned())
                    .or_default()
                    .append(&mut std::mem::take(&mut pending));
            } else if let Some(at) = line.rfind(&needle) {
                let result: String = line[at + needle.len()..]
                    .chars()
                    .take_while(|character| character.is_alphanumeric() || *character == '_')
                    .collect();
                grouped
                    .entry(result)
                    .or_default()
                    .append(&mut std::mem::take(&mut pending));
            }
        }
        assert!(
            pending.is_empty(),
            "an arm was left unterminated: {pending:?}"
        );
        grouped
    }

    /// Appendix A and motion-track rejections, **per variant**: all `OpError` variant names
    /// with the family the contract assigns each one.
    ///
    /// Written out rather than counted, so a variant moved from one family to
    /// another fails here instead of cancelling out against another move
    /// (review-2 S4, review-1 N2). It is transcribed from
    /// `docs/IN1B-ERROR-MIGRATION.md`'s Appendix A, not from the accessor.
    const APPENDIX_A: [(&str, &str); 224] = [
        ("InvalidMotionTrack", "Malformed"),
        ("MissingMotionTrack", "Missing"),
        ("MotionTrackInUse", "Structure"),
        ("LinkedColourWindows", "Structure"),
        ("MaskHasNoWindows", "Structure"),
        ("AudioBusLookaheadExceeded", "Bounds"),
        ("AudioBusKeyframeOutsideProject", "Bounds"),
        ("AudioBusGainOutOfRange", "Bounds"),
        ("AudioMasterGainOutOfRange", "Bounds"),
        ("AudioMasterKeyframeOutsideProject", "Bounds"),
        ("AudioMasterLookaheadExceeded", "Bounds"),
        ("SourceOutOfBounds", "Bounds"),
        ("NegativeTimelinePosition", "Bounds"),
        ("SplitOutsideClip", "Bounds"),
        ("NegativeMarkerPosition", "Bounds"),
        ("InvalidMarkerColor", "Bounds"),
        ("InvalidRippleDuration", "Bounds"),
        ("InvalidTitleDuration", "Bounds"),
        ("InvalidFreezeDuration", "Bounds"),
        ("FreezeSourceFrameOutOfRange", "Bounds"),
        ("TitleParamOutOfRange", "Bounds"),
        ("TitleTextTooLong", "Bounds"),
        ("TitleFadeTooLong", "Bounds"),
        ("EffectParamOutOfRange", "Bounds"),
        ("TooManyColorNodes", "Bounds"),
        ("TooManyLutNodes", "Bounds"),
        ("EffectIndexOutOfRange", "Bounds"),
        ("EffectKeyframeOutsideClip", "Bounds"),
        ("InvalidTransitionDuration", "Bounds"),
        ("TransitionTooLong", "Bounds"),
        ("AudioGainOutOfRange", "Bounds"),
        ("NegativeAudioFade", "Bounds"),
        ("AudioFadesTooLong", "Bounds"),
        ("ClipGainEnvelopeOutOfRange", "Bounds"),
        ("ClipGainEnvelopeKeyframeOutsideClip", "Bounds"),
        ("TrackAutomationOutOfRange", "Bounds"),
        ("TrackAutomationKeyframeOutsideProject", "Bounds"),
        ("AudioBusGainKeyframeOutsideProject", "Bounds"),
        ("AudioMasterGainKeyframeOutsideProject", "Bounds"),
        ("TrackMixGainOutOfRange", "Bounds"),
        ("TrackMixPanOutOfRange", "Bounds"),
        ("ClipSpeedOutOfRange", "Bounds"),
        ("ColorConfidenceOutOfRange", "Bounds"),
        ("EmptyBinName", "Malformed"),
        ("InvalidStringOut", "Malformed"),
        ("InvalidSyncGroup", "Malformed"),
        ("EmptySyncAngle", "Malformed"),
        ("SyncOffsetTooFar", "Bounds"),
        ("InvalidAudioBus", "Malformed"),
        ("InvalidSourceRange", "Malformed"),
        ("InvalidThreePointSelection", "Malformed"),
        ("EmptySourcePatch", "Malformed"),
        ("InvalidThreePointSource", "Malformed"),
        ("InvalidThreePointTimeline", "Malformed"),
        ("InvalidProjectRate", "Malformed"),
        ("InvalidImportRecord", "Malformed"),
        ("TrackNameTooLong", "Malformed"),
        ("InvalidAssetRate", "Malformed"),
        ("InvalidAssetDuration", "Malformed"),
        ("InvalidResolution", "Malformed"),
        ("InvalidTitleParamType", "Malformed"),
        ("InvalidMarkerParamType", "Malformed"),
        ("InvalidEffectParamType", "Malformed"),
        ("MissingCubeLutPath", "Malformed"),
        ("InvalidLutAssetHash", "Malformed"),
        ("InvalidLutAssetMetadata", "Malformed"),
        ("InvalidEffectAutomation", "Malformed"),
        ("InvalidClipGainEnvelope", "Malformed"),
        ("InvalidTrackAutomation", "Malformed"),
        ("TooFewLinkedClips", "Malformed"),
        ("NonHoldKeyframeParameter", "Malformed"),
        ("DisabledEffectOnAudioChain", "Malformed"),
        ("DuplicateAsset", "Duplicate"),
        ("DuplicateBin", "Duplicate"),
        ("DuplicateBinAsset", "Duplicate"),
        ("AssetInMultipleBins", "Duplicate"),
        ("DuplicateStringOut", "Duplicate"),
        ("DuplicateSyncGroup", "Duplicate"),
        ("DuplicateSyncGroupAsset", "Duplicate"),
        ("DuplicateAudioBus", "Duplicate"),
        ("TrackInMultipleAudioBuses", "Duplicate"),
        ("DuplicateAudioBusEffect", "Duplicate"),
        ("DuplicateAudioMasterEffect", "Duplicate"),
        ("DuplicateTrack", "Duplicate"),
        ("DuplicateClip", "Duplicate"),
        ("DuplicateSourcePatchTrack", "Duplicate"),
        ("DuplicateClipSelection", "Duplicate"),
        ("DuplicateMarker", "Duplicate"),
        ("DuplicateEffect", "Duplicate"),
        ("DuplicateLutAsset", "Duplicate"),
        ("DuplicateTransition", "Duplicate"),
        ("DuplicateTrackMix", "Duplicate"),
        ("VisualEffectOnAudioBus", "Placement"),
        ("AudioEffectOnClip", "Placement"),
        ("VisualEffectOnAudioMaster", "Placement"),
        ("IncompatibleTrack", "Placement"),
        ("TitleOnAudioTrack", "Placement"),
        ("FreezeOnAudioTrack", "Placement"),
        ("EditorialRequiresMedia", "Placement"),
        ("InvalidSourcePatchRouteKind", "Placement"),
        ("NotTitleClip", "Placement"),
        ("NotALegacyLook", "Placement"),
        ("TitleClipHasNoAudio", "Placement"),
        ("FreezeClipHasNoAudio", "Placement"),
        ("SpeedOnNonMediaClip", "Placement"),
        ("MissingBin", "Missing"),
        ("MissingStringOut", "Missing"),
        ("MissingSyncGroup", "Missing"),
        ("MissingAudioBus", "Missing"),
        ("AudioBusMissingTrack", "Missing"),
        ("MissingAsset", "Missing"),
        ("MissingTrack", "Missing"),
        ("MissingClip", "Missing"),
        ("MissingMarker", "Missing"),
        ("MissingEffect", "Missing"),
        ("MissingLutAsset", "Missing"),
        ("UnknownLutAsset", "Missing"),
        ("MissingTransition", "Missing"),
        ("BinSelfParent", "Structure"),
        ("BinCycle", "Structure"),
        ("BinHasChildren", "Structure"),
        ("ClipOverlap", "Structure"),
        ("ClipsUnsorted", "Structure"),
        ("ClipsNotAdjacent", "Structure"),
        ("SlideRequiresNeighbors", "Structure"),
        ("MarkersUnsorted", "Structure"),
        ("CaptionPresetMismatch", "Structure"),
        ("CurvePointCountAnimatedWithPoints", "Structure"),
        ("LutAssetInUse", "Structure"),
        ("ColorStageOrderViolation", "Structure"),
        ("TrackMixUnsorted", "Structure"),
        ("InvalidCurvePoints", "Structure"),
        ("NewTrackNotEmpty", "Structure"),
        ("AudioBusDuckingWithoutSidechain", "Structure"),
        ("AudioMasterDuckingUnsupported", "Structure"),
        ("SourceFingerprintIncomplete", "Relink"),
        ("InvalidSourceFingerprintHash", "Relink"),
        ("InvalidSourceFingerprintByteLength", "Relink"),
        ("EmptyRelinkCandidatePath", "Relink"),
        ("UnverifiedRelinkCandidate", "Relink"),
        ("RelinkMetadataMismatch", "Relink"),
        ("RelinkFingerprintMismatch", "Relink"),
        ("RelinkRequiresExplicitUnverifiedSource", "Relink"),
        ("ZeroProjectDuration", "Unrepresentable"),
        ("UnrepresentableSplit", "Unrepresentable"),
        ("UnrepresentableEditBoundary", "Unrepresentable"),
        ("ReplacementDurationMismatch", "Unrepresentable"),
        ("FitToFillUnrepresentable", "Unrepresentable"),
        ("IncorrectDocumentDuration", "Unrepresentable"),
        ("UnknownTitleParam", "UnknownName"),
        ("UnknownMarkerParam", "UnknownName"),
        ("UnknownEffect", "UnknownName"),
        ("UnknownEffectParam", "UnknownName"),
        ("UnknownTransition", "UnknownName"),
        ("UnknownTrackAutomationParameter", "UnknownName"),
        ("ClipIdExhausted", "Internal"),
        ("LinkIdExhausted", "Internal"),
        ("LutAssetIdExhausted", "Internal"),
        ("TimeOverflow", "Internal"),
        ("TimeMapping", "Internal"),
        ("InvalidColorManagement", "ColorPolicy"),
        ("UnsupportedColorNodeDomain", "ColorPolicy"),
        ("ZeroConfidenceColorOverride", "ColorPolicy"),
        ("InvalidColorOverrideProvenance", "ColorPolicy"),
        ("AssumedFromNotSuppliable", "ColorPolicy"),
        // MO2 R29: two on-audio-track placements, five semantic refusals.
        ("AdjustmentOnAudioTrack", "Placement"),
        ("SolidOnAudioTrack", "Placement"),
        ("AdjustmentClipHasNoAudio", "Malformed"),
        ("SolidClipHasNoAudio", "Malformed"),
        ("PictureOnlyClipHasNoAudio", "Malformed"),
        ("InvalidPictureOnlyClip", "Malformed"),
        ("SolidColorOnNonSolidClip", "Malformed"),
        ("EffectUnsupportedOnAdjustment", "Malformed"),
        ("TransitionUnsupportedOnAdjustment", "Malformed"),
        ("CompositeTooDeep", "Bounds"),
        ("CompositeTooManyLayers", "Bounds"),
        ("CompositeTooManyClips", "Bounds"),
        ("InvalidCompositeName", "Malformed"),
        ("InvalidTemplateFields", "Malformed"),
        ("BlenderSceneInComposite", "Malformed"),
        ("NestedInComposite", "Malformed"),
        ("UnsupportedProjectSize", "Malformed"),
        ("UnsupportedProjectRate", "Malformed"),
        ("DuplicateComposite", "Duplicate"),
        ("NotACompositeClip", "Placement"),
        ("MissingComposite", "Missing"),
        ("CompositeContainsItself", "Structure"),
        ("CompositeInUse", "Structure"),
        ("CompositeNotBreakable", "Structure"),
        ("InvalidTrackMatte", "Structure"),
        ("TrackMatteInUse", "Structure"),
        ("InvalidClipParent", "Structure"),
        ("MissingClipParent", "Structure"),
        ("CompositeNotMakeable", "Structure"),
        ("LinkAcrossTimelines", "Structure"),
        ("ProjectRateInUse", "Structure"),
        ("InvalidSampleAudio", "Malformed"),
        ("InvalidTimeRemap", "Malformed"),
        ("TrackIdExhausted", "Internal"),
        ("CompositeIdExhausted", "Internal"),
        ("ShapeOnAudioTrack", "Placement"),
        ("ShapeClipHasNoAudio", "Malformed"),
        ("NotShapeClip", "Malformed"),
        ("InvalidShape", "Malformed"),
        ("ParticleOnAudioTrack", "Placement"),
        ("ParticleClipHasNoAudio", "Malformed"),
        ("InvalidParticle", "Malformed"),
        ("UnknownBlenderScene", "Missing"),
        ("UnknownModelAsset", "Missing"),
        ("DuplicateBlenderScene", "Duplicate"),
        ("DuplicateModelAsset", "Duplicate"),
        ("DuplicateModelHash", "Duplicate"),
        ("InvalidBlenderScene", "Malformed"),
        ("TooManyBlenderScenes", "Bounds"),
        ("InvalidModelAsset", "Malformed"),
        ("ModelAnimationMissing", "Missing"),
        ("ModelPartMissing", "Missing"),
        ("ModelCameraMissing", "Missing"),
        ("StaleBlenderScene", "Structure"),
        ("ModelAssetInUse", "Structure"),
        ("ModelAssetIdExhausted", "Internal"),
        ("ModelOnAudioTrack", "Placement"),
        ("ModelClipHasNoAudio", "Malformed"),
        ("InvalidModel", "Malformed"),
    ];

    /// §3.3 rule 20's precedence applied **per variant**: all `Operation`
    /// variant names with the subject kind the rule assigns each one.
    ///
    /// Read off `Operation`'s own declaration — which id fields the variant
    /// carries — rather than off the accessor, so a variant that answers with
    /// the wrong kind fails here (review-2 S4).
    const OPERATION_SUBJECTS: [(&str, &str); 98] = [
        ("SetMotionTrack", "Project"),
        ("AddAsset", "Asset"),
        ("RelinkAsset", "Asset"),
        ("SetAssetColorDescription", "Asset"),
        ("SetColorContext", "Project"),
        ("UpsertBin", "Project"),
        ("RemoveBin", "Project"),
        ("SetAssetBin", "Asset"),
        ("UpsertStringOut", "Project"),
        ("RemoveStringOut", "Project"),
        ("UpsertSyncGroup", "Project"),
        ("RemoveSyncGroup", "Project"),
        ("UpsertAudioBus", "Chain"),
        ("RemoveAudioBus", "Chain"),
        ("SetAudioMaster", "Chain"),
        ("SetPanLaw", "Project"),
        ("AddTrack", "Track"),
        ("RemoveTrack", "Track"),
        ("SwapTracks", "Track"),
        ("SetTrackSyncLock", "Track"),
        ("SetTrackMix", "Track"),
        ("SetTrackAutomation", "Track"),
        ("AddSampleAudio", "Asset"),
        ("EditSampleAudio", "Clip"),
        ("AddClip", "Asset"),
        ("AddTitle", "Track"),
        ("SplitClip", "Clip"),
        ("TrimClip", "Clip"),
        ("MoveClip", "Clip"),
        ("OverwriteMove", "Project"),
        ("ThreePointEdit", "Asset"),
        ("PatchedThreePointEdit", "Asset"),
        ("SlipClip", "Clip"),
        ("RollEdit", "Clip"),
        ("SlideClip", "Clip"),
        ("ReplaceClip", "Clip"),
        ("FitToFill", "Clip"),
        ("DeleteClip", "Clip"),
        ("RippleDeleteClip", "Clip"),
        ("RippleInsertGap", "Track"),
        ("LinkClips", "Project"),
        ("UnlinkClips", "Project"),
        ("AddMarker", "Project"),
        ("RemoveMarker", "Project"),
        ("MoveMarker", "Project"),
        ("AddEffect", "Clip"),
        ("InsertEffect", "Clip"),
        ("RemoveEffect", "Clip"),
        ("SetEffectParam", "Clip"),
        ("SetEffectKeyframes", "Clip"),
        ("ClearEffectKeyframes", "Clip"),
        ("UpsertEffectKeyframe", "Clip"),
        ("RemoveEffectKeyframe", "Clip"),
        ("SetEffectEnabled", "Clip"),
        ("SetClipEnabled", "Clip"),
        ("SetClipEnabledCurve", "Clip"),
        ("CopyClipAttributes", "Clip"),
        ("ConvertLegacyLook", "Clip"),
        ("AddLutAsset", "LutAsset"),
        ("RemoveLutAsset", "LutAsset"),
        ("SetTitleParam", "Clip"),
        ("SetTitleRevealCurve", "Clip"),
        ("SetTitleAnimation", "Clip"),
        ("SetClipAudio", "Clip"),
        ("SetClipGainEnvelope", "Clip"),
        ("AddTransition", "Clip"),
        ("RemoveTransition", "Clip"),
        ("SetMarkerParam", "Project"),
        ("AddFreezeFrame", "Asset"),
        ("SetClipSpeed", "Clip"),
        ("SetClipBlendMode", "Clip"),
        ("AddAdjustmentClip", "Track"),
        ("AddSolidClip", "Track"),
        ("SetSolidColor", "Clip"),
        ("AddComposite", "Project"),
        ("RenameComposite", "Project"),
        ("SetTemplateFields", "Project"),
        ("RemoveComposite", "Project"),
        ("AddCompositeClip", "Track"),
        ("MakeComposite", "Project"),
        ("BreakComposite", "Project"),
        ("InComposite", "Inner"),
        ("SetClipTrackMatte", "Clip"),
        ("PasteClips", "Project"),
        ("SetProjectFormat", "Project"),
        ("SetClipTimeRemap", "Clip"),
        ("TrimRemappedClip", "Clip"),
        ("SetClipParent", "Clip"),
        ("AddShapeClip", "Track"),
        ("SetShapeKind", "Clip"),
        ("AddParticleClip", "Track"),
        ("SetBlenderScene", "Project"),
        ("AddModelAsset", "Project"),
        ("UpdateModelAsset", "Project"),
        ("RemoveModelAsset", "Project"),
        ("AddModelClip", "Track"),
        ("SetModelScreen", "Clip"),
        ("SetModelCamera", "Clip"),
    ];

    /// `IN1b` §9 clause 1: the match is exhaustive over all `OpError`
    /// variants with no wildcard, every family is non-empty, and **every
    /// variant** is in the family Appendix A gives it.
    #[test]
    fn in1b_every_op_error_variant_has_a_family() {
        let body = single_fn_impl_body("pub const fn incident_family(&self) -> IncidentFamily {");
        let grouped = arms_by_result(&body, "IncidentFamily");

        // Per variant, both ways: what the accessor groups must equal what
        // Appendix A declares, name for name. Counting alone would let two
        // variants swap families and still pass (review-2 S4).
        let mut implemented = std::collections::BTreeMap::new();
        for (family, members) in &grouped {
            for member in members {
                assert!(
                    implemented.insert(member.clone(), family.clone()).is_none(),
                    "{member} is in two families"
                );
            }
        }
        let declared: std::collections::BTreeMap<String, String> = APPENDIX_A
            .iter()
            .map(|(variant, family)| ((*variant).to_owned(), (*family).to_owned()))
            .collect();
        assert_eq!(
            declared.len(),
            224,
            "Appendix A names 224 distinct variants"
        );
        assert_eq!(implemented.len(), 224, "the accessor names 224 variants");
        for (variant, family) in &declared {
            assert_eq!(
                implemented.get(variant),
                Some(family),
                "{variant} is not in Appendix A's family"
            );
        }
        for variant in implemented.keys() {
            assert!(
                declared.contains_key(variant),
                "{variant} is classified but is not in Appendix A"
            );
        }
        // Every family still has at least one member.
        assert_eq!(
            grouped.len(),
            11,
            "every family must have at least one member, got {:?}",
            grouped.keys().collect::<Vec<_>>()
        );

        // Every family answers with a distinct, non-empty code string.
        let mut codes = std::collections::BTreeSet::new();
        for family in [
            IncidentFamily::Bounds,
            IncidentFamily::Malformed,
            IncidentFamily::Duplicate,
            IncidentFamily::Placement,
            IncidentFamily::Missing,
            IncidentFamily::Structure,
            IncidentFamily::Relink,
            IncidentFamily::Unrepresentable,
            IncidentFamily::UnknownName,
            IncidentFamily::Internal,
            IncidentFamily::ColorPolicy,
        ] {
            assert!(family.code().starts_with("operation_"));
            assert!(codes.insert(family.code()));
        }
        assert_eq!(codes.len(), 11);

        // And a live rejection of each family answers with it.
        for (error, family) in family_representatives() {
            assert_eq!(error.incident_family(), family, "{error}");
        }
    }

    /// One live rejection per family, so the source-read counts above are
    /// anchored to values the accessor actually classifies.
    fn family_representatives() -> Vec<(OpError, IncidentFamily)> {
        vec![
            (
                OpError::TooManyColorNodes {
                    clip: ClipId(1),
                    limit: 8,
                    actual: 9,
                },
                IncidentFamily::Bounds,
            ),
            (OpError::EmptyBinName(BinId(1)), IncidentFamily::Malformed),
            (OpError::DuplicateBin(BinId(2)), IncidentFamily::Duplicate),
            (
                OpError::TitleOnAudioTrack(TrackId(3)),
                IncidentFamily::Placement,
            ),
            (OpError::MissingBin(BinId(4)), IncidentFamily::Missing),
            (OpError::BinCycle(BinId(5)), IncidentFamily::Structure),
            (
                OpError::EmptyRelinkCandidatePath { asset: AssetId(6) },
                IncidentFamily::Relink,
            ),
            (
                OpError::ZeroProjectDuration(ClipId(7)),
                IncidentFamily::Unrepresentable,
            ),
            (
                OpError::UnknownEffect("no_such_effect".to_owned()),
                IncidentFamily::UnknownName,
            ),
            (OpError::TimeOverflow, IncidentFamily::Internal),
            (
                OpError::InvalidColorOverrideProvenance {
                    asset: AssetId(8),
                    actual: ColorProvenance::StreamMetadata,
                },
                IncidentFamily::ColorPolicy,
            ),
        ]
    }

    /// `IN1b` §3.1 rule 4: six of the seven `TimeMappingError` variants are
    /// person-fixable, and `OpError::TimeMapping` delegates to them.
    #[test]
    fn in1b_time_mapping_delegates_to_its_own_seven_variants() {
        for (inner, family) in [
            (
                TimeMappingError::InvalidRate {
                    numerator: 0,
                    denominator: 1,
                },
                IncidentFamily::Malformed,
            ),
            (
                TimeMappingError::NegativeFrames(TimeCode(-1)),
                IncidentFamily::Bounds,
            ),
            (TimeMappingError::Overflow, IncidentFamily::Internal),
            (
                TimeMappingError::InvalidRange { start: 4, end: 2 },
                IncidentFamily::Malformed,
            ),
            (
                TimeMappingError::InexactDuration {
                    source_start: 3,
                    project_duration: 3,
                },
                IncidentFamily::Unrepresentable,
            ),
            (
                TimeMappingError::NoCoveringSourceRange {
                    project_duration: 3,
                    source_duration: 2,
                },
                IncidentFamily::Unrepresentable,
            ),
            (
                TimeMappingError::SourceTooShortToCover {
                    project_duration: 3,
                    source_duration: 1,
                    minimum_source_frames: 2,
                },
                IncidentFamily::Bounds,
            ),
        ] {
            assert_eq!(inner.incident_family(), family, "{inner}");
            assert_eq!(
                OpError::TimeMapping(inner.clone()).incident_family(),
                inner.incident_family(),
                "the delegating arm must not decide for itself"
            );
        }
        // Exactly one of the seven is internal, which is the whole reason the
        // arm delegates rather than declaring the enum `Internal`.
        let body = single_fn_impl_body("pub const fn incident_family(&self) -> IncidentFamily {");
        assert!(body.contains("Self::TimeMapping(inner) => inner.incident_family()"));
    }

    /// `IN1b` §3.1 rule 6: `incident_code()` agrees with
    /// `IncidentCode::Operation(incident_family())` except for the named overrides.
    #[test]
    fn in1b_only_lut_policy_and_colour_management_have_per_variant_codes() {
        let body = single_fn_impl_body("pub const fn incident_code(&self) -> IncidentCode {");
        let overrides = arms_by_result(&body, "IncidentCode");
        assert_eq!(
            overrides.get("LutAssetPolicy").map(Vec::len),
            Some(2),
            "exactly two LUT variants earn a per-variant code"
        );
        assert_eq!(overrides.len(), 3);
        assert_eq!(overrides["ColorContextInvalid"], ["InvalidColorManagement"]);
        assert_eq!(
            overrides["ColorNodeDomainUnsupported"],
            ["UnsupportedColorNodeDomain"]
        );

        for error in [
            OpError::InvalidLutAssetHash {
                lut_asset: LutAssetId(1),
                observed: "sha256:0".to_owned(),
                allowed: "the recorded hash",
            },
            OpError::InvalidLutAssetMetadata {
                field: "size",
                observed: "0".to_owned(),
                allowed: "33",
            },
        ] {
            assert_eq!(
                error.incident_code(),
                IncidentCode::LutAssetPolicy,
                "{error}"
            );
            // The family map stays total, so Appendix A remains a partition.
            assert_eq!(
                error.incident_family(),
                IncidentFamily::Malformed,
                "{error}"
            );
        }

        for (error, family) in family_representatives() {
            assert_eq!(
                error.incident_code(),
                IncidentCode::Operation(family),
                "{error}"
            );
        }
    }

    /// `IN1b` §9 clause 8 through §3.3 rule 20: the accessor covers all
    /// `Operation` variants with no wildcard and answers by the declared
    /// precedence `Clip` -> `Asset` -> `Track` -> `Chain` -> `Project`.
    #[test]
    // The value assertions are the point: one constructed `Operation` per
    // precedence rung, written out so a reader can see which id each one names.
    #[allow(clippy::too_many_lines)]
    fn in1b_every_operation_names_its_incident_subject() {
        let body = single_fn_impl_body("pub fn incident_subject(&self) -> IncidentSubject {");
        let grouped = arms_by_result(&body, "IncidentSubject");

        // Per variant, both ways, for the same reason the family test is
        // (review-2 S4): a variant that answered `Project` where it should
        // answer `Track` would cancel against one that did the reverse.
        let mut implemented = std::collections::BTreeMap::new();
        for (kind, members) in &grouped {
            for member in members {
                assert!(
                    implemented.insert(member.clone(), kind.clone()).is_none(),
                    "{member} answers twice"
                );
            }
        }
        let declared: std::collections::BTreeMap<String, String> = OPERATION_SUBJECTS
            .iter()
            .map(|(variant, kind)| ((*variant).to_owned(), (*kind).to_owned()))
            .collect();
        assert_eq!(declared.len(), 98, "`Operation` has 98 distinct variants");
        assert_eq!(implemented.len(), 98, "the accessor covers every variant");
        for (variant, kind) in &declared {
            assert_eq!(
                implemented.get(variant),
                Some(kind),
                "{variant} does not answer with the subject kind rule 20 gives it"
            );
        }
        for variant in implemented.keys() {
            assert!(
                declared.contains_key(variant),
                "{variant} answers but is not in the declared table"
            );
        }
        assert_eq!(
            grouped.len(),
            7,
            "all six operation-reachable subject kinds are reachable, and the held edit's own"
        );

        // The precedence itself, on values (`IN1b` §7 item 4).
        assert_eq!(
            Operation::AddClip {
                track: TrackId(1),
                asset: AssetId(2),
                at: TimeCode(0),
                source: TimeCode(0)..TimeCode(5),
            }
            .incident_subject(),
            IncidentSubject::Asset(AssetId(2)),
            "`AddClip` names an asset and a track; the asset is narrower"
        );
        assert_eq!(
            Operation::TrimClip {
                clip: ClipId(9),
                new_source: TimeCode(0)..TimeCode(5),
            }
            .incident_subject(),
            IncidentSubject::Clip(ClipId(9))
        );
        // The track-addressed variants. `IN1b` §0.3 D3 names five; applying
        // rule 20's precedence, `AddTitle` and `RippleInsertGap` address a
        // track and nothing narrower too, so **seven** answer `Track`
        // (erratum `IN1b`-A-R11). `AddTrack` carries the whole `Track`, so its
        // id comes off the payload rather than off a field.
        assert_eq!(
            Operation::AddTrack {
                track: Track {
                    id: TrackId(3),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: Vec::new(),
                },
            }
            .incident_subject(),
            IncidentSubject::Track(TrackId(3)),
            "`AddTrack` reads the id off the track it carries"
        );
        for operation in [
            Operation::RemoveTrack { track: TrackId(3) },
            Operation::SwapTracks {
                track: TrackId(3),
                other: TrackId(2),
            },
            Operation::SetTrackSyncLock {
                track: TrackId(3),
                locked: true,
            },
            Operation::SetTrackMix {
                track: TrackId(3),
                gain_tenth_db: 0,
                pan_percent: 0,
                mute: false,
                solo: false,
            },
            Operation::SetTrackAutomation {
                track: TrackId(3),
                parameter: "gain".to_owned(),
                curve: None,
            },
            Operation::AddTitle {
                track: TrackId(3),
                at: TimeCode(0),
                duration: TimeCode(10),
                title: Title::default(),
            },
            Operation::RippleInsertGap {
                track: TrackId(3),
                at: TimeCode(0),
                duration: TimeCode(10),
            },
        ] {
            assert_eq!(
                operation.incident_subject(),
                IncidentSubject::Track(TrackId(3)),
                "{operation:?}"
            );
        }
        // The three chain-addressed ones. `UpsertAudioBus` carries the whole
        // bus, so its id comes off the payload.
        assert_eq!(
            Operation::UpsertAudioBus {
                bus: AudioBus {
                    id: AudioBusId(4),
                    name: "dialogue".to_owned(),
                    tracks: Vec::new(),
                    gain_tenth_db: 0,
                    gain_curve: None,
                    effects: Vec::new(),
                    ducking_sidechain_tracks: Vec::new(),
                },
            }
            .incident_subject(),
            IncidentSubject::Chain(AudioChain::Bus(AudioBusId(4))),
            "`UpsertAudioBus` reads the id off the bus it carries"
        );
        assert_eq!(
            Operation::RemoveAudioBus { bus: AudioBusId(4) }.incident_subject(),
            IncidentSubject::Chain(AudioChain::Bus(AudioBusId(4)))
        );
        assert_eq!(
            Operation::SetAudioMaster {
                master: AudioMaster::default(),
            }
            .incident_subject(),
            IncidentSubject::Chain(AudioChain::Master)
        );
        // And one that addresses nothing narrower than the document.
        assert_eq!(
            Operation::SetPanLaw {
                law: PanLaw::default()
            }
            .incident_subject(),
            IncidentSubject::Project
        );
        // The LUT-asset rung (ruling N5). `AddLutAsset` carries the whole
        // `LutAsset`, so its id comes off the payload; `RemoveLutAsset` names
        // the id directly. `ConvertLegacyLook` carries a `LutAssetId` too and
        // still answers `Clip`, because `Clip` is the narrower rung.
        assert_eq!(
            Operation::RemoveLutAsset {
                lut_asset: LutAssetId(5),
            }
            .incident_subject(),
            IncidentSubject::LutAsset(LutAssetId(5))
        );
        assert_eq!(
            Operation::ConvertLegacyLook {
                clip: ClipId(8),
                effect: EffectId(1),
                lut_asset: LutAssetId(5),
                mix_basis_points: 10_000,
            }
            .incident_subject(),
            IncidentSubject::Clip(ClipId(8)),
            "`Clip` outranks `LutAsset`"
        );

        // A set of clips has no single narrowest id.
        assert_eq!(
            Operation::LinkClips {
                clips: vec![ClipId(1), ClipId(2)],
            }
            .incident_subject(),
            IncidentSubject::Project
        );
    }
}
