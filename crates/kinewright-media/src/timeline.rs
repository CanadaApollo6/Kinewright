use std::ops::Range;

use kinewright_core::{
    AssetId, BlendMode, COMPOSITE_DEPTH_MAX, Clip, ClipContent, ClipId, CompositeId, Document,
    Effect, FrameRounding, MediaError, Parents, ParticlePreset, Rational, ShapeKind, SolidColor,
    SourceMoment, TimeCode, Timeline, Title, Track, TrackId, TrackKind, TransitionAxis,
    TransitionShading, clip_time_map, map_frames_with_rounding, transition_descriptor,
};

use crate::carrier::Carrier;
use crate::clock::frame_to_samples;
use crate::timeline_matte::shaped_layers;
pub use crate::timeline_matte::{TimelineMatte, TimelineMattedLayer};

/// The source frame selected by a project-frame position on the first video track.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimelineSource {
    pub track: TrackId,
    pub clip: ClipId,
    pub asset: AssetId,
    pub source_at: TimeCode,
    /// MO4: how much of the source frame after `source_at` to mix in, in
    /// thousandths. Zero unless the clip blends frames.
    pub next: u16,
    pub source_end: TimeCode,
    pub timeline_end: TimeCode,
}

/// One active video layer at a project frame. Layers are returned in document
/// track order, which is the project's bottom-to-top z-order.
#[derive(Debug, Clone, PartialEq)]
pub struct TimelineVideoLayer {
    pub source: TimelineSource,
    pub effects: Vec<Effect>,
    pub transition: TransitionRenderParams,
    /// MO2 R1: how the layer blends onto the composite below it.
    pub blend_mode: BlendMode,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TimelineTitleLayer {
    pub track: TrackId,
    pub clip: ClipId,
    pub title: Title,
    pub effects: Vec<Effect>,
    pub transition: TransitionRenderParams,
    pub blend_mode: BlendMode,
}

/// MO2 R3: a solid-colour clip. Generated content, like a title: the fill
/// enters working space through the shared display-frame conversion.
#[derive(Debug, Clone, PartialEq)]
pub struct TimelineSolidLayer {
    pub track: TrackId,
    pub clip: ClipId,
    pub color: SolidColor,
    pub effects: Vec<Effect>,
    pub transition: TransitionRenderParams,
    pub blend_mode: BlendMode,
}

/// A shape clip, drawn by the compositor itself. How it looks is the `shape`
/// effect among its effects.
#[derive(Debug, Clone, PartialEq)]
pub struct TimelineShapeLayer {
    pub track: TrackId,
    pub clip: ClipId,
    pub kind: ShapeKind,
    pub effects: Vec<Effect>,
    pub transition: TransitionRenderParams,
    pub blend_mode: BlendMode,
}

/// A particle field sampled on the clock of its containing timeline.
#[derive(Debug, Clone, PartialEq)]
pub struct TimelineParticleLayer {
    pub track: TrackId,
    pub clip: ClipId,
    pub preset: ParticlePreset,
    /// Frame in the original emission sequence, including any trimmed head.
    pub at: TimeCode,
    pub fps: Rational,
    pub effects: Vec<Effect>,
    pub transition: TransitionRenderParams,
    pub blend_mode: BlendMode,
}

/// An imported model at an absolute frame in its animation.
#[derive(Debug, Clone, PartialEq)]
pub struct TimelineModelLayer {
    pub track: TrackId,
    pub clip: ClipId,
    pub model_asset: kinewright_core::ModelAssetId,
    pub camera: Option<kinewright_core::ModelCamera>,
    pub(crate) shutter: Option<std::sync::Arc<crate::model::exposure::Shutter>>,
    pub screen: Option<Box<TimelineModelScreen>>,
    pub at: TimeCode,
    pub fps: Rational,
    pub effects: Vec<Effect>,
    pub transition: TransitionRenderParams,
    pub blend_mode: BlendMode,
}

/// A silent shot sampled on the source clock of the model that shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct TimelineModelScreen {
    pub part: String,
    pub shot: CompositeId,
    pub at: TimeCode,
    pub resolution: (u32, u32),
    pub layers: Vec<TimelineVisualLayer>,
}

impl TimelineModelScreen {
    fn resolve(
        timeline: Timeline<'_>,
        screen: &kinewright_core::ModelScreen,
        source: TimeCode,
        depth: usize,
    ) -> Result<Box<Self>, MediaError> {
        let id = screen.shot;
        if depth >= COMPOSITE_DEPTH_MAX {
            return Err(MediaError::Backend(format!(
                "model screen shot {id} exceeds the nesting limit"
            )));
        }
        let shot = timeline
            .project
            .composite_timeline(id)
            .ok_or_else(|| MediaError::Backend(format!("model screen shows missing shot {id}")))?;
        let at = map_frames_with_rounding(source, timeline.fps, shot.fps, FrameRounding::Floor)
            .map_err(|error| MediaError::Backend(error.to_string()))?;
        let layers = if at < shot.duration {
            visual_layers_on(shot, at, depth + 1, &[])?
        } else {
            Vec::new()
        };
        Ok(Box::new(Self {
            part: screen.part.clone(),
            shot: id,
            at,
            resolution: shot.resolution,
            layers,
        }))
    }
}

/// MO2 R18: an adjustment instruction. It has no pixels of its own: the
/// compositor grades the composite of the layers below it (R17).
#[derive(Debug, Clone, PartialEq)]
pub struct TimelineAdjustmentLayer {
    pub track: TrackId,
    pub clip: ClipId,
    pub effects: Vec<Effect>,
    pub transition: TransitionRenderParams,
    pub blend_mode: BlendMode,
}

/// MO3: a clip showing a composite shot. Its picture is the shot's own layers,
/// drawn together at the shot's raster and then treated like a decoded frame.
#[derive(Debug, Clone, PartialEq)]
pub struct TimelineCompositeLayer {
    pub track: TrackId,
    pub clip: ClipId,
    pub composite: CompositeId,
    /// The shot's own frame being shown.
    pub at: TimeCode,
    /// The shot's authored raster.
    pub resolution: (u32, u32),
    /// The shot's visual layers at `at`, bottom to top.
    pub layers: Vec<TimelineVisualLayer>,
    pub effects: Vec<Effect>,
    pub transition: TransitionRenderParams,
    pub blend_mode: BlendMode,
}

/// Per-layer transition shading evaluated for one project frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransitionRenderParams {
    pub alpha: f32,
    pub fade_mix: f32,
    pub fade_white: f32,
    /// MO2 R21: the entering layer's displacement in screen fractions,
    /// positive right/down (Push, Slide).
    pub offset: [f32; 2],
    /// MO2 R21: output-space coverage while a geometric transition is active.
    pub coverage: Option<TransitionCoverage>,
    /// MO2 R13: the Push backdrop displacement `q` in screen fractions;
    /// `Some` only while a Push is active.
    pub backdrop: Option<[f32; 2]>,
    /// What the layer's parents do after its own transform, before `offset`.
    pub carrier: Option<Carrier>,
}

/// MO2 R21: the revealed region, tested at output pixel centres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransitionCoverage {
    pub axis: TransitionAxis,
    /// Keep `coordinate < edge` (entering from the left/top); otherwise keep
    /// `coordinate >= edge`.
    pub below_edge: bool,
    pub edge: f32,
}

