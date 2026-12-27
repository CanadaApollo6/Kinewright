//! One clip on its own, for an export that keeps its transparency: which clips
//! come along, and what the picture around it can no longer do to it.

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    sync::Arc,
};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    AudioMix, BlendMode, Clip, ClipContent, ClipId, CompositeId, Document, MediaCatalog, OpError,
    Rational, TimeCode, TrackId, TrackKind, TransitionShading, transition_descriptor,
};

/// Bits in each red, green, blue and alpha sample of the files.
pub const TRANSPARENT_EXPORT_BIT_DEPTH: u8 = 16;

/// The most clips one note names.
const NAMED_CLIPS: usize = 20;

/// A project cut down to one clip and what shapes it.
#[derive(Debug, Clone, PartialEq)]
pub struct IsolatedClip {
    /// The timeline the clip is on, as a main timeline, without the other clips
    /// and without sound. It keeps the project's whole media pool, so an export
    /// can stay away from where that media belongs.
    pub document: Arc<Document>,
    pub clip: ClipId,
    /// The clip's frames on that timeline.
    pub range: Range<TimeCode>,
    /// What the picture around the clip does that the export does not.
    pub notes: Vec<IsolationNote>,
}

/// A difference between the export and what the project shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum IsolationNote {
    /// The mode needs the picture below, so the files hold the clip as it is.
    BlendModeLeftOut { blend_mode: BlendMode },
    /// The transition moves the clip, and has no picture below to move.
    PushMovesClipOnly,
    /// Adjustment clips above it that are not applied. At most 20 are listed.
    AdjustmentsLeftOut {
        clips: Vec<ClipId>,
        /// There are more than the ones listed.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        more: bool,
    },
    /// The clip shapes these. The files hold its picture, not theirs. At most
    /// 20 are listed.
    ShapesOtherClips {
        clips: Vec<ClipId>,
        /// There are more than the ones listed.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        more: bool,
    },
}

impl IsolationNote {
    /// The note as a short line.
    #[must_use]
    pub fn text(&self) -> String {
        let names = |clips: &[ClipId], more: bool| {
            let ids: Vec<_> = clips.iter().map(ToString::to_string).collect();
            let word = if clips.len() == 1 { "clip" } else { "clips" };
            let more = if more { "…" } else { "" };
            format!("{word} {}{more}", ids.join(", "))
        };
        match self {
            Self::BlendModeLeftOut { blend_mode } => {
                let mode = format!("{blend_mode:?}").to_lowercase();
                format!("Blend mode not applied: {mode}")
            }
            Self::PushMovesClipOnly => "Push moves this clip only".to_owned(),
            Self::AdjustmentsLeftOut { clips, more } => {
                format!("Adjustments not applied: {}", names(clips, *more))
            }
            Self::ShapesOtherClips { clips, more } => {
                format!("Own picture of the track matte for {}", names(clips, *more))
            }
        }
    }
}

/// Why a clip cannot be exported with its transparency.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum IsolationError {
    #[error("Clip {0} is not in this project.")]
    NoSuchClip(ClipId),
    #[error("Clip {0} is on an audio track and has no picture.")]
    NoPicture(ClipId),
    #[error(
        "Clip {0} is an adjustment. It only changes the picture below it, so it has none of its own."
    )]
    Adjustment(ClipId),
    #[error("Clip {0} is off for its whole length.")]
    NeverShown(ClipId),
    #[error("Clip {clip} cannot be exported: {error}")]
    Project { clip: ClipId, error: Box<OpError> },
}

impl IsolationError {
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::NoSuchClip(_) => "transparent_export_no_such_clip",
            Self::NoPicture(_) => "transparent_export_no_picture",
            Self::Adjustment(_) => "transparent_export_adjustment",
            Self::NeverShown(_) => "transparent_export_clip_off",
            Self::Project { .. } => "transparent_export_invalid_project",
        }
    }
}

