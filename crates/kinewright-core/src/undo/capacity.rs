//! Typed capacity bounds and the single candidate copy that preserves capacity.
use crate::undo::Error;
use crate::{
    AssetId, AudioBus, AudioBusId, AudioMaster, AudioMix, AutomationCurve, BinId, BlendMode, Clip,
    ClipContent, ClipId, ColorContext, ColorDescription, CompositeId, CompositeShot, Document,
    Effect, EffectId, Fidelity, FreezeFrame, ImportRecord, InterchangeFormat,
    InvestigatorPreferences, Keyframe, Lettering, LinkId, LossBound, LossCode, LossRow, LossSite,
    LutAsset, LutAssetId, LutAssetKind, LutAssetSource, Marker, MarkerId, MediaAsset, MediaBin,
    MediaCatalog, MediaCounts, MediaKind, MediaSourceFingerprint, ModelAsset, ModelAssetId,
    MotionFollower, MotionTrack, OpenComposite, Operation, PanLaw, ParamValue, PastedClip,
    Rational, RelinkCandidate, RemoteLocator, SolidColor, SourceSelect, StringOut, StringOutId,
    SyncGroup, SyncGroupId, SyncGroupMember, TemplateField, TemplateFields, TimeCode, TimeRemap,
    TimeRemapFractions, Title, Track, TrackId, TrackKind, TrackMix, Transition,
};
use crate::{
    AudioEdit, BlenderScene, ModelCamera, ModelClip, ModelScreen, MotionTiming, SampleAudio,
    SampleEnvelope, SourceAudioSettings,
};
use std::{collections::BTreeMap, mem::size_of, path::PathBuf};
/// Source capacity and canonical wire replay capacity are both admitted.
#[derive(Clone, Copy)]
pub(crate) enum Allocation {
    Actual,
    Canonical,
    ReplaySafe,
}
fn slots(len: usize, capacity: usize, layout: Allocation, minimum: usize) -> usize {
    if matches!(layout, Allocation::Actual) {
        return capacity;
    }
    let canonical = if len == 0 {
        0
    } else {
        len.checked_next_power_of_two()
            .unwrap_or(usize::MAX)
            .max(minimum)
    };
    match layout {
        Allocation::Actual => capacity,
        Allocation::Canonical => canonical,
        Allocation::ReplaySafe => capacity.max(canonical),
    }
}
pub(crate) trait Heap {
    fn measured(&self, layout: Allocation) -> Result<u64, Error>;
    fn heap(&self) -> Result<u64, Error> {
        self.measured(Allocation::Actual)
    }
}
fn sum(values: impl IntoIterator<Item = Result<u64, Error>>) -> Result<u64, Error> {
    values
        .into_iter()
        .try_fold(0u64, |n, v| n.checked_add(v?).ok_or(Error::Capacity))
}
fn allocation<T>(n: usize) -> Result<u64, Error> {
    (n as u64)
        .checked_mul(size_of::<T>() as u64)
        .ok_or(Error::Capacity)
}
trait Preserve: Heap + Sized {
    fn copied(&self, layout: Allocation) -> Self;
}
fn inline_copy<T: Clone>(value: &T) -> T {
    value.clone()
}
macro_rules! inline {($($t:ty),*$(,)?)=>{$(
impl Heap for $t {fn measured(&self, _layout: Allocation) ->Result<u64,Error>{const {assert!(!std::mem::needs_drop::<$t>(),"owned field must be charged");} Ok(0)}}
impl Preserve for $t {fn copied(&self, _layout: Allocation)->Self{inline_copy(self)}}
)*};}
inline!(
    crate::SampleGain,
    crate::SpectralCorrection,
    crate::ProtectedFrames,
    crate::ClipMove,
    bool,
    u8,
    i16,
    u16,
    u32,
    u64,
    i32,
    i64,
    usize,
    AssetId,
    TrackId,
    ClipId,
    MarkerId,
    EffectId,
    BinId,
    StringOutId,
    SyncGroupId,
    AudioBusId,
    LutAssetId,
    ModelAssetId,
    crate::BlenderSceneId,
    crate::MatchedCamera,
    LinkId,
    CompositeId,
    TimeCode,
    Rational,
    MediaKind,
    TrackKind,
    ColorDescription,
    crate::ColorPipelineState,
    crate::WorkingSpace,
    crate::WorkingReference,
    crate::DeliveryLane,
    crate::SourceInterpretation,
    crate::OutputTarget,
    crate::HdrMetadataScope,
    crate::HdrMetadataKind,
    BlendMode,
    crate::TrackMatte,
    crate::FrameSampling,
    crate::ParentLink,
    PanLaw,
    LutAssetKind,
    SolidColor,
    crate::ShapeKind,
    crate::ParticlePreset,
    FreezeFrame,
    InterchangeFormat,
    LossCode,
    Fidelity,
    LossBound,
    MediaCounts,
    crate::title::TitlePosition,
    crate::TitleAlignment,
    crate::TextMove,
    crate::CaptionPreset,
    crate::automation::KeyframeInterpolation,
    crate::editorial::ThreePointMode,
    crate::TrackMotion,
    crate::MotionTarget,
    crate::MotionCorrection,
    crate::MotionSample
);
impl<T: Heap> Heap for Option<T> {
    fn measured(&self, layout: Allocation) -> Result<u64, Error> {
        self.as_ref().map_or(Ok(0), |value| value.measured(layout))
    }
}
impl<T: Heap> Heap for Vec<T> {
    fn measured(&self, layout: Allocation) -> Result<u64, Error> {
        sum([
            allocation::<T>(slots(
                self.len(),
                self.capacity(),
                layout,
                if size_of::<T>() == 1 {
                    8
                } else if size_of::<T>() <= 1024 {
                    4
                } else {
                    1
                },
            ))?,
            u64::from(
                slots(
                    self.len(),
                    self.capacity(),
                    layout,
                    if size_of::<T>() == 1 {
                        8
                    } else if size_of::<T>() <= 1024 {
                        4
                    } else {
                        1
                    },
                ) > 0,
            ) * 16,
        ]
        .into_iter()
        .map(Ok)
        .chain(self.iter().map(|value| value.measured(layout))))
    }
}
impl Heap for String {
    fn measured(&self, layout: Allocation) -> Result<u64, Error> {
        let bytes = slots(self.len(), self.capacity(), layout, 8);
        Ok(bytes as u64 + u64::from(bytes > 0) * 16)
    }
}
// A boxed string owns exactly its UTF-8 bytes, including after
// deserialization or cloning. It has no growable buffer to pad.
impl Heap for Box<str> {
    fn measured(&self, _layout: Allocation) -> Result<u64, Error> {
        Ok(self.len() as u64 + u64::from(!self.is_empty()) * 16)
    }
}
impl Preserve for Box<str> {
    fn copied(&self, _layout: Allocation) -> Self {
        self.clone()
    }
}
impl Heap for PathBuf {
    fn measured(&self, layout: Allocation) -> Result<u64, Error> {
        let bytes = slots(self.as_os_str().len(), self.capacity(), layout, 8);
        Ok(bytes as u64 + u64::from(bytes > 0) * 16)
    }
}
impl<A: Heap, B: Heap> Heap for (A, B) {
    fn measured(&self, layout: Allocation) -> Result<u64, Error> {
        sum([self.0.measured(layout), self.1.measured(layout)])
    }
}
impl<T: Heap, const N: usize> Heap for [T; N] {
    fn measured(&self, layout: Allocation) -> Result<u64, Error> {
        sum(self.iter().map(|value| value.measured(layout)))
    }
}
impl<T: Heap> Heap for std::ops::Range<T> {
    fn measured(&self, layout: Allocation) -> Result<u64, Error> {
        sum([self.start.measured(layout), self.end.measured(layout)])
    }
}
impl<K: Heap, V: Heap> Heap for BTreeMap<K, V> {
    fn measured(&self, layout: Allocation) -> Result<u64, Error> {
        // A node has at most eleven entries and twelve child links. One node per
        // entry plus an empty root is conservative even after removals.
        let node = allocation::<(K, V)>(11)?
            .checked_add(128)
            .ok_or(Error::Capacity)?;
        let nodes = (self.len() as u64 + 1)
            .checked_mul(node)
            .ok_or(Error::Capacity)?;
        sum(std::iter::once(Ok(nodes)).chain(
            self.iter()
                .flat_map(|(k, v)| [k.measured(layout), v.measured(layout)]),
        ))
    }
}
impl<T: Preserve> Preserve for Option<T> {
    fn copied(&self, layout: Allocation) -> Self {
        self.as_ref().map(|value| value.copied(layout))
    }
}
impl<T: Preserve> Preserve for Vec<T> {
    fn copied(&self, layout: Allocation) -> Self {
        let mut result = Vec::with_capacity(slots(
            self.len(),
            self.capacity(),
            layout,
            if size_of::<T>() == 1 {
                8
            } else if size_of::<T>() <= 1024 {
                4
            } else {
                1
            },
        ));
        result.extend(self.iter().map(|value| value.copied(layout)));
        result
    }
}
impl Preserve for String {
    fn copied(&self, layout: Allocation) -> Self {
        let mut result = Self::with_capacity(slots(self.len(), self.capacity(), layout, 8));
        result.push_str(self);
        result
    }
}
impl Preserve for PathBuf {
    fn copied(&self, layout: Allocation) -> Self {
        let mut result = std::ffi::OsString::with_capacity(slots(
            self.as_os_str().len(),
            self.capacity(),
            layout,
            8,
        ));
        result.push(self.as_os_str());
        Self::from(result)
    }
}
impl<A: Preserve, B: Preserve> Preserve for (A, B) {
    fn copied(&self, layout: Allocation) -> Self {
        (self.0.copied(layout), self.1.copied(layout))
    }
}
impl<T: Preserve, const N: usize> Preserve for [T; N] {
    fn copied(&self, layout: Allocation) -> Self {
        std::array::from_fn(|i| self[i].copied(layout))
    }
}
impl<T: Preserve> Preserve for std::ops::Range<T> {
    fn copied(&self, layout: Allocation) -> Self {
        self.start.copied(layout)..self.end.copied(layout)
    }
}
impl<K: Preserve + Ord, V: Preserve> Preserve for BTreeMap<K, V> {
    fn copied(&self, layout: Allocation) -> Self {
        self.iter()
            .map(|(k, v)| (k.copied(layout), v.copied(layout)))
            .collect()
    }
}
macro_rules! fields{($t:ident{$($f:ident),*$(,)?})=>{
impl Heap for $t{fn measured(&self, layout: Allocation) ->Result<u64,Error>{let Self{$($f),*}=self;sum([$($f.measured(layout)),*])}}
impl Preserve for $t{fn copied(&self, layout: Allocation)->Self{let Self{$($f),*}=self;Self{$($f:$f.copied(layout)),*}}}
};}
impl Heap for RemoteLocator {
    fn measured(&self, layout: Allocation) -> Result<u64, Error> {
        self.0.measured(layout)
    }
}
impl Preserve for RemoteLocator {
    fn copied(&self, layout: Allocation) -> Self {
        Self::new(self.0.copied(layout))
    }
}
use crate::{ColorManagement, HdrMetadataRecord};
fields!(ColorContext {
    pipeline_state,
    working,
    monitoring,
    delivery,
    management
});
fields!(ColorManagement {
    working_reference,
    sources,
    outputs,
    preview
});
fields!(HdrMetadataRecord {
    scope,
    kind,
    fields
});
fields!(MediaAsset {
    id,
    path,
    remote_locator,
    name,
    duration,
    fps,
    kind,
    resolution,
    source_fingerprint,
    color_description,
    hdr_source_metadata,
    assumed_from
});
fields!(RelinkCandidate {
    path,
    fingerprint,
    kind,
    fps,
    duration,
    resolution
});
fields!(Effect {
    id,
    name,
    parameters,
    keyframes,
    enabled,
    enabled_curve
});
fields!(Clip {
    id,
    asset,
    source_range,
    content,
    timeline_start,
    effects,
    transition_in,
    link,
    picture_only,
    audio_gain_tenth_db,
    audio_fade_in_frames,
    audio_fade_out_frames,
    audio_gain_curve,
    speed_percent,
    enabled,
    enabled_curve,
    blend_mode,
    track_matte,
    parent,
    time_remap
});
fields!(Track {
    id,
    kind,
    name,
    sync_lock,
    clips
});
fields!(PastedClip { track, clip });
fields!(Marker {
    id,
    position,
    label,
    color_token
});
fields!(MediaBin {
    id,
    name,
    parent,
    assets
});
fields!(SourceSelect {
    asset,
    source,
    label
});
fields!(StringOut { id, name, selects });
fields!(SyncGroupMember {
    asset,
    offset,
    angle_name
});
fields!(SyncGroup { id, name, members });
fields!(MediaCatalog {
    bins,
    string_outs,
    sync_groups
});
fields!(AudioBus {
    id,
    name,
    tracks,
    gain_tenth_db,
    gain_curve,
    effects,
    ducking_sidechain_tracks
});
fields!(TrackMix {
    track,
    gain_tenth_db,
    pan_percent,
    gain_curve,
    pan_curve,
    mute,
    solo
});
fields!(AudioMaster {
    gain_tenth_db,
    gain_curve,
    effects
});
fields!(AudioMix {
    buses,
    tracks,
    master,
    pan_law
});
fields!(LutAsset {
    id,
    sha256,
    title,
    kind,
    size,
    byte_len,
    domain_min_millionths,
    domain_max_millionths,
    authored_space,
    source
});
fields!(BlenderScene {
    id,
    sha256,
    byte_len,
    title,
    source_path
});
fields!(ModelAsset {
    id,
    sha256,
    title,
    byte_len,
    source_path,
    triangles,
    animation,
    ignored_extensions,
    parts,
    cameras
});
fields!(ModelScreen { part, shot });
impl Heap for ModelCamera {
    fn measured(&self, layout: Allocation) -> Result<u64, Error> {
        match self {
            Self::Matched(camera) => camera.measured(layout),
            Self::File { key } => key.measured(layout),
        }
    }
}
impl Preserve for ModelCamera {
    fn copied(&self, layout: Allocation) -> Self {
        match self {
            Self::Matched(camera) => Self::Matched(*camera),
            Self::File { key } => Self::File {
                key: key.copied(layout),
            },
        }
    }
}
impl Heap for ModelClip {
    fn measured(&self, layout: Allocation) -> Result<u64, Error> {
        match self {
            Self::Plain(asset) => asset.measured(layout),
            Self::Screen { asset, screen } => {
                sum([asset.measured(layout), screen.measured(layout)])
            }
            Self::Camera {
                asset,
                camera,
                screen,
            } => sum([
                asset.measured(layout),
                camera.measured(layout),
                screen.measured(layout),
            ]),
        }
    }
}
impl Preserve for ModelClip {
    fn copied(&self, layout: Allocation) -> Self {
        match self {
            Self::Plain(asset) => Self::Plain(*asset),
            Self::Screen { asset, screen } => Self::Screen {
                asset: *asset,
                screen: screen.copied(layout),
            },
            Self::Camera {
                asset,
                camera,
                screen,
            } => Self::Camera {
                asset: *asset,
                camera: camera.copied(layout),
                screen: screen.copied(layout),
            },
        }
    }
}
fields!(Document {
    tracks,
    media_pool,
    markers,
    catalog,
    audio_mix,
    color_context,
    lut_assets,
    model_assets,
    blender_scenes,
    investigator,
    imported_from,
    composites,
    motion_tracks,
    opened,
    fps,
    resolution,
    duration
});
fields!(CompositeShot {
    id,
    name,
    tracks,
    markers,
    audio_mix,
    fps,
    resolution,
    duration,
    template_fields
});
fields!(OpenComposite {
    id,
    name,
    template_fields
});
fields!(TemplateField {
    clip,
    name,
    outline
});
impl Heap for TemplateFields {
    fn measured(&self, layout: Allocation) -> Result<u64, Error> {
        match self {
            Self::All => Ok(0),
            Self::Selected(fields) => fields.measured(layout),
        }
    }
}
impl Preserve for TemplateFields {
    fn copied(&self, layout: Allocation) -> Self {
        match self {
            Self::All => Self::All,
            Self::Selected(fields) => Self::Selected(fields.copied(layout)),
        }
    }
}
fields!(ImportRecord {
    format,
    format_version,
    source_name,
    source_sha256,
    start_offset_frames,
    items,
    exact,
    approximated,
    dropped,
    media,
    estimated_assets,
    retimed_source_end_drift_frames,
    rows,
    omitted_codes
});
fields!(LossRow {
    code,
    fidelity,
    count,
    bound,
    unverified,
    names,
    at
});
fields!(LossSite {
    source,
    frame,
    clip
});
fields!(MediaSourceFingerprint {
    content_sha256,
    byte_len
});
fields!(InvestigatorPreferences { muted_codes });
fields!(Title {
    text,
    font_size_token,
    color_token,
    position,
    alignment,
    background_scrim,
    fade_in_frames,
    fade_out_frames,
    caption_preset,
    words_revealed,
    words_revealed_curve,
    lettering
});
fields!(Lettering {
    spacing,
    spacing_curve,
    entrance,
    exit,
    hidden_before,
    hidden_after
});
fields!(MotionTiming {
    protected,
    reference_frames,
    reference_positions
});
fields!(MotionFollower {
    clip,
    effect,
    target,
    signature
});
fields!(MotionTrack {
    timeline,
    source_clip,
    source_signature,
    center,
    box_size,
    step_frames,
    corrections,
    motion,
    samples,
    followers
});
impl<T: Heap> Heap for Box<T> {
    fn measured(&self, layout: Allocation) -> Result<u64, Error> {
        sum([
            Ok(size_of::<T>() as u64 + 16),
            self.as_ref().measured(layout),
        ])
    }
}
impl<T: Preserve> Preserve for Box<T> {
    fn copied(&self, layout: Allocation) -> Self {
        Box::new(self.as_ref().copied(layout))
    }
}
fields!(AutomationCurve { keyframes, motion });
fields!(TimeRemapFractions {
    divisor,
    remainders
});
fields!(TimeRemap {
    curve,
    fractions,
    duration,
    sampling
});
fields!(Keyframe {
    at,
    value,
    interpolation,
    tangent_in,
    tangent_out
});
fields!(Transition { name, duration });
impl Heap for ParamValue {
    fn measured(&self, layout: Allocation) -> Result<u64, Error> {
        match self {
            Self::Text(v) => v.measured(layout),
            Self::Integer(_) | Self::Boolean(_) => Ok(0),
        }
    }
}
fields!(SampleAudio {
    at,
    source,
    decoded_frames,
    settings
});
fields!(SourceAudioSettings { envelope, repair });
fields!(SampleEnvelope {
    offset,
    length,
    fade_in,
    fade_out,
    gain
});
impl Heap for ClipContent {
    fn measured(&self, layout: Allocation) -> Result<u64, Error> {
        match self {
            Self::SampleAudio(v) => v.measured(layout),
            Self::Title(v) => v.measured(layout),
            Self::Model(v) => v.measured(layout),
            Self::Media
            | Self::Freeze(_)
            | Self::Adjustment
            | Self::Solid(_)
            | Self::Composite(_)
            | Self::Shape(_)
            | Self::Particles(_) => Ok(0),
        }
    }
}
impl Heap for LutAssetSource {
    fn measured(&self, layout: Allocation) -> Result<u64, Error> {
        match self {
            Self::Imported { source_path } => source_path.measured(layout),
            Self::Builtin { name } => name.measured(layout),
        }
    }
}
impl Preserve for ParamValue {
    fn copied(&self, layout: Allocation) -> Self {
        match self {
            Self::Text(v) => Self::Text(v.copied(layout)),
            Self::Integer(v) => Self::Integer(*v),
            Self::Boolean(v) => Self::Boolean(*v),
        }
    }
}
impl Preserve for ClipContent {
    fn copied(&self, layout: Allocation) -> Self {
        match self {
            Self::Media => Self::Media,
            Self::SampleAudio(v) => Self::SampleAudio(v.copied(layout)),
            Self::Adjustment => Self::Adjustment,
            Self::Title(v) => Self::Title(v.copied(layout)),
            Self::Freeze(v) => Self::Freeze(v.copied(layout)),
            Self::Solid(v) => Self::Solid(v.copied(layout)),
            Self::Composite(v) => Self::Composite(v.copied(layout)),
            Self::Shape(v) => Self::Shape(v.copied(layout)),
            Self::Model(v) => Self::Model(v.copied(layout)),
            Self::Particles(v) => Self::Particles(v.copied(layout)),
        }
    }
}
impl Preserve for LutAssetSource {
    fn copied(&self, layout: Allocation) -> Self {
        match self {
            Self::Imported { source_path } => Self::Imported {
                source_path: source_path.copied(layout),
            },
            Self::Builtin { name } => Self::Builtin {
                name: name.copied(layout),
            },
        }
    }
}
impl Heap for Operation {
    #[allow(
        clippy::too_many_lines,
        reason = "every operation declares all owned fields in one exhaustive table"
    )]
    fn measured(&self, layout: Allocation) -> Result<u64, Error> {
        match self {
            Self::AddSampleAudio {
                track,
                asset,
                at,
                source,
                decoded_frames,
            } => sum([
                track.measured(layout),
                asset.measured(layout),
                at.measured(layout),
                source.measured(layout),
                decoded_frames.measured(layout),
            ]),
            Self::EditSampleAudio { clip: _, edit } => match edit {
                AudioEdit::Shape { gain, .. } => gain.measured(layout),
                AudioEdit::SpectralRepair { repair } => repair.measured(layout),
                AudioEdit::Convert { .. }
                | AudioEdit::ReplaceTake { .. }
                | AudioEdit::Split { .. }
                | AudioEdit::Join { .. }
                | AudioEdit::Slip { .. }
                | AudioEdit::Trim { .. }
                | AudioEdit::Move { .. } => Ok(0),
            },
            Self::SetMotionTrack { name, track } => {
                sum([name.measured(layout), track.measured(layout)])
            }
            Self::AddAsset { asset } => sum([asset.measured(layout)]),
            Self::RelinkAsset {
                asset,
                candidate,
                allow_unverified_source,
            } => sum([
                asset.measured(layout),
                candidate.measured(layout),
                allow_unverified_source.measured(layout),
            ]),
            Self::SetAssetColorDescription {
                asset,
                color_description,
            } => sum([asset.measured(layout), color_description.measured(layout)]),
            Self::SetColorContext { color_context } => sum([color_context.measured(layout)]),
            Self::UpsertBin { bin } => sum([bin.measured(layout)]),
            Self::RemoveBin { bin } => sum([bin.measured(layout)]),
            Self::SetAssetBin { asset, bin } => sum([asset.measured(layout), bin.measured(layout)]),
            Self::UpsertStringOut { string_out } => sum([string_out.measured(layout)]),
            Self::RemoveStringOut { string_out } => sum([string_out.measured(layout)]),
            Self::UpsertSyncGroup { sync_group } => sum([sync_group.measured(layout)]),
            Self::RemoveSyncGroup { sync_group } => sum([sync_group.measured(layout)]),
            Self::UpsertAudioBus { bus } => sum([bus.measured(layout)]),
            Self::RemoveAudioBus { bus } => sum([bus.measured(layout)]),
            Self::SetAudioMaster { master } => sum([master.measured(layout)]),
            Self::SetPanLaw { law } => sum([law.measured(layout)]),
            Self::AddTrack { track } => sum([track.measured(layout)]),
            Self::SwapTracks { track, other } => {
                sum([track.measured(layout), other.measured(layout)])
            }
            Self::RemoveTrack { track } => sum([track.measured(layout)]),
            Self::SetTrackSyncLock { track, locked } => {
                sum([track.measured(layout), locked.measured(layout)])
            }
            Self::SetTrackMix {
                track,
                gain_tenth_db,
                pan_percent,
                mute,
                solo,
            } => sum([
                track.measured(layout),
                gain_tenth_db.measured(layout),
                pan_percent.measured(layout),
                mute.measured(layout),
                solo.measured(layout),
            ]),
            Self::SetTrackAutomation {
                track,
                parameter,
                curve,
            } => sum([
                track.measured(layout),
                parameter.measured(layout),
                curve.measured(layout),
            ]),
            Self::AddClip {
                track,
                asset,
                at,
                source,
            } => sum([
                track.measured(layout),
                asset.measured(layout),
                at.measured(layout),
                source.measured(layout),
            ]),
            Self::AddTitle {
                track,
                at,
                duration,
                title,
            } => sum([
                track.measured(layout),
                at.measured(layout),
                duration.measured(layout),
                title.measured(layout),
            ]),
            Self::SplitClip { clip, at } => sum([clip.measured(layout), at.measured(layout)]),
            Self::TrimClip { clip, new_source } => {
                sum([clip.measured(layout), new_source.measured(layout)])
            }
            Self::OverwriteMove { moves } => moves.measured(layout),
            Self::MoveClip { clip, to_track, to } => sum([
                clip.measured(layout),
                to_track.measured(layout),
                to.measured(layout),
            ]),
            Self::ThreePointEdit {
                track,
                asset,
                source_in,
                source_out,
                timeline_in,
                timeline_out,
                mode,
            } => sum([
                track.measured(layout),
                asset.measured(layout),
                source_in.measured(layout),
                source_out.measured(layout),
                timeline_in.measured(layout),
                timeline_out.measured(layout),
                mode.measured(layout),
            ]),
            Self::PatchedThreePointEdit {
                asset,
                source_in,
                source_out,
                timeline_in,
                timeline_out,
                mode,
                video_track,
                audio_track,
            } => sum([
                asset.measured(layout),
                source_in.measured(layout),
                source_out.measured(layout),
                timeline_in.measured(layout),
                timeline_out.measured(layout),
                mode.measured(layout),
                video_track.measured(layout),
                audio_track.measured(layout),
            ]),
            Self::SlipClip {
                clip,
                new_source_in,
            } => sum([clip.measured(layout), new_source_in.measured(layout)]),
            Self::RollEdit {
                left_clip,
                right_clip,
                to,
            } => sum([
                left_clip.measured(layout),
                right_clip.measured(layout),
                to.measured(layout),
            ]),
            Self::SlideClip { clip, to } => sum([clip.measured(layout), to.measured(layout)]),
            Self::ReplaceClip {
                clip,
                asset,
                source,
            }
            | Self::FitToFill {
                clip,
                asset,
                source,
            } => sum([
                clip.measured(layout),
                asset.measured(layout),
                source.measured(layout),
            ]),
            Self::DeleteClip { clip }
            | Self::RippleDeleteClip { clip }
            | Self::RemoveTransition { clip } => sum([clip.measured(layout)]),
            Self::RippleInsertGap {
                track,
                at,
                duration,
            } => sum([
                track.measured(layout),
                at.measured(layout),
                duration.measured(layout),
            ]),
            Self::LinkClips { clips } | Self::UnlinkClips { clips } => {
                sum([clips.measured(layout)])
            }
            Self::AddMarker { marker } => sum([marker.measured(layout)]),
            Self::RemoveMarker { marker } => sum([marker.measured(layout)]),
            Self::MoveMarker { marker, to } => sum([marker.measured(layout), to.measured(layout)]),
            Self::AddEffect { clip, effect } => {
                sum([clip.measured(layout), effect.measured(layout)])
            }
            Self::InsertEffect {
                clip,
                index,
                effect,
            } => sum([
                clip.measured(layout),
                index.measured(layout),
                effect.measured(layout),
            ]),
            Self::RemoveEffect { clip, effect } => {
                sum([clip.measured(layout), effect.measured(layout)])
            }
            Self::SetEffectParam {
                clip,
                effect,
                name,
                value,
            } => sum([
                clip.measured(layout),
                effect.measured(layout),
                name.measured(layout),
                value.measured(layout),
            ]),
            Self::SetEffectKeyframes {
                clip,
                effect,
                name,
                curve,
            } => sum([
                clip.measured(layout),
                effect.measured(layout),
                name.measured(layout),
                curve.measured(layout),
            ]),
            Self::ClearEffectKeyframes { clip, effect, name } => sum([
                clip.measured(layout),
                effect.measured(layout),
                name.measured(layout),
            ]),
            Self::UpsertEffectKeyframe {
                clip,
                effect,
                name,
                key,
            } => sum([
                clip.measured(layout),
                effect.measured(layout),
                name.measured(layout),
                key.measured(layout),
            ]),
            Self::RemoveEffectKeyframe {
                clip,
                effect,
                name,
                at,
            } => sum([
                clip.measured(layout),
                effect.measured(layout),
                name.measured(layout),
                at.measured(layout),
            ]),
            Self::SetEffectEnabled {
                clip,
                effect,
                enabled,
            } => sum([
                clip.measured(layout),
                effect.measured(layout),
                enabled.measured(layout),
            ]),
            Self::SetClipEnabled { clip, enabled } => {
                sum([clip.measured(layout), enabled.measured(layout)])
            }
            Self::SetClipEnabledCurve { clip, curve }
            | Self::SetTitleRevealCurve { clip, curve }
            | Self::SetClipGainEnvelope { clip, curve } => {
                sum([clip.measured(layout), curve.measured(layout)])
            }
            Self::SetTitleAnimation { clip, animation } => sum([
                clip.measured(layout),
                match animation {
                    crate::TitleAnimation::Entrance(_) | crate::TitleAnimation::Exit(_) => Ok(0),
                    crate::TitleAnimation::LetterSpacing(curve) => curve.measured(layout),
                },
            ]),
            Self::CopyClipAttributes {
                from_clip,
                to_clip,
                names,
                include_keyframes,
            } => sum([
                from_clip.measured(layout),
                to_clip.measured(layout),
                names.measured(layout),
                include_keyframes.measured(layout),
            ]),
            Self::ConvertLegacyLook {
                clip,
                effect,
                lut_asset,
                mix_basis_points,
            } => sum([
                clip.measured(layout),
                effect.measured(layout),
                lut_asset.measured(layout),
                mix_basis_points.measured(layout),
            ]),
            Self::AddLutAsset { asset } => sum([asset.measured(layout)]),
            Self::RemoveLutAsset { lut_asset } => sum([lut_asset.measured(layout)]),
            Self::SetTitleParam { clip, name, value } => sum([
                clip.measured(layout),
                name.measured(layout),
                value.measured(layout),
            ]),
            Self::SetClipAudio {
                clip,
                gain_tenth_db,
                fade_in_frames,
                fade_out_frames,
            } => sum([
                clip.measured(layout),
                gain_tenth_db.measured(layout),
                fade_in_frames.measured(layout),
                fade_out_frames.measured(layout),
            ]),
            Self::AddTransition { clip, transition } => {
                sum([clip.measured(layout), transition.measured(layout)])
            }
            Self::SetMarkerParam {
                marker,
                name,
                value,
            } => sum([
                marker.measured(layout),
                name.measured(layout),
                value.measured(layout),
            ]),
            Self::AddFreezeFrame {
                track,
                at,
                duration,
                asset,
                source_frame,
            } => sum([
                track.measured(layout),
                at.measured(layout),
                duration.measured(layout),
                asset.measured(layout),
                source_frame.measured(layout),
            ]),
            Self::SetClipSpeed {
                clip,
                speed_percent,
            } => sum([clip.measured(layout), speed_percent.measured(layout)]),
            Self::SetClipBlendMode { clip, blend_mode } => {
                sum([clip.measured(layout), blend_mode.measured(layout)])
            }
            Self::AddAdjustmentClip {
                track,
                timeline_start,
                duration,
                effects,
            } => sum([
                track.measured(layout),
                timeline_start.measured(layout),
                duration.measured(layout),
                effects.measured(layout),
            ]),
            Self::AddSolidClip {
                track,
                timeline_start,
                duration,
                color,
            } => sum([
                track.measured(layout),
                timeline_start.measured(layout),
                duration.measured(layout),
                color.measured(layout),
            ]),
            Self::SetClipTrackMatte { clip, matte } => {
                sum([clip.measured(layout), matte.measured(layout)])
            }
            Self::SetModelScreen { clip, screen } => {
                sum([clip.measured(layout), screen.measured(layout)])
            }
            Self::SetModelCamera { clip, camera } => {
                sum([clip.measured(layout), camera.measured(layout)])
            }
            Self::SetClipParent {
                clip,
                parent,
                keep_at,
                // Held in place.
                offset: _,
            } => sum([
                clip.measured(layout),
                parent.measured(layout),
                keep_at.measured(layout),
            ]),
            Self::SetSolidColor { clip, color } => {
                sum([clip.measured(layout), color.measured(layout)])
            }
            Self::AddComposite { composite, name } | Self::RenameComposite { composite, name } => {
                sum([composite.measured(layout), name.measured(layout)])
            }
            Self::SetTemplateFields { composite, fields } => {
                sum([composite.measured(layout), fields.measured(layout)])
            }
            Self::RemoveComposite { composite } => sum([composite.measured(layout)]),
            Self::AddCompositeClip {
                track,
                composite,
                at,
                source,
            } => sum([
                track.measured(layout),
                composite.measured(layout),
                at.measured(layout),
                source.measured(layout),
            ]),
            Self::MakeComposite {
                composite,
                name,
                clips,
            } => sum([
                composite.measured(layout),
                name.measured(layout),
                clips.measured(layout),
            ]),
            Self::BreakComposite { clips } => sum([clips.measured(layout)]),
            Self::InComposite {
                composite,
                operation,
            } => sum([composite.measured(layout), operation.measured(layout)]),
            Self::PasteClips {
                mode: _,
                clips,
                remove,
            } => sum([clips.measured(layout), remove.measured(layout)]),
            Self::AddShapeClip {
                track,
                timeline_start,
                duration,
                shape,
                effects,
            } => sum([
                track.measured(layout),
                timeline_start.measured(layout),
                duration.measured(layout),
                shape.measured(layout),
                effects.measured(layout),
            ]),
            Self::SetBlenderScene {
                scene,
                previous_sha256,
            } => sum([scene.measured(layout), previous_sha256.measured(layout)]),
            Self::AddModelAsset { asset } | Self::UpdateModelAsset { asset } => {
                asset.measured(layout)
            }
            Self::RemoveModelAsset { model_asset } => model_asset.measured(layout),
            Self::AddModelClip {
                track,
                timeline_start,
                duration,
                model_asset,
                effects,
            } => sum([
                track.measured(layout),
                timeline_start.measured(layout),
                duration.measured(layout),
                model_asset.measured(layout),
                effects.measured(layout),
            ]),
            Self::AddParticleClip {
                track,
                timeline_start,
                duration,
                preset,
                effects,
            } => sum([
                track.measured(layout),
                timeline_start.measured(layout),
                duration.measured(layout),
                preset.measured(layout),
                effects.measured(layout),
            ]),
            Self::SetShapeKind { clip, shape } => {
                sum([clip.measured(layout), shape.measured(layout)])
            }
            Self::SetProjectFormat {
                resolution: _,
                fps,
                keep_shapes: _,
            } => fps.measured(layout),
            Self::SetClipTimeRemap { clip, remap } => {
                sum([clip.measured(layout), remap.measured(layout)])
            }
            Self::TrimRemappedClip { clip, start, end } => sum([
                clip.measured(layout),
                start.measured(layout),
                end.measured(layout),
            ]),
        }
    }
}
pub(crate) fn document_bytes(document: &Document) -> Result<u64, Error> {
    sum([
        Ok(size_of::<Document>() as u64 + 16),
        document.measured(Allocation::Actual),
    ])
}