impl Default for TransitionRenderParams {
    fn default() -> Self {
        Self {
            alpha: 1.0,
            fade_mix: 0.0,
            fade_white: 0.0,
            offset: [0.0; 2],
            coverage: None,
            backdrop: None,
            carrier: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TimelineVisualLayer {
    Video(TimelineVideoLayer),
    Title(TimelineTitleLayer),
    Solid(TimelineSolidLayer),
    Adjustment(TimelineAdjustmentLayer),
    Composite(TimelineCompositeLayer),
    /// MO5: any of the others, shaped by another track.
    Matted(TimelineMattedLayer),
    Shape(TimelineShapeLayer),
    Particles(TimelineParticleLayer),
    Model(TimelineModelLayer),
}

impl TimelineVisualLayer {
    /// MO2 R32: the clip this layer was resolved from, whatever its kind.
    #[must_use]
    pub const fn clip(&self) -> ClipId {
        match self {
            Self::Video(layer) => layer.source.clip,
            Self::Title(layer) => layer.clip,
            Self::Solid(layer) => layer.clip,
            Self::Adjustment(layer) => layer.clip,
            Self::Composite(layer) => layer.clip,
            Self::Matted(layer) => layer.layer.clip(),
            Self::Shape(layer) => layer.clip,
            Self::Particles(layer) => layer.clip,
            Self::Model(layer) => layer.clip,
        }
    }

    /// The keyframe-evaluated, enabled effects of this layer.
    #[must_use]
    pub fn effects(&self) -> &[Effect] {
        match self {
            Self::Video(layer) => &layer.effects,
            Self::Title(layer) => &layer.effects,
            Self::Solid(layer) => &layer.effects,
            Self::Adjustment(layer) => &layer.effects,
            Self::Composite(layer) => &layer.effects,
            Self::Matted(layer) => layer.layer.effects(),
            Self::Shape(layer) => &layer.effects,
            Self::Particles(layer) => &layer.effects,
            Self::Model(layer) => &layer.effects,
        }
    }
}

/// One audio-bearing portion of a timeline clip within a requested project range.
///
/// The project and source ranges are half-open. Source frames cover the
/// requested sound and can overlap at a cut between source frames.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelineAudioSegment {
    /// Authoritative 48 kHz clocks for sample edits and pieces of a continuous recording.
    pub exact_samples: Option<kinewright_core::AudioSampleSpan>,
    pub track: TrackId,
    pub clip: ClipId,
    pub asset: AssetId,
    pub project: Range<TimeCode>,
    pub source: Range<TimeCode>,
}

/// Map a project frame to its active clip and source frame.
///
/// Clip intervals are half-open. A position in a gap, before the first clip, or
/// at/after the document duration maps to `None`.
///
/// # Errors
///
/// Returns a media error when exact source/project frame mapping fails.
pub fn timeline_source_at(
    document: &Document,
    project_at: TimeCode,
) -> Result<Option<TimelineSource>, MediaError> {
    if project_at < TimeCode::ZERO {
        return Ok(None);
    }
    let Some(track) = document
        .tracks
        .iter()
        .find(|track| track.kind == TrackKind::Video)
    else {
        return Ok(None);
    };

    source_on_track(document, track, project_at)
}

/// Resolve the active **media-backed** clip on every video track at a
/// project frame, bottom-to-top.
///
/// Every non-Media clip variant — titles, freeze frames, the MO2 solids and
/// adjustment clips, and composite shots — is omitted by contract (MO2
/// review-1 S2): an empty result does not mean an empty picture. The rendered stack is
/// [`visual_layers_at`]; use it for anything that composites.
///
/// Track mattes are not applied here either: a track in use as a matte is
/// listed like any other, and so is a clip whose matte is empty.
///
/// # Errors
///
/// Returns a media error when exact source/project frame mapping fails.
pub fn video_layers_at(
    document: &Document,
    project_at: TimeCode,
) -> Result<Vec<TimelineVideoLayer>, MediaError> {
    if project_at < TimeCode::ZERO {
        return Ok(Vec::new());
    }
    let mut shown = Vec::new();
    for track in document
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Video)
    {
        if let Some(source) = source_on_track(document, track, project_at)? {
            let clip = track
                .clips
                .iter()
                .find(|clip| clip.id == source.clip)
                .ok_or_else(|| {
                    MediaError::Backend("active timeline clip disappeared".to_owned())
                })?;
            shown.push((source, clip));
        }
    }
    let parents = Parents::of(document.timeline(), shown.iter().map(|(_, clip)| *clip));
    Ok((shown.into_iter())
        .map(|(source, clip)| TimelineVideoLayer {
            source,
            effects: evaluated_effects(clip, project_at),
            transition: placed_render_params(&parents, clip, project_at),
            blend_mode: clip.blend_mode,
        })
        .collect())
}

/// Resolve every active visual layer at a project frame in bottom-to-top track
/// order, a composite shot's own layers included. A track that shapes a clip at
/// that frame is not a layer of its own; it is part of the clip's.
///
/// # Errors
///
/// Returns a media error when exact source/project frame mapping fails.
pub fn visual_layers_at(
    document: &Document,
    project_at: TimeCode,
) -> Result<Vec<TimelineVisualLayer>, MediaError> {
    visual_layers_on(document.timeline(), project_at, 0, &[])
}

/// Resolve spatial placement along one review path even where an empty
/// matte hides it. Only the visible frame can supply the probe's pixels.
pub(crate) fn placement_layers_at(
    document: &Document,
    project_at: TimeCode,
    path: &[ClipId],
) -> Result<Vec<TimelineVisualLayer>, MediaError> {
    visual_layers_on(document.timeline(), project_at, 0, path)
}

fn visual_layers_on(
    timeline: Timeline<'_>,
    project_at: TimeCode,
    depth: usize,
    placement: &[ClipId],
) -> Result<Vec<TimelineVisualLayer>, MediaError> {
    if project_at < TimeCode::ZERO {
        return Ok(Vec::new());
    }
    let mut active: Vec<(TrackId, &Clip)> = Vec::new();
    for track in timeline
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Video)
    {
        if let Some(clip) = active_clip_on_track(timeline, track, project_at)? {
            active.push((track.id, clip));
        }
    }
    let parents = Parents::of(timeline, active.iter().map(|(_, clip)| *clip));
    shaped_layers(&active, placement.first().copied(), |track, clip| {
        let inside = placement.strip_prefix(&[clip.id]).unwrap_or_default();
        clip_layer(&parents, track, clip, project_at, depth, inside)
    })
}

/// What one clip shows at a frame, before any matte.
#[allow(clippy::too_many_lines, reason = "one arm for each kind of clip")]
fn clip_layer(
    parents: &Parents<'_>,
    track: TrackId,
    clip: &Clip,
    project_at: TimeCode,
    depth: usize,
    placement: &[ClipId],
) -> Result<TimelineVisualLayer, MediaError> {
    let timeline = parents.timeline();
    let effects = evaluated_effects(clip, project_at);
    let transition = placed_render_params(parents, clip, project_at);
    let blend_mode = clip.blend_mode;
    Ok(match &clip.content {
        ClipContent::SampleAudio(_) => {
            return Err(MediaError::Backend("an audio clip has no picture".into()));
        }
        ClipContent::Media => {
            let source = media_source_for_clip(timeline, track, clip, project_at)?;
            TimelineVisualLayer::Video(TimelineVideoLayer {
                source,
                effects,
                transition,
                blend_mode,
            })
        }
        ClipContent::Title(title) => {
            let duration = timeline
                .clip_duration(clip)
                .map_err(|error| MediaError::Backend(error.to_string()))?;
            let at = TimeCode(project_at.0.saturating_sub(clip.timeline_start.0));
            let title = title.evaluated_at(at, duration);
            let mut transition = transition;
            transition.alpha *= title_alpha(timeline, clip, &title, project_at)?;
            TimelineVisualLayer::Title(TimelineTitleLayer {
                track,
                clip: clip.id,
                title,
                effects,
                transition,
                blend_mode,
            })
        }
        ClipContent::Freeze(freeze) => {
            let duration = timeline
                .clip_duration(clip)
                .map_err(|error| MediaError::Backend(error.to_string()))?;
            let timeline_end = clip
                .timeline_start
                .checked_add(duration)
                .ok_or_else(|| MediaError::Backend("timeline position overflowed".to_owned()))?;
            let source_end = freeze
                .source_frame
                .checked_add(TimeCode(1))
                .ok_or_else(|| MediaError::Backend("source position overflowed".to_owned()))?;
            TimelineVisualLayer::Video(TimelineVideoLayer {
                source: TimelineSource {
                    track,
                    clip: clip.id,
                    asset: clip.asset,
                    source_at: freeze.source_frame,
                    next: 0,
                    source_end,
                    timeline_end,
                },
                effects,
                transition,
                blend_mode,
            })
        }
        ClipContent::Solid(color) => TimelineVisualLayer::Solid(TimelineSolidLayer {
            track,
            clip: clip.id,
            color: *color,
            effects,
            transition,
            blend_mode,
        }),
        ClipContent::Shape(kind) => TimelineVisualLayer::Shape(TimelineShapeLayer {
            track,
            clip: clip.id,
            kind: *kind,
            effects,
            transition,
            blend_mode,
        }),
        ClipContent::Model(model_asset) => {
            let at = project_at
                .checked_sub(clip.timeline_start)
                .and_then(|local| clip.source_range.start.checked_add(local))
                .ok_or_else(|| MediaError::Backend("model frame overflowed".into()))?;
            TimelineVisualLayer::Model(TimelineModelLayer {
                track,
                clip: clip.id,
                model_asset: model_asset.asset(),
                camera: model_asset.camera().cloned(),
                shutter: crate::model::exposure::Shutter::at(clip, at, &effects)
                    .map(std::sync::Arc::new),
                screen: model_asset
                    .screen()
                    .map(|screen| TimelineModelScreen::resolve(timeline, screen, at, depth))
                    .transpose()?,
                at,
                fps: timeline.fps,
                effects,
                transition,
                blend_mode,
            })
        }
        ClipContent::Particles(preset) => {
            let at = project_at
                .checked_sub(clip.timeline_start)
                .and_then(|local| clip.source_range.start.checked_add(local))
                .ok_or_else(|| MediaError::Backend("particle frame overflowed".into()))?;
            TimelineVisualLayer::Particles(TimelineParticleLayer {
                track,
                clip: clip.id,
                preset: *preset,
                at,
                fps: timeline.fps,
                effects,
                transition,
                blend_mode,
            })
        }
        ClipContent::Adjustment => TimelineVisualLayer::Adjustment(TimelineAdjustmentLayer {
            track,
            clip: clip.id,
            effects,
            transition,
            blend_mode,
        }),
        ClipContent::Composite(composite) => {
            if depth >= COMPOSITE_DEPTH_MAX {
                return Err(MediaError::Backend(format!(
                    "composite shot {composite} is nested more than {COMPOSITE_DEPTH_MAX} deep"
                )));
            }
            let (shot, at) = shot_at_clip(timeline, clip, *composite, project_at)?;
            TimelineVisualLayer::Composite(TimelineCompositeLayer {
                track,
                clip: clip.id,
                composite: *composite,
                at,
                resolution: shot.resolution,
                layers: visual_layers_on(shot, at, depth + 1, placement)?,
                effects,
                transition,
                blend_mode,
            })
        }
    })
}

fn evaluated_effects(clip: &Clip, project_at: TimeCode) -> Vec<Effect> {
    let local_at = project_at
        .checked_sub(clip.timeline_start)
        .unwrap_or(TimeCode::ZERO);
    clip.effects
        .iter()
        // MO1 R4: a disabled effect is absent from the resolved layer.
        .filter(|effect| effect.is_enabled_at(local_at))
        .map(|effect| effect.evaluated_at(local_at))
        .collect()
}