/// What a finished export wrote, read back from its files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TransparentExportReport {
    /// Files written, one for each project frame of the clip.
    pub frames: u64,
    pub width: u32,
    pub height: u32,
    pub fps: Rational,
    pub bit_depth: u8,
    /// Always `srgb`, which every file is tagged with.
    pub color: String,
    /// Always `straight`: colour is not multiplied by alpha.
    pub alpha: String,
    pub first_file: String,
    pub last_file: String,
    pub bytes: u64,
    /// Frames with nothing on them.
    pub empty_frames: u64,
    /// Frames where see-through pixels were brighter or more saturated than
    /// the files can hold, so they look duller there than in the project.
    pub clipped_frames: u64,
}

/// Cut `document` down to one clip, which may be inside any composite shot.
///
/// The clip keeps its track matte and everything that shapes it. All other
/// clips go, so a missing file elsewhere in the project does not matter.
///
/// # Errors
///
/// Refuses a clip that has no picture of its own, or never shows one.
pub fn isolate_clip(document: &Document, id: ClipId) -> Result<IsolatedClip, IsolationError> {
    let project = |error| IsolationError::Project {
        clip: id,
        error: Box::new(error),
    };
    let mut document = document
        .timeline_of_clip(id)
        .and_then(|timeline| document.opened_at(timeline))
        .ok_or(IsolationError::NoSuchClip(id))?;
    let (layer, clip) = (document.tracks.iter().enumerate())
        .find_map(|(layer, track)| {
            let clip = track.clips.iter().find(|clip| clip.id == id)?;
            Some((layer, clip.clone()))
        })
        .ok_or(IsolationError::NoSuchClip(id))?;
    if document.tracks[layer].kind != TrackKind::Video {
        return Err(IsolationError::NoPicture(id));
    }
    if matches!(clip.content, ClipContent::Adjustment) {
        return Err(IsolationError::Adjustment(id));
    }
    let range = clip.timeline_start..document.clip_end(&clip).map_err(project)?;
    let length = TimeCode(range.end.0 - range.start.0);
    if clip.enabled_runs(TimeCode::ZERO, length).is_empty() {
        return Err(IsolationError::NeverShown(id));
    }
    let notes = notes(&document, layer, &clip, &range).map_err(project)?;
    let shapes = shaping_tracks(&document, &clip, &range).map_err(project)?;
    let mut pictures = BTreeSet::from([id]);
    for track in &document.tracks {
        if shapes.contains(&track.id) {
            for other in &track.clips {
                if meets(&document, other, &range).map_err(project)? {
                    pictures.insert(other.id);
                }
            }
        }
    }
    let timeline = document.timeline();
    let layers = || {
        timeline
            .video_clips()
            .filter(|other| pictures.contains(&other.id))
    };
    let parents = crate::Parents::of(timeline, layers());
    let carriers: BTreeSet<_> = layers()
        .flat_map(|layer| parents.above(layer))
        .map(|parent| parent.id)
        .collect();
    for track in 0..document.tracks.len() {
        let mut kept = Vec::new();
        for other in std::mem::take(&mut document.tracks[track].clips) {
            if pictures.contains(&other.id) {
                kept.push(other);
            } else if carriers.contains(&other.id) {
                let length = document.clip_duration(&other).map_err(project)?;
                kept.push(motion_only(other, length));
            }
        }
        document.tracks[track].clips = kept;
    }
    let mut document = only_the_picture(document);
    document.recompute_duration().map_err(project)?;
    document.validate().map_err(project)?;
    Ok(IsolatedClip {
        document: Arc::new(document),
        clip: id,
        range,
        notes,
    })
}

/// A parent contributes a transform, even outside its own visible frames.
/// Keep its clock and ancestors without decoding its media or drawing its picture.
fn motion_only(parent: Clip, length: TimeCode) -> Clip {
    let mut carrier = Clip::showing(
        parent.id,
        ClipContent::Solid(crate::SolidColor::default()),
        TimeCode::ZERO..length,
        parent.timeline_start,
    );
    carrier.enabled = false;
    carrier.parent = parent.parent;
    carrier.effects = parent
        .effects
        .into_iter()
        .filter(|effect| effect.name == "transform")
        .collect();
    carrier
}