/// Atomic candidate copy. Preserve capacities so in-place validated replay has
/// the same allocation bounds as admission, without a normalization copy.
pub(super) fn copy_document(document: &Document) -> Document {
    super::metrics::document_copy();
    document.copied(Allocation::Actual)
}

pub(super) fn replay_document_bytes(document: &Document) -> Result<u64, Error> {
    sum([
        Ok(size_of::<Document>() as u64 + 16),
        document.measured(Allocation::ReplaySafe),
    ])
}

/// Installation selects a power-of-two baseline shape. The live bound admits
/// both original capacities and this replay shape, so a save cannot lose room
/// when decoded Vec capacities differ. No normalisation runs on a warm edit.
pub(super) fn compact_baseline(document: &Document, limit: u64) -> Result<Document, Error> {
    super::metrics::exact(0);
    let bytes = document
        .measured(Allocation::Canonical)?
        .checked_add(size_of::<Document>() as u64 + 16)
        .ok_or(Error::Capacity)?;
    if bytes > limit {
        return Err(Error::DocumentCapacity);
    }
    super::metrics::document_copy();
    // This copy becomes the installed baseline, not a discarded estimator.
    Ok(document.copied(Allocation::Canonical))
}

/// Construction preserves all supplied spare capacity and pads undersized
/// buffers to the replay shape. This document becomes the retained baseline.
pub(super) fn padded_baseline(document: &Document) -> Document {
    super::metrics::document_copy();
    document.copied(Allocation::ReplaySafe)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay_budget::{ReplayBudget, operation_owned_bytes};
    use crate::undo::{RoleBounds, batch_charge, operation_charge, payload_memory_bound};
    use crate::{FrameSampling, KeyframeInterpolation, OperationIdentityEffect};

    fn remap(capacity: usize) -> TimeRemap {
        let mut remainders = Vec::with_capacity(capacity);
        remainders.extend(0..5);
        TimeRemap {
            curve: AutomationCurve {
                keyframes: (0..5)
                    .map(|at| Keyframe {
                        at: TimeCode(at),
                        value: at * 1_000,
                        interpolation: KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    })
                    .collect(),
                motion: None,
            },
            fractions: Some(Box::new(TimeRemapFractions {
                divisor: 7,
                remainders,
            })),
            duration: TimeCode(5),
            sampling: FrameSampling::Nearest,
        }
    }

    #[test]
    fn fraction_storage_follows_the_selected_copy_layout() {
        for capacity in [5, 13] {
            let original = remap(capacity);
            for (layout, slots) in [
                (Allocation::Actual, capacity),
                (Allocation::Canonical, 8),
                (Allocation::ReplaySafe, capacity.max(8)),
            ] {
                let mut copy = original.copied(layout);
                assert_eq!(copy, original);
                let bytes = original.measured(layout).unwrap();
                assert_eq!(copy.heap().unwrap(), bytes);
                let fractions = copy.fractions.take().unwrap();
                assert_eq!(fractions.remainders.capacity(), slots);
                assert_eq!(
                    bytes - copy.heap().unwrap(),
                    (size_of::<TimeRemapFractions>() + 16 + slots * size_of::<u64>() + 16) as u64
                );
            }
        }
    }

    #[test]
    fn remap_commands_cover_both_spare_capacity_and_json_growth() {
        for capacity in [5, 13] {
            let edit = || Operation::SetClipTimeRemap {
                clip: ClipId(1),
                remap: remap(capacity),
            };
            for operation in [edit(), edit().inside(CompositeId(1))] {
                let wire = serde_json::to_vec(&operation).unwrap();
                let decoded: Operation = serde_json::from_slice(&wire).unwrap();
                let expected = operation.measured(Allocation::ReplaySafe).unwrap();
                assert_eq!(operation_owned_bytes(&operation).unwrap(), expected);
                assert!(expected >= decoded.heap().unwrap());
                let charge = operation_charge(&[operation]).unwrap();
                assert_eq!(charge.encoded, wire.len() as u64);
                assert_eq!(charge.decoded, size_of::<Operation>() as u64 + expected);
            }
        }
    }

    #[test]
    fn two_full_fractional_curves_fit_the_recorded_batch_limits() {
        use crate::{TIME_REMAP_FRAMES_MAX, TIME_REMAP_KEYS_MAX, TIME_REMAP_POSITION_MAX};

        let mut curve = remap(5);
        curve.duration = TimeCode(TIME_REMAP_FRAMES_MAX);
        let key = curve.curve.keyframes[0];
        curve.curve.keyframes = (0..i64::try_from(TIME_REMAP_KEYS_MAX).unwrap())
            .map(|i| Keyframe {
                at: TimeCode(i - TIME_REMAP_FRAMES_MAX),
                value: TIME_REMAP_POSITION_MAX - i - 1,
                ..key
            })
            .collect();
        curve.fractions = Some(Box::new(TimeRemapFractions {
            divisor: u64::MAX,
            remainders: vec![u64::MAX - 1; TIME_REMAP_KEYS_MAX],
        }));
        curve.check().unwrap();
        let pair = [ClipId(1), ClipId(2)].map(|clip| Operation::SetClipTimeRemap {
            clip,
            remap: curve.clone(),
        });
        let charge = batch_charge(&pair).unwrap();
        let bounds = RoleBounds::ORDINARY;
        assert!(charge.encoded <= bounds.operation_bytes);
        let recorder =
            operation_charge(&pair).unwrap().decoded + std::mem::size_of_val(&pair) as u64;
        assert!(charge.decoded + recorder <= bounds.decoded_history_bytes);
        let wire = serde_json::to_vec(&pair).unwrap();
        let forecast = payload_memory_bound(&wire).unwrap() + wire.len() as u64;
        assert!(forecast <= crate::undo::DECODED_PAYLOAD_BYTES);
    }

    #[test]
    fn split_observations_charge_each_fraction_table_once() {
        let clip = |capacity| {
            let mut clip = Clip::showing(
                ClipId(1),
                ClipContent::Media,
                TimeCode::ZERO..TimeCode(5),
                TimeCode::ZERO,
            );
            clip.time_remap = Some(Box::new(remap(capacity)));
            clip
        };
        let mut identity = OperationIdentityEffect {
            split_parent: Some(clip(13)),
            split_results: vec![clip(5), clip(5)],
            compound_splits: vec![(ClipId(1), clip(11))],
            ..OperationIdentityEffect::default()
        };
        let charge = |identity: &OperationIdentityEffect| {
            let mut budget = ReplayBudget::workspace(u64::MAX).unwrap();
            budget.retain_identity(identity).unwrap();
            budget.identity_charge()
        };
        let before = charge(&identity);
        let limit = before + before.div_ceil(10);
        ReplayBudget::workspace(limit)
            .unwrap()
            .retain_identity(&identity)
            .unwrap();
        assert_eq!(
            ReplayBudget::workspace(limit - 1)
                .unwrap()
                .retain_identity(&identity),
            Err(Error::Capacity)
        );
        for clip in identity
            .split_parent
            .iter_mut()
            .chain(&mut identity.split_results)
            .chain(identity.compound_splits.iter_mut().map(|(_, piece)| piece))
        {
            clip.time_remap.as_mut().unwrap().fractions = None;
        }
        let tables =
            4 * (size_of::<TimeRemapFractions>() + 32) + (13 + 8 + 8 + 11) * size_of::<u64>();
        assert_eq!(before - charge(&identity), tables as u64);
    }
}

#[test]
fn transition_storage_is_charged_only_on_the_clip_that_uses_it() {
    let mut clip = Clip::showing(
        ClipId(1),
        ClipContent::Title(Title::default()),
        TimeCode::ZERO..TimeCode(30),
        TimeCode::ZERO,
    );
    let transition = Transition {
        name: "crossfade".into(),
        duration: TimeCode(4),
    };
    let add = Operation::AddTransition {
        clip: clip.id,
        transition: transition.clone(),
    };
    let plain = clip.clone();
    clip.transition_in = Some(transition);
    for layout in [
        Allocation::Actual,
        Allocation::Canonical,
        Allocation::ReplaySafe,
    ] {
        let name = "crossfade".len() as u64 + 16;
        assert_eq!(add.measured(layout).unwrap(), name);
        assert_eq!(
            clip.measured(layout).unwrap() - plain.measured(layout).unwrap(),
            name
        );
    }
}