/// Enumerate every audio-bearing clip portion intersecting a project range.
///
/// Both audio tracks and video tracks backed by audio/video assets participate.
/// Results preserve document track and clip order, which is also the mix order.
/// A composite shot is not a recording, so its clips are not listed: open the
/// shot to see what plays inside it.
///
/// # Errors
///
/// Returns a media error for an invalid requested range, a missing timeline
/// asset, or an exact source/project mapping failure.
pub fn timeline_audio_segments(
    document: &Document,
    project: Range<TimeCode>,
) -> Result<Vec<TimelineAudioSegment>, MediaError> {
    Ok(timeline_audio_segments_with_origins(document, project)?
        .map(|(segment, _)| segment)
        .collect())
}

/// Frame clock of one uninterrupted run, before rounding to mix samples.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameAudioRun {
    pub project_start: TimeCode,
    pub source: Range<TimeCode>,
    /// The clip whose in-point starts this run. A keyed re-enable or a
    /// request that starts partway into an isolated clip has no such anchor.
    pub origin: Option<ClipId>,
}

/// As [`timeline_audio_segments`], with the frame clock for each portion.
/// Only explicit sample edits have no frame clock.
///
/// # Errors
///
/// Returns the same errors as [`timeline_audio_segments`].
pub fn timeline_audio_segments_with_origins(
    document: &Document,
    project: Range<TimeCode>,
) -> Result<impl Iterator<Item = (TimelineAudioSegment, Option<FrameAudioRun>)>, MediaError> {
    Ok(sound_segments(document.timeline(), project)?
        .into_iter()
        .filter_map(|segment| {
            let SoundSource::Media(asset) = segment.source else {
                return None;
            };
            let run = segment
                .clip
                .sample_audio()
                .is_none()
                .then(|| FrameAudioRun {
                    project_start: segment.recording_start.unwrap_or(segment.project.start),
                    source: segment.source_range.clone(),
                    origin: segment.frame_origin,
                });
            let exact_samples = (run.is_none() || segment.recording_start.is_some())
                .then(|| segment.samples(document.fps, kinewright_core::AUDIO_EDIT_RATE));
            let source = exact_samples.map_or(segment.source_range, |span| {
                kinewright_core::frames_covering_samples(
                    &(span.source_start..span.source_end),
                    kinewright_core::AUDIO_EDIT_RATE,
                    segment.source_fps,
                )
            });
            Some((
                TimelineAudioSegment {
                    exact_samples,
                    track: segment.track.id,
                    clip: segment.clip.id,
                    asset,
                    project: segment.project,
                    source,
                },
                run,
            ))
        }))
}

/// What a clip plays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SoundSource {
    Media(AssetId),
    /// The sound of a composite shot's own tracks of the same kind as the
    /// track its clip is on (see [`SoundSegment::track`]).
    Shot(CompositeId),
}

/// One clip portion that plays, as [`TimelineAudioSegment`] but on any
/// timeline and for composite shots too.
#[derive(Debug, Clone)]
pub(crate) struct SoundSegment<'a> {
    pub(crate) track: &'a Track,
    pub(crate) clip: &'a Clip,
    pub(crate) source: SoundSource,
    pub(crate) source_fps: Rational,
    pub(crate) project: Range<TimeCode>,
    pub(crate) source_range: Range<TimeCode>,
    /// Across a cut, `source_range` covers the continuous recording starting here.
    recording_start: Option<TimeCode>,
    frame_origin: Option<ClipId>,
}

impl SoundSegment<'_> {
    fn continues_recording(&self, next: &Self) -> bool {
        self.track.id == next.track.id
            && self.clip.sample_audio().is_none()
            && next.clip.sample_audio().is_none()
            && self.source == next.source
            && self.project.end == next.project.start
            && self.clip.plays_in_real_time()
            && next.clip.plays_in_real_time()
            && self.clip.source_range.end == next.clip.source_range.start
    }

    fn source_at(
        &self,
        at: TimeCode,
        project_rate: Rational,
        rounding: FrameRounding,
    ) -> Result<TimeCode, MediaError> {
        let local = at
            .checked_sub(self.clip.timeline_start)
            .ok_or_else(|| MediaError::Backend("timeline position underflowed".to_owned()))?;
        let offset = map_frames_with_rounding(local, project_rate, self.source_fps, rounding)
            .map_err(|error| MediaError::Backend(error.to_string()))?;
        let frame = self
            .source_range
            .start
            .checked_add(offset)
            .ok_or_else(|| MediaError::Backend("source position overflowed".to_owned()))?;
        Ok(frame.min(self.source_range.end))
    }

    /// The source frames a retimed clip passes, whichever way it plays them.
    fn retimed_source(&self, project_rate: Rational) -> Result<Range<TimeCode>, MediaError> {
        let error =
            |error: kinewright_core::TimeMappingError| MediaError::Backend(error.to_string());
        let clip = self.clip;
        let map = clip_time_map(self.source_fps, clip).map_err(error)?;
        let first = self.project.start.0 - clip.timeline_start.0;
        let end = self.project.end.0 - clip.timeline_start.0;
        // A curve only turns at a point, and a hold ends the frame before one.
        let turns = (clip.time_remap.iter())
            .flat_map(|remap| &remap.curve.keyframes)
            .flat_map(|key| [key.at.0 - 1, key.at.0])
            .filter(|at| (first..end).contains(at));
        let mut source = clip.source_range.end..clip.source_range.start;
        for local in turns.chain([first, end]) {
            let frame = map
                .moment(&clip.source_range, TimeCode(local), project_rate)
                .map_err(error)?
                .frame;
            source.start = source.start.min(frame);
            source.end = source.end.max(TimeCode(frame.0 + 1));
        }
        Ok(source)
    }

    pub(crate) fn samples(
        &self,
        project_rate: Rational,
        output_rate: u32,
    ) -> kinewright_core::AudioSampleSpan {
        let mut span = kinewright_core::AudioSampleSpan::for_run(
            self.clip,
            &self.project,
            project_rate,
            &self.source_range,
            self.source_fps,
            output_rate,
        );
        if let Some(start) = self.recording_start {
            let origin = frame_to_samples(start, output_rate, project_rate);
            let source_at = |sample: u64| {
                span.source_start
                    .saturating_add(sample.saturating_sub(origin))
                    .min(span.source_end)
            };
            (span.source_start, span.source_end) =
                (source_at(span.project_start), source_at(span.project_end));
        }
        span
    }
}

/// What a clip plays and the rate its frames run at, or `None` for a silent one.
fn clip_sound(
    timeline: Timeline<'_>,
    clip: &Clip,
) -> Result<Option<(SoundSource, Rational)>, MediaError> {
    let missing = |what: String| MediaError::Backend(format!("timeline clip {} {what}", clip.id));
    let sound = match clip.content {
        ClipContent::Media | ClipContent::SampleAudio(_) => {
            let asset = timeline
                .project
                .asset(clip.asset)
                .ok_or_else(|| missing(format!("references missing asset {}", clip.asset)))?;
            (timeline.project.clip_plays_media(clip))
                .then_some((SoundSource::Media(asset.id), asset.fps))
        }
        ClipContent::Composite(composite) => {
            let shot = timeline
                .project
                .composite_timeline(composite)
                .ok_or_else(|| missing(format!("shows missing composite shot {composite}")))?;
            (shot.duration > TimeCode::ZERO).then_some((SoundSource::Shot(composite), shot.fps))
        }
        _ => None,
    };
    Ok(sound.filter(|_| clip.plays_in_real_time() || crate::audio::stretch::supported(clip)))
}

pub(crate) fn sound_segments(
    timeline: Timeline<'_>,
    project: Range<TimeCode>,
) -> Result<Vec<SoundSegment<'_>>, MediaError> {
    if project.start < TimeCode::ZERO || project.end <= project.start {
        return Err(MediaError::Backend(format!(
            "timeline audio range must be non-empty and non-negative: {}..{}",
            project.start.0, project.end.0
        )));
    }
    let requested_end = project.end.min(timeline.duration);
    if project.start >= requested_end {
        return Ok(Vec::new());
    }
    // Group whole placements before applying the enable curve. A split can
    // leave a piece entirely inside a mute, with its on-keys outside the piece.
    let mut placements = Vec::new();
    for track in timeline.tracks {
        for clip in &track.clips {
            let Some((source, source_fps)) = clip_sound(timeline, clip)? else {
                continue;
            };
            if !clip.enabled_curve.as_ref().map_or(clip.enabled, |curve| {
                curve.keyframes.iter().any(|key| key.value >= 1)
            }) {
                continue;
            }
            let duration = timeline
                .clip_duration(clip)
                .map_err(|error| MediaError::Backend(error.to_string()))?;
            let end = clip
                .timeline_start
                .checked_add(duration)
                .ok_or_else(|| MediaError::Backend("timeline audio position overflowed".into()))?;
            placements.push(SoundSegment {
                track,
                clip,
                source,
                source_fps,
                project: clip.timeline_start..end,
                source_range: clip.source_range.clone(),
                recording_start: None,
                frame_origin: None,
            });
        }
    }

    let mut segments = Vec::new();
    for pieces in placements.chunk_by(SoundSegment::continues_recording) {
        let from = segments.len();
        for piece in pieces {
            let at = piece.project.start;
            let duration = TimeCode(piece.project.end.0 - at.0);
            for (start, end) in enabled_clip_runs(piece.clip, TimeCode::ZERO, duration) {
                segments.push(SoundSegment {
                    project: TimeCode(at.0 + start.0)..TimeCode(at.0 + end.0),
                    frame_origin: (start == TimeCode::ZERO && piece.clip.sample_audio().is_none())
                        .then_some(piece.clip.id),
                    ..piece.clone()
                });
            }
        }
        let [first, .., last] = pieces else { continue };
        let mut recording = first.clone();
        recording.source_range.end = last.clip.source_range.end;

        // Each re-enable starts on a whole frame of the uncut recording.
        for run in segments[from..].chunk_by_mut(|a, b| a.project.end == b.project.start) {
            let start = run[0].project.start;
            let source = recording.source_at(start, timeline.fps, FrameRounding::Floor)?
                ..recording.source_range.end;
            for segment in run {
                segment.recording_start = Some(start);
                segment.frame_origin = (start == first.project.start).then_some(first.clip.id);
                segment.source_range = source.clone();
            }
        }
    }

    segments.retain(|s| s.project.start < requested_end && s.project.end > project.start);
    for segment in &mut segments {
        if segment.recording_start.is_none() && segment.project.start < project.start {
            segment.frame_origin = None;
        }
        segment.project.start = segment.project.start.max(project.start);
        segment.project.end = segment.project.end.min(requested_end);
        if !segment.clip.plays_in_real_time() {
            segment.source_range = segment.retimed_source(timeline.fps)?;
        } else if segment.recording_start.is_none() && segment.clip.sample_audio().is_none() {
            segment.source_range =
                segment.source_at(segment.project.start, timeline.fps, FrameRounding::Floor)?
                    ..segment.source_at(segment.project.end, timeline.fps, FrameRounding::Ceil)?;
        }
    }
    Ok(segments)
}

