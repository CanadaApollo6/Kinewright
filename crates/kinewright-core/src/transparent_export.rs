//! One clip on its own, for an export that keeps its transparency: which clips
//! come along, and what the picture around it can no longer do to it.

use std::{collections::BTreeSet, ops::Range, sync::Arc};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    BlendMode, Clip, ClipContent, ClipId, Document, OpError, Rational, TimeCode, TrackId,
    TrackKind, TransitionShading, transition_descriptor,
};

/// Bits in each red, green, blue and alpha sample of the files.
pub const TRANSPARENT_EXPORT_BIT_DEPTH: u8 = 16;

/// The most clips one note names.
const NAMED_CLIPS: usize = 20;

/// A project cut down to one clip and what shapes it.
#[derive(Debug, Clone, PartialEq)]
pub struct IsolatedClip {
    /// The timeline the clip is on, without the other clips and without sound.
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
    AdjustmentsLeftOut { clips: Vec<ClipId> },
    /// The clip shapes these. The files hold its picture, not theirs. At most
    /// 20 are listed.
    ShapesOtherClips { clips: Vec<ClipId> },
}

impl IsolationNote {
    /// The note as a short line.
    #[must_use]
    pub fn text(&self) -> String {
        let names = |clips: &[ClipId]| {
            let ids: Vec<_> = clips.iter().map(ToString::to_string).collect();
            let (word, more) = (
                if clips.len() == 1 { "clip" } else { "clips" },
                if clips.len() == NAMED_CLIPS {
                    "…"
                } else {
                    ""
                },
            );
            format!("{word} {}{more}", ids.join(", "))
        };
        match self {
            Self::BlendModeLeftOut { blend_mode } => {
                let mode = format!("{blend_mode:?}").to_lowercase();
                format!("Blend mode not applied: {mode}")
            }
            Self::PushMovesClipOnly => "Push moves this clip only".to_owned(),
            Self::AdjustmentsLeftOut { clips } => {
                format!("Adjustments not applied: {}", names(clips))
            }
            Self::ShapesOtherClips { clips } => {
                format!("Own picture of the track matte for {}", names(clips))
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
    for track in 0..document.tracks.len() {
        let mut clips = std::mem::take(&mut document.tracks[track].clips);
        if shapes.contains(&document.tracks[track].id) {
            let mut kept = Vec::new();
            for other in clips {
                if meets(&document, &other, &range).map_err(project)? {
                    kept.push(other);
                }
            }
            clips = kept;
        } else {
            clips.retain(|other| other.id == id);
        }
        document.tracks[track].clips = clips;
    }
    document.audio_mix = crate::AudioMix::default();
    crate::composite::drop_missing_template_fields(&mut document);
    document.recompute_duration().map_err(project)?;
    document.validate().map_err(project)?;
    Ok(IsolatedClip {
        document: Arc::new(document),
        clip: id,
        range,
        notes,
    })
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
    adjustments.truncate(NAMED_CLIPS);
    shaped.truncate(NAMED_CLIPS);
    if !adjustments.is_empty() {
        notes.push(IsolationNote::AdjustmentsLeftOut { clips: adjustments });
    }
    if !shaped.is_empty() {
        notes.push(IsolationNote::ShapesOtherClips { clips: shaped });
    }
    Ok(notes)
}