/// The open timeline of `project` as a project of its own, with what its
/// picture needs and nothing else.
///
/// Everything else in a project names clips, tracks or frames that may be gone
/// by now, and would then be refused. Every field is written out, without
/// `..`, so a new one does not compile until someone decides which it is.
fn only_the_picture(project: Document) -> Document {
    let shots = shots_shown(&project);
    let mut composites = project.composites;
    composites.retain(|shot| shots.contains(&shot.id));
    Document {
        tracks: project.tracks,
        media_pool: project.media_pool,
        // Media that was never here is refused without the import it came from.
        imported_from: project.imported_from,
        color_context: project.color_context,
        lut_assets: project.lut_assets,
        model_assets: project.model_assets,
        blender_scenes: Vec::new(),
        composites,
        fps: project.fps,
        resolution: project.resolution,
        duration: project.duration,
        // The motion a clip follows is on the clip, as keys of its own.
        motion_tracks: BTreeMap::new(),
        markers: Vec::new(),
        catalog: MediaCatalog::default(),
        audio_mix: AudioMix::default(),
        investigator: None,
        opened: None,
    }
}

/// The shots the open timeline shows, directly or inside one another.
fn shots_shown(document: &Document) -> BTreeSet<CompositeId> {
    // Retained shots must still resolve every reference on their audio tracks.
    let clips = document
        .dependency_tracks(crate::composite::ScreenTracks::All)
        .into_iter();
    clips
        .flat_map(|track| &track.clips)
        .filter_map(|clip| clip.content.pictured_shot())
        .collect()
}

fn meets(document: &Document, clip: &Clip, range: &Range<TimeCode>) -> Result<bool, OpError> {
    Ok(clip.timeline_start < range.end && range.start < document.clip_end(clip)?)
}

/// The tracks that shape `clip` during `range`, directly or through one another.
fn shaping_tracks(
    document: &Document,
    clip: &Clip,
    range: &Range<TimeCode>,
) -> Result<BTreeSet<TrackId>, OpError> {
    let mut found = BTreeSet::new();
    let mut next: Vec<TrackId> = clip.matte_track().into_iter().collect();
    while let Some(id) = next.pop() {
        if !found.insert(id) {
            continue;
        }
        for track in document.tracks.iter().filter(|track| track.id == id) {
            for other in &track.clips {
                if meets(document, other, range)? {
                    next.extend(other.matte_track());
                }
            }
        }
    }
    Ok(found)
}

fn notes(
    document: &Document,
    layer: usize,
    clip: &Clip,
    range: &Range<TimeCode>,
) -> Result<Vec<IsolationNote>, OpError> {
    let mut notes = Vec::new();
    if !clip.blend_mode.is_normal() {
        notes.push(IsolationNote::BlendModeLeftOut {
            blend_mode: clip.blend_mode,
        });
    }
    let pushes = clip.transition_in.as_ref().is_some_and(|transition| {
        transition.duration.0 > 1
            && transition_descriptor(&transition.name).is_some_and(|descriptor| {
                matches!(descriptor.shading, TransitionShading::Push { .. })
            })
    });
    if pushes {
        notes.push(IsolationNote::PushMovesClipOnly);
    }
    let shown =
        |other: &Clip| -> Result<bool, OpError> {
            let length = document.clip_duration(other)?;
            Ok(meets(document, other, range)?
                && !other.enabled_runs(TimeCode::ZERO, length).is_empty())
        };
    let own_track = document.tracks[layer].id;
    let (mut adjustments, mut shaped) = (Vec::new(), Vec::new());
    for (index, track) in document.tracks.iter().enumerate() {
        for other in &track.clips {
            let above = index > layer && matches!(other.content, ClipContent::Adjustment);
            let uses = other.matte_track() == Some(own_track);
            if (above || uses) && shown(other)? {
                if above {
                    adjustments.push(other.id);
                }
                if uses {
                    shaped.push(other.id);
                }
            }
        }
    }
    if !adjustments.is_empty() {
        let (clips, more) = named(adjustments);
        notes.push(IsolationNote::AdjustmentsLeftOut { clips, more });
    }
    if !shaped.is_empty() {
        let (clips, more) = named(shaped);
        notes.push(IsolationNote::ShapesOtherClips { clips, more });
    }
    Ok(notes)
}

/// The clips a note lists, and whether there are more.
fn named(mut clips: Vec<ClipId>) -> (Vec<ClipId>, bool) {
    let more = clips.len() > NAMED_CLIPS;
    clips.truncate(NAMED_CLIPS);
    (clips, more)
}