/// The clip-local runs of `[start, end)` at which a clip is on, see
/// [`Clip::enabled_runs`].
#[must_use]
pub fn enabled_clip_runs(clip: &Clip, start: TimeCode, end: TimeCode) -> Vec<(TimeCode, TimeCode)> {
    clip.enabled_runs(start, end)
}

fn source_on_track(
    document: &Document,
    track: &Track,
    project_at: TimeCode,
) -> Result<Option<TimelineSource>, MediaError> {
    let timeline = document.timeline();
    let Some(clip) = active_clip_on_track(timeline, track, project_at)? else {
        return Ok(None);
    };
    if !clip.content.is_media() {
        return Ok(None);
    }
    media_source_for_clip(timeline, track.id, clip, project_at).map(Some)
}

fn active_clip_on_track<'a>(
    timeline: Timeline<'_>,
    track: &'a Track,
    project_at: TimeCode,
) -> Result<Option<&'a Clip>, MediaError> {
    // Document validation guarantees sorted, non-overlapping clips on each track.
    let next = track
        .clips
        .partition_point(|clip| clip.timeline_start <= project_at);
    let Some(clip) = track.clips[..next].last() else {
        return Ok(None);
    };
    let duration = timeline
        .clip_duration(clip)
        .map_err(|error| MediaError::Backend(error.to_string()))?;
    let local = project_at
        .checked_sub(clip.timeline_start)
        .ok_or_else(|| MediaError::Backend("timeline position overflowed".to_owned()))?;
    Ok((local < duration && clip.is_enabled_at(local)).then_some(clip))
}

fn media_source_for_clip(
    timeline: Timeline<'_>,
    track: TrackId,
    clip: &Clip,
    project_at: TimeCode,
) -> Result<TimelineSource, MediaError> {
    let asset = timeline.project.asset(clip.asset).ok_or_else(|| {
        MediaError::Backend(format!(
            "timeline clip {} references missing asset {}",
            clip.id, clip.asset
        ))
    })?;
    let (moment, timeline_end) = clip_source_at(timeline, clip, asset.fps, project_at)?;
    Ok(TimelineSource {
        track,
        clip: clip.id,
        asset: clip.asset,
        source_at: moment.frame,
        next: moment.next,
        source_end: clip.source_range.end,
        timeline_end,
    })
}

/// The shot a clip shows and the shot's own frame it shows at `project_at`.
fn shot_at_clip<'a>(
    timeline: Timeline<'a>,
    clip: &Clip,
    composite: CompositeId,
    project_at: TimeCode,
) -> Result<(Timeline<'a>, TimeCode), MediaError> {
    let shot = timeline
        .project
        .composite_timeline(composite)
        .ok_or_else(|| {
            MediaError::Backend(format!(
                "timeline clip {} shows missing composite shot {composite}",
                clip.id
            ))
        })?;
    let (moment, _) = clip_source_at(timeline, clip, shot.fps, project_at)?;
    Ok((shot, moment.frame))
}

/// What a clip shows of its source at `project_at`, and where the clip ends.
/// `source_fps` is the rate its source runs at before the clip's speed.
fn clip_source_at(
    timeline: Timeline<'_>,
    clip: &Clip,
    source_fps: Rational,
    project_at: TimeCode,
) -> Result<(SourceMoment, TimeCode), MediaError> {
    let duration = timeline
        .clip_duration(clip)
        .map_err(|error| MediaError::Backend(error.to_string()))?;
    let timeline_end = clip
        .timeline_start
        .checked_add(duration)
        .ok_or_else(|| MediaError::Backend("timeline position overflowed".to_owned()))?;
    let project_offset = project_at
        .checked_sub(clip.timeline_start)
        .ok_or_else(|| MediaError::Backend("timeline position underflowed".to_owned()))?;
    let moment = clip_time_map(source_fps, clip)
        .and_then(|map| map.moment(&clip.source_range, project_offset, timeline.fps))
        .map_err(|error| MediaError::Backend(error.to_string()))?;
    Ok((moment, timeline_end))
}

// GPU shading is f32; projecting integer frame offsets is the intended final conversion.
#[allow(clippy::cast_precision_loss)]
pub(crate) fn transition_render_params(
    clip: &Clip,
    project_at: TimeCode,
) -> TransitionRenderParams {
    let Some(transition) = &clip.transition_in else {
        return TransitionRenderParams::default();
    };
    if transition.duration.0 <= 1 {
        return TransitionRenderParams::default();
    }
    let Some(descriptor) = transition_descriptor(&transition.name) else {
        return TransitionRenderParams::default();
    };
    let offset = project_at.0.saturating_sub(clip.timeline_start.0);
    let progress = (offset as f32 / (transition.duration.0 - 1) as f32).clamp(0.0, 1.0);
    match descriptor.shading {
        TransitionShading::CrossfadeAlpha => TransitionRenderParams {
            alpha: progress,
            ..TransitionRenderParams::default()
        },
        TransitionShading::FadeFromColor { white } => TransitionRenderParams {
            fade_mix: 1.0 - progress,
            fade_white: if white { 1.0 } else { 0.0 },
            ..TransitionRenderParams::default()
        },
        TransitionShading::Push { axis, sign }
        | TransitionShading::Slide { axis, sign }
        | TransitionShading::Wipe { axis, sign } => {
            // MO2 R20: active only before `offset = d − 1`; from there on the
            // layer is its ordinary authored contribution.
            if offset >= transition.duration.0 - 1 {
                return TransitionRenderParams::default();
            }
            let sign = f32::from(sign);
            let along = |value: f32| match axis {
                TransitionAxis::Horizontal => [value, 0.0],
                TransitionAxis::Vertical => [0.0, value],
            };
            let push = matches!(descriptor.shading, TransitionShading::Push { .. });
            let wipe = matches!(descriptor.shading, TransitionShading::Wipe { .. });
            // MO2 R21: entering `sign·(1−p)`, backdrop `−sign·p`; coverage
            // keeps `x < p` from the left/top, `x ≥ 1 − p` from the right/bottom.
            TransitionRenderParams {
                offset: if wipe {
                    [0.0; 2]
                } else {
                    along(sign * (1.0 - progress))
                },
                coverage: Some(TransitionCoverage {
                    axis,
                    below_edge: sign < 0.0,
                    edge: if sign < 0.0 { progress } else { 1.0 - progress },
                }),
                backdrop: push.then(|| along(-sign * progress)),
                ..TransitionRenderParams::default()
            }
        }
    }
}

/// [`transition_render_params`] with what the parents of the clip do.
pub(crate) fn placed_render_params(
    parents: &Parents<'_>,
    clip: &Clip,
    project_at: TimeCode,
) -> TransitionRenderParams {
    TransitionRenderParams {
        carrier: Carrier::of(parents, clip, project_at),
        ..transition_render_params(clip, project_at)
    }
}

#[allow(clippy::cast_precision_loss)]
pub(crate) fn title_alpha(
    timeline: Timeline<'_>,
    clip: &Clip,
    title: &Title,
    project_at: TimeCode,
) -> Result<f32, MediaError> {
    let duration = timeline
        .clip_duration(clip)
        .map_err(|error| MediaError::Backend(error.to_string()))?;
    let offset = project_at.0.saturating_sub(clip.timeline_start.0);
    if !title.background_scrim && title.words_shown_at(TimeCode(offset)) == 0 {
        return Ok(0.0);
    }
    let remaining = duration.0.saturating_sub(offset).saturating_sub(1);
    let fade_in = if title.fade_in_frames.0 <= 1 {
        1.0
    } else {
        (offset as f32 / (title.fade_in_frames.0 - 1) as f32).clamp(0.0, 1.0)
    };
    let fade_out = if title.fade_out_frames.0 <= 1 {
        1.0
    } else {
        (remaining as f32 / (title.fade_out_frames.0 - 1) as f32).clamp(0.0, 1.0)
    };
    Ok(fade_in.min(fade_out))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use kinewright_core::{
        AssetId, AutomationCurve, BlendMode, Clip, ClipId, Document, Effect, EffectId, FreezeFrame,
        Keyframe, KeyframeInterpolation, MediaAsset, MediaKind, ParamValue, Rational, TimeCode,
        Track, TrackId, TrackKind, Transition,
    };

    use super::*;

    fn fixture() -> Document {
        Document {
            investigator: None,
            imported_from: Vec::new(),
            motion_tracks: std::collections::BTreeMap::new(),
            composites: Vec::new(),
            opened: None,
            catalog: kinewright_core::MediaCatalog::default(),
            audio_mix: kinewright_core::AudioMix::default(),
            color_context: kinewright_core::ColorContext::default(),
            lut_assets: Vec::new(),
            model_assets: Vec::new(),
            blender_scenes: Vec::new(),
            tracks: vec![Track {
                id: TrackId(7),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![
                    Clip {
                        enabled: true,
                        enabled_curve: None,
                        id: ClipId(1),
                        asset: AssetId(1),
                        source_range: TimeCode(10)..TimeCode(20),
                        content: ClipContent::Media,
                        timeline_start: TimeCode(0),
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
                    },
                    Clip {
                        enabled: true,
                        enabled_curve: None,
                        id: ClipId(2),
                        asset: AssetId(2),
                        source_range: TimeCode(30)..TimeCode(40),
                        content: ClipContent::Media,
                        timeline_start: TimeCode(15),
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
                    },
                ],
            }],
            media_pool: vec![
                MediaAsset {
                    remote_locator: None,
                    id: AssetId(1),
                    path: PathBuf::from("one.mp4"),
                    name: "one".to_owned(),
                    duration: TimeCode(60),
                    fps: Rational::new(30, 1).unwrap(),
                    kind: MediaKind::AudioVideo,
                    resolution: Some((320, 180)),
                    source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
                    color_description: kinewright_core::ColorDescription::default(),
                    hdr_source_metadata: Vec::new(),
                    assumed_from: None,
                },
                MediaAsset {
                    remote_locator: None,
                    id: AssetId(2),
                    path: PathBuf::from("two.mp4"),
                    name: "two".to_owned(),
                    duration: TimeCode(60),
                    fps: Rational::new(30, 1).unwrap(),
                    kind: MediaKind::AudioVideo,
                    resolution: Some((320, 180)),
                    source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
                    color_description: kinewright_core::ColorDescription::default(),
                    hdr_source_metadata: Vec::new(),
                    assumed_from: None,
                },
            ],
            markers: Vec::new(),
            fps: Rational::new(30, 1).unwrap(),
            resolution: (320, 180),
            duration: TimeCode(25),
        }
    }

    #[test]
    fn visual_layers_resolve_effect_automation_at_clip_local_frames() {
        let mut document = fixture();
        document.tracks[0].clips[0].effects.push(Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(1),
            name: "brightness".to_owned(),
            parameters: std::collections::BTreeMap::from([(
                "percent".to_owned(),
                ParamValue::Integer(-10),
            )]),
            keyframes: std::collections::BTreeMap::from([(
                "percent".to_owned(),
                AutomationCurve {
                    motion: None,
                    keyframes: vec![
                        Keyframe {
                            at: TimeCode::ZERO,
                            value: 0,
                            interpolation: KeyframeInterpolation::Linear,
                            tangent_in: 0,
                            tangent_out: 0,
                        },
                        Keyframe {
                            at: TimeCode(9),
                            value: 90,
                            interpolation: KeyframeInterpolation::Linear,
                            tangent_in: 0,
                            tangent_out: 0,
                        },
                    ],
                },
            )]),
        });
        document.validate().unwrap();

        let layers = visual_layers_at(&document, TimeCode(3)).unwrap();
        let TimelineVisualLayer::Video(layer) = &layers[0] else {
            panic!("media clip must resolve to a video layer");
        };
        assert_eq!(
            layer.effects[0].parameters.get("percent"),
            Some(&ParamValue::Integer(30))
        );
        assert!(layer.effects[0].keyframes.is_empty());
    }

    #[test]
    fn selects_sources_across_clip_boundaries_and_gap() {
        let document = fixture();
        let cases = [
            (TimeCode(0), Some((ClipId(1), AssetId(1), TimeCode(10)))),
            (TimeCode(9), Some((ClipId(1), AssetId(1), TimeCode(19)))),
            (TimeCode(10), None),
            (TimeCode(14), None),
            (TimeCode(15), Some((ClipId(2), AssetId(2), TimeCode(30)))),
            (TimeCode(24), Some((ClipId(2), AssetId(2), TimeCode(39)))),
            (TimeCode(25), None),
        ];

        for (position, expected) in cases {
            let actual = timeline_source_at(&document, position).unwrap();
            assert_eq!(
                actual.map(|source| (source.clip, source.asset, source.source_at)),
                expected,
                "wrong mapping at project frame {position}"
            );
        }
    }

    #[test]
    fn mixed_rates_use_integer_floor_mapping_inside_the_clip() {
        let mut document = fixture();
        document.fps = Rational::new(30, 1).unwrap();
        document.media_pool[0].fps = Rational::new(24, 1).unwrap();
        document.tracks[0].clips[0].source_range = TimeCode(10)..TimeCode(34);
        document.tracks[0].clips[1].timeline_start = TimeCode(35);
        document.duration = TimeCode(45);

        assert_eq!(
            timeline_source_at(&document, TimeCode(5))
                .unwrap()
                .unwrap()
                .source_at,
            TimeCode(14)
        );
    }

    #[test]
    fn overlapping_video_tracks_keep_document_bottom_to_top_order() {
        let mut document = fixture();
        document.tracks.push(Track {
            id: TrackId(8),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![Clip {
                enabled: true,
                enabled_curve: None,
                id: ClipId(3),
                asset: AssetId(2),
                source_range: TimeCode(0)..TimeCode(10),
                content: ClipContent::Media,
                timeline_start: TimeCode::ZERO,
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
            }],
        });

        let layers = video_layers_at(&document, TimeCode::ZERO).unwrap();
        assert_eq!(
            layers
                .iter()
                .map(|layer| layer.source.track)
                .collect::<Vec<_>>(),
            [TrackId(7), TrackId(8)]
        );
    }

    #[test]
    // These transition endpoints and midpoint are exact binary fractions.
    #[allow(clippy::float_cmp)]
    fn media_crossfade_ramps_alpha_across_integer_frames() {
        let mut document = fixture();
        document.tracks[0].clips[0].transition_in = Some(Transition {
            name: "crossfade".into(),
            duration: TimeCode(3),
        });

        let alphas = [0, 1, 2].map(|frame| {
            video_layers_at(&document, TimeCode(frame)).unwrap()[0]
                .transition
                .alpha
        });
        assert_eq!(alphas, [0.0, 0.5, 1.0]);
    }

    #[test]
    // These transition endpoints and midpoint are exact binary fractions.
    #[allow(clippy::float_cmp)]
    fn media_color_fades_ramp_mix_down_and_keep_layer_alpha_opaque() {
        for (name, fade_white) in [("fade_from_black", 0.0), ("fade_from_white", 1.0)] {
            let mut document = fixture();
            document.tracks[0].clips[0].transition_in = Some(Transition {
                name: name.into(),
                duration: TimeCode(3),
            });

            let shading = [0, 1, 2]
                .map(|frame| video_layers_at(&document, TimeCode(frame)).unwrap()[0].transition);
            assert_eq!(shading.map(|value| value.alpha), [1.0, 1.0, 1.0]);
            assert_eq!(shading.map(|value| value.fade_mix), [1.0, 0.5, 0.0]);
            assert_eq!(shading.map(|value| value.fade_white), [fade_white; 3]);
        }
    }

    #[test]
    fn one_frame_transition_is_a_fully_visible_no_op() {
        for name in ["crossfade", "fade_from_black", "fade_from_white"] {
            let mut document = fixture();
            document.tracks[0].clips[0].transition_in = Some(Transition {
                name: name.into(),
                duration: TimeCode(1),
            });

            assert_eq!(
                video_layers_at(&document, TimeCode::ZERO).unwrap()[0].transition,
                TransitionRenderParams::default()
            );
        }
    }

    #[test]
    fn title_layers_keep_track_order_and_map_integer_fades_to_layer_alpha() {
        let mut document = fixture();
        document.tracks.push(Track {
            id: TrackId(8),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![Clip {
                enabled: true,
                enabled_curve: None,
                id: ClipId(3),
                asset: AssetId::default(),
                source_range: TimeCode(0)..TimeCode(10),
                content: ClipContent::Title(Title {
                    text: "Overlay".into(),
                    fade_in_frames: TimeCode(3),
                    fade_out_frames: TimeCode(3),
                    ..Title::default()
                }),
                timeline_start: TimeCode::ZERO,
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
            }],
        });
        document.validate().unwrap();

        let start = visual_layers_at(&document, TimeCode(0)).unwrap();
        assert!(matches!(start[0], TimelineVisualLayer::Video(_)));
        let TimelineVisualLayer::Title(title) = &start[1] else {
            panic!("top track must resolve to a title layer");
        };
        assert_eq!(title.track, TrackId(8));
        assert!(title.transition.alpha.abs() < f32::EPSILON);

        let middle = visual_layers_at(&document, TimeCode(5)).unwrap();
        let TimelineVisualLayer::Title(title) = &middle[1] else {
            panic!("top track must resolve to a title layer");
        };
        assert!((title.transition.alpha - 1.0).abs() < f32::EPSILON);

        let end = visual_layers_at(&document, TimeCode(9)).unwrap();
        let TimelineVisualLayer::Title(title) = &end[1] else {
            panic!("top track must resolve to a title layer");
        };
        assert!(title.transition.alpha.abs() < f32::EPSILON);
    }

    #[test]
    fn title_layers_carry_the_words_shown_at_each_frame() {
        let key = |at, value| Keyframe {
            at: TimeCode(at),
            value,
            interpolation: KeyframeInterpolation::Linear,
            tangent_in: 0,
            tangent_out: 0,
        };
        let mut document = fixture();
        let clip = &mut document.tracks[0].clips[0];
        clip.timeline_start = TimeCode(2);
        clip.source_range = TimeCode(0)..TimeCode(8);
        clip.content = ClipContent::Title(Title {
            text: "One two".into(),
            background_scrim: false,
            words_revealed_curve: Some(Box::new(AutomationCurve {
                motion: None,
                keyframes: vec![key(0, 0), key(4, 2)],
            })),
            ..Title::default()
        });
        document.tracks[0].clips.truncate(1);
        document.tracks.truncate(1);

        let shown = |document: &Document, at| {
            let layers = visual_layers_at(document, TimeCode(at)).unwrap();
            let [TimelineVisualLayer::Title(layer)] = layers.as_slice() else {
                panic!("one title layer at frame {at}");
            };
            assert_eq!(layer.title.words_revealed_curve, None);
            (
                layer.title.words_revealed,
                layer.transition.alpha > f32::EPSILON,
            )
        };
        // Clip-local frames 0, 1, 3 and 4. Linear counts round to the nearest word.
        assert_eq!(shown(&document, 2), (0, false), "nothing to draw");
        assert_eq!(shown(&document, 3), (1, true));
        assert_eq!(
            shown(&document, 5),
            (kinewright_core::TITLE_MAX_WORDS, true),
            "1.5 rounds up to every word"
        );
        assert_eq!(
            shown(&document, 9),
            (kinewright_core::TITLE_MAX_WORDS, true)
        );

        let ClipContent::Title(title) = &mut document.tracks[0].clips[0].content else {
            unreachable!("the clip is the title set above");
        };
        title.background_scrim = true;
        assert_eq!(shown(&document, 2), (0, true), "the scrim still draws");
    }

    #[test]
    fn freeze_visual_layer_holds_one_source_window_and_carries_shading() {
        let mut document = fixture();
        document.tracks = vec![Track {
            id: TrackId(8),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![Clip {
                enabled: true,
                enabled_curve: None,
                id: ClipId(3),
                asset: AssetId(1),
                source_range: TimeCode(0)..TimeCode(10),
                content: ClipContent::Freeze(FreezeFrame {
                    source_frame: TimeCode(17),
                }),
                timeline_start: TimeCode::ZERO,
                effects: vec![Effect {
                    enabled: true,
                    enabled_curve: None,
                    id: EffectId(1),
                    name: "brightness".to_owned(),
                    parameters: std::collections::BTreeMap::from([(
                        "percent".to_owned(),
                        ParamValue::Integer(20),
                    )]),
                    keyframes: std::collections::BTreeMap::new(),
                }],
                transition_in: Some(Transition {
                    name: "crossfade".into(),
                    duration: TimeCode(3),
                }),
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
            }],
        }];
        document.duration = TimeCode(10);
        document.validate().unwrap();

        let layers = visual_layers_at(&document, TimeCode(1)).unwrap();
        let TimelineVisualLayer::Video(layer) = &layers[0] else {
            panic!("freeze must use the normal video render path");
        };
        assert_eq!(layer.source.track, TrackId(8));
        assert_eq!(layer.source.clip, ClipId(3));
        assert_eq!(layer.source.asset, AssetId(1));
        assert_eq!(layer.source.source_at, TimeCode(17));
        assert_eq!(layer.source.source_end, TimeCode(18));
        assert_eq!(layer.source.timeline_end, TimeCode(10));
        assert_eq!(layer.effects[0].name, "brightness");
        assert!((layer.transition.alpha - 0.5).abs() < f32::EPSILON);
        assert!(
            timeline_source_at(&document, TimeCode(1))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn timeline_audio_segments_exclude_freeze_clips() {
        let mut document = fixture();
        document.tracks = vec![Track {
            id: TrackId(7),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![Clip {
                enabled: true,
                enabled_curve: None,
                id: ClipId(3),
                asset: AssetId(1),
                source_range: TimeCode(0)..TimeCode(10),
                content: ClipContent::Freeze(FreezeFrame {
                    source_frame: TimeCode(12),
                }),
                timeline_start: TimeCode::ZERO,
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
            }],
        }];
        document.duration = TimeCode(10);
        document.validate().unwrap();
        assert!(
            timeline_audio_segments(&document, TimeCode(0)..TimeCode(10))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn enumerates_audio_from_every_track_and_maps_the_requested_portions() {
        let mut document = fixture();
        document.media_pool.extend([
            MediaAsset {
                remote_locator: None,
                id: AssetId(3),
                path: PathBuf::from("bed.wav"),
                name: "bed".to_owned(),
                duration: TimeCode(30),
                fps: Rational::new(30, 1).unwrap(),
                kind: MediaKind::Audio,
                resolution: None,
                source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
                color_description: kinewright_core::ColorDescription::default(),
                hdr_source_metadata: Vec::new(),
                assumed_from: None,
            },
            MediaAsset {
                remote_locator: None,
                id: AssetId(4),
                path: PathBuf::from("silent.mp4"),
                name: "silent".to_owned(),
                duration: TimeCode(30),
                fps: Rational::new(30, 1).unwrap(),
                kind: MediaKind::Video,
                resolution: Some((320, 180)),
                source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
                color_description: kinewright_core::ColorDescription::default(),
                hdr_source_metadata: Vec::new(),
                assumed_from: None,
            },
        ]);
        document.tracks.extend([
            Track {
                id: TrackId(8),
                kind: TrackKind::Audio,
                name: None,
                sync_lock: true,
                clips: vec![Clip {
                    enabled: true,
                    enabled_curve: None,
                    id: ClipId(3),
                    asset: AssetId(3),
                    source_range: TimeCode(4)..TimeCode(14),
                    content: ClipContent::Media,
                    timeline_start: TimeCode(8),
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
                }],
            },
            Track {
                id: TrackId(9),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![Clip {
                    enabled: true,
                    enabled_curve: None,
                    id: ClipId(4),
                    asset: AssetId(4),
                    source_range: TimeCode(0)..TimeCode(20),
                    content: ClipContent::Media,
                    timeline_start: TimeCode::ZERO,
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
                }],
            },
        ]);

        let segments = timeline_audio_segments(&document, TimeCode(5)..TimeCode(18)).unwrap();

        assert_eq!(
            segments,
            vec![
                TimelineAudioSegment {
                    exact_samples: None,
                    track: TrackId(7),
                    clip: ClipId(1),
                    asset: AssetId(1),
                    project: TimeCode(5)..TimeCode(10),
                    source: TimeCode(15)..TimeCode(20),
                },
                TimelineAudioSegment {
                    exact_samples: None,
                    track: TrackId(7),
                    clip: ClipId(2),
                    asset: AssetId(2),
                    project: TimeCode(15)..TimeCode(18),
                    source: TimeCode(30)..TimeCode(33),
                },
                TimelineAudioSegment {
                    exact_samples: None,
                    track: TrackId(8),
                    clip: ClipId(3),
                    asset: AssetId(3),
                    project: TimeCode(8)..TimeCode(18),
                    source: TimeCode(4)..TimeCode(14),
                },
            ]
        );
    }

    #[test]
    fn audio_segment_mapping_uses_floor_start_and_ceil_end_at_mixed_rates() {
        let mut document = fixture();
        document.tracks.truncate(1);
        document.media_pool.truncate(1);
        document.media_pool[0].fps = Rational::new(24, 1).unwrap();
        document.tracks[0].clips.truncate(1);
        document.tracks[0].clips[0].source_range = TimeCode(10)..TimeCode(34);
        document.duration = TimeCode(30);

        let segments = timeline_audio_segments(&document, TimeCode(5)..TimeCode(20)).unwrap();

        assert_eq!(segments[0].project, TimeCode(5)..TimeCode(20));
        assert_eq!(segments[0].source, TimeCode(14)..TimeCode(26));
    }

    #[test]
    fn audio_segment_range_must_be_forward_and_non_negative() {
        let document = fixture();
        assert!(timeline_audio_segments(&document, TimeCode(-1)..TimeCode(1)).is_err());
        assert!(timeline_audio_segments(&document, TimeCode(4)..TimeCode(4)).is_err());
        assert!(
            timeline_audio_segments(&document, TimeCode(30)..TimeCode(40))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn speeded_clip_maps_project_offsets_through_effective_fps() {
        let mut document = fixture();
        document.tracks[0].clips[0].speed_percent = 200;

        let layers = video_layers_at(&document, TimeCode(2)).unwrap();
        assert_eq!(layers.len(), 1);
        let source = &layers[0].source;
        assert_eq!(source.source_at, TimeCode(14));
        assert_eq!(source.timeline_end, TimeCode(5));

        document.tracks[0].clips[0].speed_percent = 50;
        // Effective 15 fps: 20 project frames, one source frame per two.
        let layers = video_layers_at(&document, TimeCode(6)).unwrap();
        let source = &layers[0].source;
        assert_eq!(source.source_at, TimeCode(13));
        assert_eq!(source.timeline_end, TimeCode(20));
    }

    #[test]
    #[cfg(not(feature = "blood-audio"))]
    fn speeded_clips_are_muted_in_audio_segments() {
        let mut document = fixture();
        document.tracks[0].clips[0].speed_percent = 200;
        document.duration = TimeCode(40);

        let segments = timeline_audio_segments(&document, TimeCode(0)..TimeCode(40)).unwrap();
        assert!(
            segments.iter().all(|segment| segment.clip != ClipId(1)),
            "speed-changed clip must not contribute audio"
        );
        assert!(
            segments.iter().any(|segment| segment.clip == ClipId(2)),
            "real-time clip must still contribute audio"
        );
    }

    fn brightness_effect(id: u64, enabled: bool) -> Effect {
        Effect {
            enabled,
            enabled_curve: None,
            id: EffectId(id),
            name: "brightness".to_owned(),
            parameters: std::collections::BTreeMap::from([(
                "percent".to_owned(),
                ParamValue::Integer(25),
            )]),
            keyframes: std::collections::BTreeMap::new(),
        }
    }

    fn hold_curve(keys: &[(i64, i64)]) -> AutomationCurve {
        AutomationCurve {
            motion: None,
            keyframes: keys
                .iter()
                .map(|(at, value)| Keyframe {
                    at: TimeCode(*at),
                    value: *value,
                    interpolation: KeyframeInterpolation::Hold,
                    tangent_in: 0,
                    tangent_out: 0,
                })
                .collect(),
        }
    }

    /// §10 gate 5, GPU-free half: toggling an effect off equals removing it
    /// in `visual_layers_at` (and `video_layers_at`, same `evaluated_effects`
    /// filter). The lavapipe half lives with the Part B goldens.
    #[test]
    fn disabled_effect_renders_through() {
        let mut document = fixture();
        document.tracks[0].clips[0]
            .effects
            .push(brightness_effect(1, true));
        document.validate().unwrap();

        let mut disabled = document.clone();
        disabled.tracks[0].clips[0].effects[0].enabled = false;
        let mut removed = document.clone();
        removed.tracks[0].clips[0].effects.clear();

        for at in [0, 3, 9] {
            let off = visual_layers_at(&disabled, TimeCode(at)).unwrap();
            let gone = visual_layers_at(&removed, TimeCode(at)).unwrap();
            assert_eq!(off, gone, "disabled must equal removed at frame {at}");
            assert!(
                off.iter().all(|layer| layer.effects().is_empty()),
                "no resolved layer may carry the disabled effect at frame {at}"
            );
            assert_eq!(
                video_layers_at(&disabled, TimeCode(at)).unwrap(),
                video_layers_at(&removed, TimeCode(at)).unwrap(),
                "video_layers_at must agree at frame {at}"
            );
        }

        // Sanity: the enabled original still resolves the effect.
        let on = visual_layers_at(&document, TimeCode(3)).unwrap();
        let TimelineVisualLayer::Video(layer) = &on[0] else {
            panic!("media clip must resolve to a video layer");
        };
        assert_eq!(layer.effects.len(), 1);
    }

    /// A keyframed `enabled` cuts at the key's first frame: the effect is
    /// present on every frame before the disabling key and absent from it on.
    #[test]
    fn keyframed_effect_enable_cuts_at_the_key_frame() {
        let mut document = fixture();
        let mut effect = brightness_effect(1, true);
        effect.enabled_curve = Some(hold_curve(&[(0, 1), (5, 0)]));
        document.tracks[0].clips[0].effects.push(effect);
        document.validate().unwrap();

        for at in 0..10 {
            let layers = visual_layers_at(&document, TimeCode(at)).unwrap();
            let TimelineVisualLayer::Video(layer) = &layers[0] else {
                panic!("media clip must resolve to a video layer at frame {at}");
            };
            assert_eq!(
                layer.effects.len(),
                usize::from(at < 5),
                "the effect must cut exactly at frame 5 (probed {at})"
            );
        }
    }

    /// §10 gate 6, GPU-free half: disabling a clip removes it from every
    /// layer resolution and silences it in the segments — byte-identical to
    /// the clip removed. The lavapipe half lives with the Part B goldens.
    #[test]
    fn disabled_clip_renders_through() {
        let mut document = fixture();
        document.tracks[0].clips[0]
            .effects
            .push(brightness_effect(1, true));
        document.validate().unwrap();

        let mut disabled = document.clone();
        disabled.tracks[0].clips[0].enabled = false;
        let mut removed = document.clone();
        removed.tracks[0].clips.remove(0);

        for at in [0, 3, 9, 15, 20] {
            assert_eq!(
                visual_layers_at(&disabled, TimeCode(at)).unwrap(),
                visual_layers_at(&removed, TimeCode(at)).unwrap(),
                "visual layers must match removal at frame {at}"
            );
            assert_eq!(
                video_layers_at(&disabled, TimeCode(at)).unwrap(),
                video_layers_at(&removed, TimeCode(at)).unwrap(),
                "video layers must match removal at frame {at}"
            );
            assert_eq!(
                timeline_source_at(&disabled, TimeCode(at)).unwrap(),
                timeline_source_at(&removed, TimeCode(at)).unwrap(),
                "source lookup must match removal at frame {at}"
            );
        }
        assert!(
            visual_layers_at(&disabled, TimeCode(3)).unwrap().is_empty(),
            "the disabled clip must leave a gap, not a layer"
        );
        // Clip 2 (frames 15+) still resolves through the disabled neighbour.
        assert_eq!(visual_layers_at(&disabled, TimeCode(15)).unwrap().len(), 1);

        let off_segments = timeline_audio_segments(&disabled, TimeCode(0)..TimeCode(25)).unwrap();
        let gone_segments = timeline_audio_segments(&removed, TimeCode(0)..TimeCode(25)).unwrap();
        assert_eq!(off_segments, gone_segments);
        assert!(
            off_segments.iter().all(|segment| segment.clip != ClipId(1)),
            "the disabled clip must contribute silence"
        );
        assert!(
            off_segments.iter().any(|segment| segment.clip == ClipId(2)),
            "the enabled clip must still contribute audio"
        );
    }

    /// A keyframed clip `enabled_curve` cuts layers at the key's first frame,
    /// in both directions.
    #[test]
    fn keyframed_clip_enable_cuts_layers_at_the_key_frame() {
        let mut document = fixture();
        document.tracks[0].clips[0].enabled_curve = Some(Box::new(hold_curve(&[(0, 1), (5, 0)])));
        document.validate().unwrap();

        for at in 0..10 {
            let layers = visual_layers_at(&document, TimeCode(at)).unwrap();
            assert_eq!(
                layers.len(),
                usize::from(at < 5),
                "the clip must cut exactly at frame 5 (probed {at})"
            );
            assert_eq!(
                timeline_source_at(&document, TimeCode(at))
                    .unwrap()
                    .is_some(),
                at < 5,
                "source lookup must cut with the clip (probed {at})"
            );
        }

        document.tracks[0].clips[0].enabled_curve = Some(Box::new(hold_curve(&[(0, 0), (5, 1)])));
        document.validate().unwrap();
        for at in 0..10 {
            assert_eq!(
                visual_layers_at(&document, TimeCode(at)).unwrap().len(),
                usize::from(at >= 5),
                "the clip must return exactly at frame 5 (probed {at})"
            );
        }
    }

    /// MO1 N4 G8 (R2 S3): the layer cut above, on a clip starting past
    /// zero — clip 2 at 15 with local keys [(0,1),(5,0)] cuts at project
    /// 20, not 5. Evaluating `is_enabled_at` at project time leaves no
    /// layers at 15..20 and the test reds.
    #[test]
    fn keyframed_clip_enable_cuts_offset_layers_at_the_local_key_frame() {
        let mut document = fixture();
        document.tracks[0].clips[1].enabled_curve = Some(Box::new(hold_curve(&[(0, 1), (5, 0)])));
        document.validate().unwrap();

        for at in 15..25 {
            let layers = visual_layers_at(&document, TimeCode(at)).unwrap();
            assert_eq!(
                layers.len(),
                usize::from(at < 20),
                "offset clip must cut at project 20 (probed {at})"
            );
            assert_eq!(
                timeline_source_at(&document, TimeCode(at))
                    .unwrap()
                    .is_some(),
                at < 20,
                "offset source lookup must cut with the clip (probed {at})"
            );
        }

        document.tracks[0].clips[1].enabled_curve = Some(Box::new(hold_curve(&[(0, 0), (5, 1)])));
        document.validate().unwrap();
        for at in 15..25 {
            assert_eq!(
                visual_layers_at(&document, TimeCode(at)).unwrap().len(),
                usize::from(at >= 20),
                "offset clip must return at project 20 (probed {at})"
            );
        }
    }

    /// MO1 N4 G8 (R2 S2): the audio run-split above, on a clip starting
    /// past zero — clip 2 at 15 with local keys [(0,1),(4,0),(7,1)]
    /// splits at project (15,19) and (22,25). Runs evaluated in project
    /// time never split (or split at the wrong frames) and the test reds.
    #[test]
    fn keyframed_clip_enable_splits_offset_audio_into_enabled_runs() {
        let mut document = fixture();
        document.tracks[0].clips[1].enabled_curve =
            Some(Box::new(hold_curve(&[(0, 1), (4, 0), (7, 1)])));
        document.validate().unwrap();

        let segments = timeline_audio_segments(&document, TimeCode(15)..TimeCode(25)).unwrap();
        let clip: Vec<_> = segments
            .iter()
            .filter(|segment| segment.clip == ClipId(2))
            .collect();
        assert_eq!(
            clip.iter()
                .map(|segment| (segment.project.start.0, segment.project.end.0))
                .collect::<Vec<_>>(),
            vec![(15, 19), (22, 25)],
            "local Hold 1->0->1 on a start-15 clip must cut at project 19 and 22"
        );
        // Same-rate mapping: source runs track the project runs off source 30.
        assert_eq!(
            clip.iter()
                .map(|segment| (segment.source.start.0, segment.source.end.0))
                .collect::<Vec<_>>(),
            vec![(30, 34), (37, 40)]
        );

        for at in 15..25 {
            let local = TimeCode(at - 15);
            let covered = segments.iter().any(|segment| {
                segment.clip == ClipId(2)
                    && segment.project.start.0 <= at
                    && at < segment.project.end.0
            });
            assert_eq!(
                covered,
                document.tracks[0].clips[1].is_enabled_at(local),
                "offset segment coverage must equal is_enabled_at(local) at frame {at}"
            );
        }
    }

    /// A keyframed clip `enabled_curve` splits audio into maximal enabled
    /// runs; every covered project frame is enabled at its clip-local frame
    /// and every uncovered one is not.
    #[test]
    fn keyframed_clip_enable_splits_audio_into_enabled_runs() {
        let mut document = fixture();
        document.tracks[0].clips[0].enabled_curve =
            Some(Box::new(hold_curve(&[(0, 1), (4, 0), (7, 1)])));
        document.validate().unwrap();

        let segments = timeline_audio_segments(&document, TimeCode(0)..TimeCode(10)).unwrap();
        let clip: Vec<_> = segments
            .iter()
            .filter(|segment| segment.clip == ClipId(1))
            .collect();
        assert_eq!(
            clip.iter()
                .map(|segment| (segment.project.start.0, segment.project.end.0))
                .collect::<Vec<_>>(),
            vec![(0, 4), (7, 10)],
            "Hold 1→0→1 must cut exactly at frames 4 and 7"
        );
        // Same-rate mapping: source runs track the project runs off source 10.
        assert_eq!(
            clip.iter()
                .map(|segment| (segment.source.start.0, segment.source.end.0))
                .collect::<Vec<_>>(),
            vec![(10, 14), (17, 20)]
        );

        // Frame-by-frame equivalence with `is_enabled_at`, whatever the
        // interpolation between the keys resolves to.
        for at in 0..10 {
            let local = TimeCode(at);
            let covered = segments.iter().any(|segment| {
                segment.clip == ClipId(1)
                    && segment.project.start.0 <= at
                    && at < segment.project.end.0
            });
            assert_eq!(
                covered,
                document.tracks[0].clips[0].is_enabled_at(local),
                "segment coverage must equal is_enabled_at at frame {at}"
            );
        }
    }

    /// An always-enabled curve resolves the identical single segment the
    /// curve-free path always produced.
    #[test]
    fn always_enabled_curve_matches_the_curve_free_segment() {
        let plain = fixture();
        let expected = timeline_audio_segments(&plain, TimeCode(0)..TimeCode(25)).unwrap();

        let mut document = fixture();
        document.tracks[0].clips[0].enabled_curve = Some(Box::new(hold_curve(&[(0, 1)])));
        document.tracks[0].clips[1].enabled_curve = Some(Box::new(hold_curve(&[(0, 1)])));
        document.validate().unwrap();
        let actual = timeline_audio_segments(&document, TimeCode(0)..TimeCode(25)).unwrap();
        assert_eq!(actual, expected);
    }

    /// MO2 R1–R4, R20, R21 (Part B1 replaces Part A's fail-closed seam):
    /// every MO2 layer resolves in both resolvers with its blend, its role,
    /// and the R21 geometry — entering/backdrop offsets and coverage at the
    /// exact midpoint of an odd duration, an invisible start, and the
    /// ordinary layer from `offset = d − 1` on.
    #[test]
    #[allow(clippy::float_cmp, clippy::too_many_lines)]
    fn mo2_layers_resolve_with_blend_role_and_geometry() {
        for mode in BlendMode::ALL {
            let mut document = fixture();
            document.tracks[0].clips[0].blend_mode = mode;
            let TimelineVisualLayer::Video(layer) =
                &visual_layers_at(&document, TimeCode(0)).unwrap()[0]
            else {
                panic!("a media clip resolves as video");
            };
            assert_eq!(layer.blend_mode, mode);
            assert_eq!(
                video_layers_at(&document, TimeCode(0)).unwrap()[0].blend_mode,
                mode
            );
        }
        // R21's table, in screen fractions (positive right/down).
        let directions = [
            ("left", [-1.0_f32, 0.0], true),
            ("right", [1.0, 0.0], false),
            ("up", [0.0, -1.0], true),
            ("down", [0.0, 1.0], false),
        ];
        for descriptor in &kinewright_core::TRANSITION_DESCRIPTORS[3..] {
            let mut document = fixture();
            document.tracks[0].clips[0].transition_in = Some(Transition {
                name: descriptor.name.into(),
                duration: TimeCode(5),
            });
            let (_, direction, below) = directions
                .iter()
                .find(|(suffix, _, _)| descriptor.name.ends_with(suffix))
                .copied()
                .unwrap();
            let kind = descriptor.name.split('_').next().unwrap();
            let at = |document: &Document, frame: i64| {
                video_layers_at(document, TimeCode(frame)).unwrap()[0].transition
            };
            for (frame, progress) in [(0_i64, 0.0_f32), (2, 0.5)] {
                let params = at(&document, frame);
                let coverage = params.coverage.expect("geometric coverage is active");
                assert_eq!(coverage.below_edge, below, "{}", descriptor.name);
                assert_eq!(
                    coverage.edge,
                    if below { progress } else { 1.0 - progress },
                    "{}",
                    descriptor.name
                );
                let entering = direction.map(|value| value * (1.0 - progress));
                assert_eq!(
                    params.offset,
                    if kind == "wipe" { [0.0; 2] } else { entering },
                    "{} at {frame}",
                    descriptor.name
                );
                let backdrop = direction.map(|value| -value * progress);
                assert_eq!(
                    params.backdrop,
                    (kind == "push").then_some(backdrop),
                    "{} at {frame}",
                    descriptor.name
                );
                assert_eq!(params.alpha, 1.0);
            }
            for frame in [4, 5] {
                let ordinary = at(&document, frame);
                assert_eq!(
                    ordinary,
                    TransitionRenderParams::default(),
                    "{}",
                    descriptor.name
                );
            }
            document.tracks[0].clips[0]
                .transition_in
                .as_mut()
                .unwrap()
                .duration = TimeCode(1);
            let identity = at(&document, 0);
            assert_eq!(
                identity,
                TransitionRenderParams::default(),
                "duration 1 is an identity"
            );
        }
        for (content, solid) in [
            (ClipContent::Adjustment, false),
            (
                ClipContent::Solid(kinewright_core::SolidColor { r: 1, g: 2, b: 3 }),
                true,
            ),
        ] {
            let mut document = fixture();
            let clip = &mut document.tracks[0].clips[0];
            clip.content = content;
            clip.source_range = TimeCode(0)..TimeCode(10);
            clip.blend_mode = BlendMode::Screen;
            document.validate().unwrap();
            let layers = visual_layers_at(&document, TimeCode(0)).unwrap();
            match (&layers[0], solid) {
                (TimelineVisualLayer::Solid(layer), true) => {
                    assert_eq!(
                        layer.color,
                        kinewright_core::SolidColor { r: 1, g: 2, b: 3 }
                    );
                    assert_eq!(layer.blend_mode, BlendMode::Screen);
                }
                (TimelineVisualLayer::Adjustment(layer), false) => {
                    assert_eq!(layer.clip, ClipId(1));
                    assert_eq!(layer.blend_mode, BlendMode::Screen);
                }
                (other, _) => panic!("unexpected layer {other:?}"),
            }
            // `video_layers_at` resolves media only.
            assert!(video_layers_at(&document, TimeCode(0)).unwrap().is_empty());
        }
    }

    /// MO2 review-1 S2 (option b): `video_layers_at` is media-only by its
    /// documented contract — a stack of media under a solid, an adjustment
    /// and a title resolves the media layer alone there, while
    /// `visual_layers_at` carries the whole rendered stack.
    #[test]
    fn video_layers_at_is_media_only_by_contract() {
        let mut document = fixture();
        let media = document.tracks[0].clips[0].clone();
        let generated = [
            ClipContent::Solid(kinewright_core::SolidColor { r: 9, g: 9, b: 9 }),
            ClipContent::Adjustment,
            ClipContent::Title(kinewright_core::Title::default()),
        ];
        for (index, content) in generated.into_iter().enumerate() {
            let mut clip = media.clone();
            clip.id = ClipId(100 + index as u64);
            clip.content = content;
            clip.source_range = TimeCode(0)..TimeCode(10);
            clip.link = None;
            document.tracks.push(Track {
                id: TrackId(100 + index as u64),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![clip],
            });
        }
        document.validate().unwrap();
        let media_only = video_layers_at(&document, TimeCode(0)).unwrap();
        assert_eq!(media_only.len(), 1);
        assert_eq!(media_only[0].source.clip, media.id);
        assert_eq!(visual_layers_at(&document, TimeCode(0)).unwrap().len(), 4);
    }

    /// MO2 R1/R2/R3: blend is inert on audio — segments are identical
    /// whatever the mode — and the generated kinds contribute no audio.
    #[test]
    fn mo2_blend_is_inert_on_audio_and_generated_kinds_are_silent() {
        let expected = timeline_audio_segments(&fixture(), TimeCode(0)..TimeCode(25)).unwrap();
        for mode in BlendMode::ALL {
            let mut document = fixture();
            document.tracks[0].clips[0].blend_mode = mode;
            document.tracks[0].clips[1].blend_mode = mode;
            let actual = timeline_audio_segments(&document, TimeCode(0)..TimeCode(25)).unwrap();
            assert_eq!(actual, expected, "{mode:?}");
        }
        let mut document = fixture();
        let clip = &mut document.tracks[0].clips[0];
        clip.content = ClipContent::Adjustment;
        clip.source_range = TimeCode(0)..TimeCode(10);
        document.validate().unwrap();
        let segments = timeline_audio_segments(&document, TimeCode(0)..TimeCode(25)).unwrap();
        assert!(segments.iter().all(|segment| segment.clip != ClipId(1)));
    }
}
