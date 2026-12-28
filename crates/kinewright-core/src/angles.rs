//! Cutting by hand between the synced cameras of a sync group.
//!
//! Nothing about a multicam edit is stored beyond the sync group itself. Which
//! camera is showing, and where the others are in their recordings, is read
//! from the clips on the timeline every time, so a shot that was cut here is an
//! ordinary clip that can be rolled, trimmed or deleted like any other.
//!
//! The sound under the pictures is the clock. A picture's in point is a whole
//! source frame, so when a camera and the project run at different rates it
//! only says where the group is to the nearest frame. Reading the position back
//! from picture after picture would let that rounding pile up. The sound is
//! never cut, so measuring from it keeps the hundredth cut as true as the first.

use std::ops::Range;

use serde::Serialize;
use thiserror::Error;

use crate::{
    AssetId, Clip, ClipId, Document, FrameRounding, LinkId, MAIN_TIMELINE, MediaAsset, MediaKind,
    OpError, Operation, Rational, SyncGroup, SyncGroupId, SyncGroupMember, ThreePointMode,
    TimeCode, Track, TrackId, TrackKind, map_frames, map_frames_with_rounding,
    map_project_duration_to_source, operation::find_source_boundary,
};

/// One camera of a synced set, as it stands at one frame of the timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Angle {
    /// Counted from 1 over the group's cameras, in the group's order.
    pub number: usize,
    pub name: String,
    pub asset: AssetId,
    /// The timeline frames this camera recorded.
    pub covers: Range<TimeCode>,
    /// The source frame at the asked position, or `None` in a gap.
    pub source_at: Option<TimeCode>,
    /// Whether the timeline shows this camera at the asked position.
    pub showing: bool,
}

/// The synced set under one frame of the timeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AnglesAt {
    pub group: SyncGroupId,
    pub at: TimeCode,
    /// The video track that shows the cameras.
    pub track: TrackId,
    /// The shot under the position, or `None` where only the sound plays.
    pub shot: Option<ClipId>,
    pub angles: Vec<Angle>,
    /// The timeline frames the shot covers, or the empty stretch to fill.
    #[serde(skip)]
    space: Range<TimeCode>,
}

impl AnglesAt {
    /// The camera with this name, or with this number when no name matches.
    ///
    /// # Errors
    /// Returns an error when nothing matches or two cameras share the name.
    pub fn find(&self, wanted: &str) -> Result<&Angle, AngleError> {
        let key = wanted.trim().to_lowercase();
        let mut named = self
            .angles
            .iter()
            .filter(|angle| angle.name.trim().to_lowercase() == key);
        match (named.next(), named.next()) {
            (Some(angle), None) => Ok(angle),
            (Some(_), Some(_)) => Err(AngleError::AmbiguousAngle(wanted.to_owned())),
            (None, _) => key
                .parse::<usize>()
                .ok()
                .and_then(|number| self.angles.iter().find(|angle| angle.number == number))
                .ok_or_else(|| AngleError::UnknownAngle(wanted.to_owned())),
        }
    }
}

/// How much of the timeline a switch changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AngleChange {
    /// Cut at the position and show the camera from there to the next cut.
    CutHere,
    /// Show the camera for the whole shot under the position, adding no cut.
    WholeShot,
}

/// One planned switch. The operations apply in order as one batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AngleSwitch {
    pub angle: String,
    pub asset: AssetId,
    /// The clip that shows the camera once the operations are applied.
    pub clip: ClipId,
    pub requested_at: TimeCode,
    pub start: TimeCode,
    pub end: TimeCode,
    pub source_in: TimeCode,
    /// What the switch did beyond the request.
    pub notes: Vec<String>,
    #[serde(skip)]
    pub operations: Vec<Operation>,
}

/// One switch asked for in a prepared list of cuts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AngleCut {
    pub at: TimeCode,
    /// A camera's name, or its number.
    pub angle: String,
    pub change: AngleChange,
}

/// A list of switches planned against one state of the project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AngleCutPlan {
    pub switches: Vec<AngleSwitch>,
    /// Requests that were already true, by their place in the list.
    pub already_showing: Vec<usize>,
    #[serde(skip)]
    pub operations: Vec<Operation>,
}

/// Why a camera could not be shown.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AngleError {
    #[error("there are no synced cameras at frame {0}")]
    NoSyncedCameras(TimeCode),
    #[error("sync group {0} does not exist")]
    MissingGroup(SyncGroupId),
    #[error("asset {0} is not a camera of this sync group")]
    NotACamera(AssetId),
    #[error("asset {0} is not a member of this sync group with sound")]
    NotAMicrophone(AssetId),
    #[error("no camera is called {0:?}")]
    UnknownAngle(String),
    #[error("more than one camera is called {0:?}")]
    AmbiguousAngle(String),
    #[error("{0:?} is already showing")]
    AlreadyShowing(String),
    #[error("{name:?} has no picture at frame {at}: it recorded frames {start} to {end}")]
    Gap {
        name: String,
        at: TimeCode,
        start: TimeCode,
        end: TimeCode,
    },
    #[error("{name:?} recorded frames {start} to {end}, which is not the whole shot")]
    ShotNotCovered {
        name: String,
        start: TimeCode,
        end: TimeCode,
    },
    #[error("no camera is showing at frame {0}, so there is no shot to change")]
    NoShot(TimeCode),
    #[error("another clip is on the cameras' track at frame {0}")]
    TrackOccupied(TimeCode),
    #[error(
        "this shot plays its camera's own sound, which a switch would change; put the sound on an audio track first"
    )]
    PlaysItsOwnSound,
    #[error("a transition is running at frame {0}; cut after it ends")]
    InsideTransition(TimeCode),
    #[error("{0:?} has no whole frames that fill this shot exactly at its frame rate")]
    FrameRate(String),
    #[error("the switch does not fit the timeline: {0}")]
    NotApplicable(String),
}

impl From<OpError> for AngleError {
    fn from(error: OpError) -> Self {
        Self::NotApplicable(error.to_string())
    }
}

/// The synced cameras under `at` on the open timeline, or `None` when neither a
/// shot nor the sound of a synced set is there.
#[must_use]
pub fn angles_at(document: &Document, at: TimeCode) -> Option<AnglesAt> {
    if document.catalog.sync_groups.is_empty() || at < TimeCode::ZERO {
        return None;
    }
    let place = shown_at(document, at).or_else(|| heard_at(document, at))?;
    let angles = place
        .group
        .members
        .iter()
        .filter_map(|member| Some((member, camera(document, member.asset)?)))
        .enumerate()
        .filter_map(|(index, (member, asset))| {
            let start = place.origin.checked_add(offset(document, member)?)?;
            let length = map_frames(asset.duration, asset.fps, document.fps).ok()?;
            let covers = TimeCode(start)..TimeCode(start.checked_add(length.0)?);
            Some(Angle {
                number: index + 1,
                name: member.angle_name.clone(),
                asset: asset.id,
                source_at: covers
                    .contains(&at)
                    .then(|| source_frame(document, asset, at.0 - start))
                    .flatten(),
                covers,
                showing: place.shot.is_some_and(|clip| clip.asset == asset.id),
            })
        })
        .collect();
    Some(AnglesAt {
        group: place.group.id,
        at,
        track: place.track,
        shot: place.shot.map(|clip| clip.id),
        angles,
        space: place.space,
    })
}

/// Plan one switch to the camera with this number.
///
/// The operations keep the shot's effects, their keys and the transition into
/// it, and never touch a clip on an audio track. Nothing is applied.
///
/// # Errors
/// Returns an error when the camera did not record this moment, is already
/// showing, or the edit cannot be made exactly.
pub fn plan_angle_switch(
    document: &Document,
    at: TimeCode,
    number: usize,
    change: AngleChange,
) -> Result<AngleSwitch, AngleError> {
    let here = angles_at(document, at).ok_or(AngleError::NoSyncedCameras(at))?;
    let angle = here
        .angles
        .iter()
        .find(|angle| angle.number == number)
        .ok_or_else(|| AngleError::UnknownAngle(number.to_string()))?;
    if angle.showing {
        return Err(AngleError::AlreadyShowing(angle.name.clone()));
    }
    if !angle.covers.contains(&at) {
        return Err(AngleError::Gap {
            name: angle.name.clone(),
            at,
            start: angle.covers.start,
            end: angle.covers.end,
        });
    }
    match here.shot {
        Some(shot) => {
            let shot = document.clip(shot).ok_or(OpError::MissingClip(shot))?;
            replace_shot(document, &here, angle, shot, change)
        }
        None if change == AngleChange::WholeShot => Err(AngleError::NoShot(at)),
        None => fill_gap(document, &here, angle),
    }
}

/// Plan a list of switches, each made on the result of the ones before it.
///
/// # Errors
/// Returns the place in the list of the first switch that cannot be made.
pub fn plan_angle_cuts(
    document: &Document,
    cuts: &[AngleCut],
) -> Result<AngleCutPlan, (usize, AngleError)> {
    let mut working = document.clone();
    let mut plan = AngleCutPlan {
        switches: Vec::new(),
        already_showing: Vec::new(),
        operations: Vec::new(),
    };
    for (index, cut) in cuts.iter().enumerate() {
        let number = angles_at(&working, cut.at)
            .ok_or(AngleError::NoSyncedCameras(cut.at))
            .and_then(|here| here.find(&cut.angle).map(|angle| angle.number))
            .map_err(|error| (index, error))?;
        match plan_angle_switch(&working, cut.at, number, cut.change) {
            Ok(switch) => {
                for operation in &switch.operations {
                    operation
                        .apply(&mut working)
                        .map_err(|error| (index, error.into()))?;
                }
                plan.operations.extend(switch.operations.iter().cloned());
                plan.switches.push(switch);
            }
            Err(AngleError::AlreadyShowing(_)) => plan.already_showing.push(index),
            Err(error) => return Err((index, error)),
        }
    }
    Ok(plan)
}

/// The operations that put a synced set on the timeline: one camera's picture
/// on a video track and one member's sound, whole, on an audio track. The
/// earlier of the two starts at `at`.
///
/// They are not linked. The sound is meant to run on under cuts, and an edit to
/// a linked picture would carry it along.
///
/// # Errors
/// Returns an error when the group, camera or microphone is not there, or the
/// tracks are taken.
pub fn place_synced_set(
    document: &Document,
    group: SyncGroupId,
    picture: AssetId,
    sound: AssetId,
    at: TimeCode,
) -> Result<Vec<Operation>, AngleError> {
    let group = document
        .catalog
        .sync_groups
        .iter()
        .find(|candidate| candidate.id == group)
        .ok_or(AngleError::MissingGroup(group))?;
    let (picture_from, camera) = member(group, picture)
        .and_then(|member| Some((offset(document, member)?, camera(document, member.asset)?)))
        .ok_or(AngleError::NotACamera(picture))?;
    let (sound_from, microphone) = member(group, sound)
        .and_then(|member| Some((offset(document, member)?, document.asset(member.asset)?)))
        .filter(|(_, asset)| asset.kind.supports(TrackKind::Audio))
        .ok_or(AngleError::NotAMicrophone(sound))?;
    let earliest = picture_from.min(sound_from);
    let start = |from: i64| {
        from.checked_sub(earliest)
            .and_then(|into| at.checked_add(TimeCode(into)))
            .ok_or(OpError::TimeOverflow)
    };
    let mut working = document.clone();
    let mut operations = Vec::new();
    let mut tracks = [TrackKind::Video, TrackKind::Audio].map(|kind| (kind, None));
    for (kind, id) in &mut tracks {
        let found = working.tracks.iter().find(|track| track.kind == *kind);
        *id = Some(if let Some(track) = found {
            track.id
        } else {
            let track = working.next_track_id()?;
            let add = Operation::AddTrack {
                track: Track {
                    id: track,
                    kind: *kind,
                    name: None,
                    sync_lock: true,
                    clips: Vec::new(),
                },
            };
            add.apply(&mut working)?;
            operations.push(add);
            track
        });
    }
    let [(_, video_track), (_, audio_track)] = tracks;
    let place =
        |asset: &MediaAsset, at, video_track, audio_track| Operation::PatchedThreePointEdit {
            asset: asset.id,
            source_in: Some(TimeCode::ZERO),
            source_out: Some(asset.duration),
            timeline_in: Some(at),
            timeline_out: None,
            mode: ThreePointMode::Overwrite,
            video_track,
            audio_track,
        };
    for step in [
        place(camera, start(picture_from)?, video_track, None),
        place(microphone, start(sound_from)?, None, audio_track),
    ] {
        step.apply(&mut working)?;
        operations.push(step);
    }
    Ok(operations)
}

struct Place<'a> {
    group: &'a SyncGroup,
    track: TrackId,
    shot: Option<&'a Clip>,
    /// The timeline frame where the group's own frame 0 falls.
    origin: i64,
    space: Range<TimeCode>,
}

/// The topmost synced camera on a video track at `at`.
fn shown_at(document: &Document, at: TimeCode) -> Option<Place<'_>> {
    document
        .tracks
        .iter()
        .rev()
        .filter(|track| track.kind == TrackKind::Video)
        .find_map(|track| {
            let (clip, space) = clip_at(document, track, at)?;
            if !clip.enabled {
                return None;
            }
            camera(document, clip.asset)?;
            let mut groups = document
                .catalog
                .sync_groups
                .iter()
                .rev()
                .filter_map(|group| Some((group, origin(document, group, clip)?)))
                .map(|(group, own)| (group, own, sound_origin(document, group, clip, own, at)));
            // Two sets can share a camera. The one whose sound is playing is
            // the one being cut, and otherwise the one saved last.
            let first = groups.next()?;
            let (group, own, sound) = if first.2.is_some() {
                first
            } else {
                groups
                    .find(|(_, _, sound)| sound.is_some())
                    .unwrap_or(first)
            };
            Some(Place {
                group,
                track: track.id,
                shot: Some(clip),
                origin: sound.unwrap_or(own),
                space,
            })
        })
}

/// A synced set whose sound plays at `at` while none of its cameras shows.
fn heard_at(document: &Document, at: TimeCode) -> Option<Place<'_>> {
    let (group, origin, heard) = document
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Audio)
        .filter_map(|track| clip_at(document, track, at))
        .find_map(|(clip, heard)| {
            document.catalog.sync_groups.iter().rev().find_map(|group| {
                let has_camera = group
                    .members
                    .iter()
                    .any(|member| camera(document, member.asset).is_some());
                let origin = origin(document, group, clip).filter(|_| has_camera)?;
                Some((group, origin, heard.clone()))
            })
        })?;
    let mut video = document
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Video);
    let track = video
        .clone()
        .rev()
        .find(|track| {
            track
                .clips
                .iter()
                .any(|clip| self::origin(document, group, clip).is_some())
        })
        .or_else(|| video.next())?;
    let mut space = heard;
    for clip in &track.clips {
        let end = clip.timeline_start.0 + document.clip_duration(clip).ok()?.0;
        if end <= at.0 {
            space.start = space.start.max(TimeCode(end));
        } else if clip.timeline_start > at {
            space.end = space.end.min(clip.timeline_start);
        } else {
            space = at..at;
        }
    }
    Some(Place {
        group,
        track: track.id,
        shot: None,
        origin,
        space,
    })
}

fn clip_at<'a>(
    document: &Document,
    track: &'a Track,
    at: TimeCode,
) -> Option<(&'a Clip, Range<TimeCode>)> {
    track.clips.iter().find_map(|clip| {
        if clip.timeline_start > at {
            return None;
        }
        let end = clip
            .timeline_start
            .checked_add(document.clip_duration(clip).ok()?)?;
        (at < end).then_some((clip, clip.timeline_start..end))
    })
}

fn member(group: &SyncGroup, asset: AssetId) -> Option<&SyncGroupMember> {
    group.members.iter().find(|member| member.asset == asset)
}

/// Sync offsets use the main timeline's frames even inside an open shot.
fn sync_rate(document: &Document) -> Option<Rational> {
    document
        .timelines()
        .find(|timeline| timeline.id == MAIN_TIMELINE)
        .map(|main| main.fps)
}

/// Where a recording starts in the group, in frames of the open timeline.
fn offset(document: &Document, member: &SyncGroupMember) -> Option<i64> {
    if document.timeline_id() == MAIN_TIMELINE {
        return Some(member.offset.0);
    }
    let length = TimeCode(member.offset.0.checked_abs()?);
    let mapped = map_frames(length, sync_rate(document)?, document.fps).ok()?;
    Some(mapped.0 * member.offset.0.signum())
}

fn camera(document: &Document, asset: AssetId) -> Option<&MediaAsset> {
    document
        .asset(asset)
        .filter(|asset| matches!(asset.kind, MediaKind::Video | MediaKind::AudioVideo))
}

/// Evidence from the picture clocks alone, independent of the audio edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PictureTiming {
    /// A positive step goes back in recording time, a negative one skips ahead.
    /// Both the step and the group's offsets are in open timeline frames.
    Measured {
        step_back_frames: i64,
        /// None for two shots of the same recording.
        sync_group: Option<SyncGroupId>,
        rate_conversion: bool,
    },
    NoSharedGroup,
    MultipleGroups,
    Unavailable,
}

/// Compare the recording times implied by two placements. Different rates
/// can round the in points. This does not establish which images were shown.
#[must_use]
pub fn picture_timing(document: &Document, left: &Clip, right: &Clip) -> PictureTiming {
    let (Some(a), Some(b)) = (camera(document, left.asset), camera(document, right.asset)) else {
        return PictureTiming::Unavailable;
    };
    if !has_recording_clock(left) || !has_recording_clock(right) {
        return PictureTiming::Unavailable;
    }
    let group = if a.id == b.id {
        None
    } else {
        let mut common = document
            .catalog
            .sync_groups
            .iter()
            .filter(|group| member(group, a.id).is_some() && member(group, b.id).is_some());
        let Some(first) = common.next() else {
            return PictureTiming::NoSharedGroup;
        };
        if common.next().is_some() {
            return PictureTiming::MultipleGroups;
        }
        Some(first)
    };
    let at = |clip: &Clip| match group {
        Some(group) => origin(document, group, clip),
        None => recording_origin(document, clip),
    };
    match at(right).zip(at(left)).and_then(|(r, l)| r.checked_sub(l)) {
        Some(step_back_frames) => PictureTiming::Measured {
            step_back_frames,
            sync_group: group.map(|group| group.id),
            rate_conversion: a.fps != document.fps
                || b.fps != document.fps
                || (group.is_some() && sync_rate(document) != Some(document.fps)),
        },
        None => PictureTiming::Unavailable,
    }
}

/// Where the group's frame 0 falls on the timeline, going by one of its clips.
/// A clip at another speed keeps no steady place in the group.
fn origin(document: &Document, group: &SyncGroup, clip: &Clip) -> Option<i64> {
    let offset = offset(document, member(group, clip.asset)?)?;
    recording_origin(document, clip)?.checked_sub(offset)
}

fn has_recording_clock(clip: &Clip) -> bool {
    clip.content.is_media() && clip.plays_in_real_time()
}

fn recording_origin(document: &Document, clip: &Clip) -> Option<i64> {
    if !has_recording_clock(clip) {
        return None;
    }
    let asset = document.asset(clip.asset)?;
    let into = map_frames(clip.source_range.start, asset.fps, document.fps).ok()?;
    clip.timeline_start.0.checked_sub(into.0)
}

/// The origin by the sound playing under `shown`, when the two agree to within
/// the shown camera's frame. Sound from another part of the set, or a shot
/// slipped on purpose, is further off, and then the picture speaks for itself.
fn sound_origin(
    document: &Document,
    group: &SyncGroup,
    shown: &Clip,
    own: i64,
    at: TimeCode,
) -> Option<i64> {
    let rounding = frames_per_source_frame(document, document.asset(shown.asset)?.fps) + 1;
    document
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Audio)
        .filter_map(|track| clip_at(document, track, at))
        .filter_map(|(clip, _)| origin(document, group, clip))
        .filter(|origin| origin.abs_diff(own) <= rounding)
        .min_by_key(|origin| origin.abs_diff(own))
}

/// Timeline frames that one source frame lasts, rounded up.
fn frames_per_source_frame(document: &Document, source: Rational) -> u64 {
    map_frames_with_rounding(TimeCode(1), source, document.fps, FrameRounding::Ceil)
        .map_or(1, |frames| frames.0.unsigned_abs())
}

fn source_frame(document: &Document, asset: &MediaAsset, into: i64) -> Option<TimeCode> {
    let frame = map_frames_with_rounding(
        TimeCode(into),
        document.fps,
        asset.fps,
        FrameRounding::Floor,
    )
    .ok()?;
    Some(TimeCode(frame.0.min(asset.duration.0 - 1)))
}

/// The source range of a camera that fills `shot` exactly, starting within one
/// source frame of the true position. `None` when its rate allows no such range.
fn source_for(
    document: &Document,
    angle: &Angle,
    shot: &Range<TimeCode>,
) -> Option<Range<TimeCode>> {
    let asset = document.asset(angle.asset)?;
    let into = shot.start.checked_sub(angle.covers.start)?;
    let length = shot.end.checked_sub(shot.start)?;
    let before =
        map_frames_with_rounding(into, document.fps, asset.fps, FrameRounding::Floor).ok()?;
    let mut starts = [before, TimeCode(before.0 + 1)];
    // A start that maps back to the very frame asked for keeps later cuts on
    // the same grid, so it goes first.
    starts.sort_by_key(|start| {
        !map_frames(*start, asset.fps, document.fps).is_ok_and(|mapped| mapped == into)
    });
    starts.into_iter().find_map(|start| {
        let end = map_project_duration_to_source(start, length, asset.fps, document.fps).ok()?;
        (end <= asset.duration).then_some(start..end)
    })
}

/// `at` and the frames around it, nearest first.
fn nearby(at: TimeCode, reach: i64) -> impl Iterator<Item = TimeCode> {
    std::iter::once(at)
        .chain((1..=reach).flat_map(move |step| [TimeCode(at.0 + step), TimeCode(at.0 - step)]))
}

fn replace_shot(
    document: &Document,
    here: &AnglesAt,
    angle: &Angle,
    shot: &Clip,
    change: AngleChange,
) -> Result<AngleSwitch, AngleError> {
    let own_sound = document.clip_plays_media(shot) && document.track_audible(here.track);
    if own_sound {
        return Err(AngleError::PlaysItsOwnSound);
    }
    let span = here.space.clone();
    let arrived = arrived(here, shot);
    if change == AngleChange::CutHere && span.start < here.at && here.at < arrived {
        return Err(AngleError::InsideTransition(here.at));
    }
    let (range, source) = fit_shot(document, here, angle, shot, change)?;
    if span.start < range.start && range.start < arrived {
        return Err(AngleError::InsideTransition(range.start));
    }

    let mut edit = Edit::new(document);
    let mut notes = Vec::new();
    if let Some(link) = shot.link
        && plays_beside(document, link)
    {
        edit.step(Operation::UnlinkClips {
            clips: vec![shot.id],
        })?;
        notes.push("Picture unlinked from its sound.".into());
    }
    if range.end < span.end {
        edit.step(Operation::SplitClip {
            clip: shot.id,
            at: range.end,
        })?;
        notes.push(format!("{} ends before the next cut.", angle.name));
    }
    let mut clip = shot.id;
    if range.start > span.start {
        clip = edit.working.next_clip_id()?;
        edit.step(Operation::SplitClip {
            clip: shot.id,
            at: range.start,
        })?;
        note_move(&mut notes, here.at, range.start);
    }
    edit.step(Operation::ReplaceClip {
        clip,
        asset: angle.asset,
        source: source.clone(),
    })?;
    if follows_picture(document, shot.id) {
        notes.push("A motion track still follows the camera before.".into());
    }
    Ok(edit.finish(here.at, angle, clip, range, source.start, notes))
}

/// Where the transition into `shot` has ended.
fn arrived(here: &AnglesAt, shot: &Clip) -> TimeCode {
    let arriving = shot.transition_in.as_ref();
    let length = arriving.map_or(0, |transition| transition.duration.0);
    TimeCode(here.space.start.0 + length)
}

/// The stretch of `shot` the camera takes over, as near the asked frame as
/// both cameras' rates allow, and the source frames that fill it.
fn fit_shot(
    document: &Document,
    here: &AnglesAt,
    angle: &Angle,
    shot: &Clip,
    change: AngleChange,
) -> Result<(Range<TimeCode>, Range<TimeCode>), AngleError> {
    let span = here.space.clone();
    let rate = |id: AssetId| {
        let asset = document.asset(id).ok_or(OpError::MissingAsset(id))?;
        Ok::<_, OpError>(asset.fps)
    };
    let (old, new) = (rate(shot.asset)?, rate(angle.asset)?);
    let slowest =
        frames_per_source_frame(document, old).max(frames_per_source_frame(document, new));
    let reach = i64::try_from(slowest).unwrap_or(1);
    let can_split = |at: TimeCode| {
        find_source_boundary(
            shot.source_range.clone(),
            TimeCode(at.0 - span.start.0),
            old,
            document.fps,
        )
        .is_some()
    };
    let starts = if change == AngleChange::WholeShot {
        vec![span.start]
    } else {
        // The shot's own start needs no split, but a cut asked for after it must
        // not turn into a change of the whole shot. Nor may one past the
        // transition move back into it.
        let first = if here.at == span.start {
            span.start
        } else {
            arrived(here, shot).max(TimeCode(span.start.0 + 1))
        };
        let splits = |at: TimeCode| first <= at && (at == span.start || can_split(at));
        nearby(here.at, reach)
            .filter(|at| *at < span.end && angle.covers.contains(at) && splits(*at))
            .collect()
    };
    let ends = if angle.covers.end >= span.end {
        vec![span.end]
    } else {
        (0..=reach)
            .map(|back| TimeCode(angle.covers.end.0 - back))
            .filter(|at| span.start < *at && can_split(*at))
            .collect()
    };
    if change == AngleChange::WholeShot
        && (angle.covers.start > span.start || angle.covers.end < span.end)
    {
        return Err(AngleError::ShotNotCovered {
            name: angle.name.clone(),
            start: angle.covers.start,
            end: angle.covers.end,
        });
    }
    starts
        .iter()
        .flat_map(|start| ends.iter().map(move |end| *start..*end))
        .filter(|range| range.start < range.end)
        .find_map(|range| {
            let source = source_for(document, angle, &range)?;
            Some((range, source))
        })
        .ok_or_else(|| AngleError::FrameRate(angle.name.clone()))
}

fn fill_gap(
    document: &Document,
    here: &AnglesAt,
    angle: &Angle,
) -> Result<AngleSwitch, AngleError> {
    if here.space.is_empty() {
        return Err(AngleError::TrackOccupied(here.at));
    }
    let asset = document
        .asset(angle.asset)
        .ok_or(OpError::MissingAsset(angle.asset))?;
    let reach = i64::try_from(frames_per_source_frame(document, asset.fps)).unwrap_or(1);
    let space = here.space.start.max(angle.covers.start)..here.space.end.min(angle.covers.end);
    let ends: Vec<_> = (0..=reach)
        .map(|back| TimeCode(space.end.0 - back))
        .collect();
    let (range, source) = nearby(here.at, reach)
        .filter(|start| space.contains(start))
        .flat_map(|start| ends.iter().map(move |end| start..*end))
        .filter(|range| range.start < range.end)
        .find_map(|range| {
            let source = source_for(document, angle, &range)?;
            Some((range, source))
        })
        .ok_or_else(|| AngleError::FrameRate(angle.name.clone()))?;
    let mut edit = Edit::new(document);
    let clip = edit.working.next_clip_id()?;
    edit.step(Operation::PatchedThreePointEdit {
        asset: angle.asset,
        source_in: Some(source.start),
        source_out: Some(source.end),
        timeline_in: Some(range.start),
        timeline_out: None,
        mode: ThreePointMode::Overwrite,
        video_track: Some(here.track),
        audio_track: None,
    })?;
    let mut notes = Vec::new();
    note_move(&mut notes, here.at, range.start);
    Ok(edit.finish(here.at, angle, clip, range, source.start, notes))
}

/// Operations gathered while a copy of the project shows what each one leaves.
struct Edit {
    working: Document,
    operations: Vec<Operation>,
}

impl Edit {
    fn new(document: &Document) -> Self {
        Self {
            working: document.clone(),
            operations: Vec::new(),
        }
    }

    fn step(&mut self, operation: Operation) -> Result<(), AngleError> {
        operation.apply(&mut self.working)?;
        self.operations.push(operation);
        Ok(())
    }

    fn finish(
        self,
        requested_at: TimeCode,
        angle: &Angle,
        clip: ClipId,
        range: Range<TimeCode>,
        source_in: TimeCode,
        notes: Vec<String>,
    ) -> AngleSwitch {
        AngleSwitch {
            angle: angle.name.clone(),
            asset: angle.asset,
            clip,
            requested_at,
            start: range.start,
            end: range.end,
            source_in,
            notes,
            operations: self.operations,
        }
    }
}

fn note_move(notes: &mut Vec<String>, asked: TimeCode, made: TimeCode) {
    let by = made.0 - asked.0;
    if by != 0 {
        let frames = if by.abs() == 1 { "frame" } else { "frames" };
        let way = if by > 0 { "later" } else { "earlier" };
        notes.push(format!("Cut {} {frames} {way}.", by.abs()));
    }
}

/// Whether a link joins its pictures to a clip on an audio track.
fn plays_beside(document: &Document, link: LinkId) -> bool {
    document
        .tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Audio)
        .flat_map(|track| &track.clips)
        .any(|clip| clip.link == Some(link))
}

fn follows_picture(document: &Document, shot: ClipId) -> bool {
    document.motion_tracks.values().any(|track| {
        track.timeline == document.timeline_id()
            && (track.source_clip == Some(shot)
                || track.followers.iter().any(|link| link.clip == shot))
    })
}

#[cfg(test)]
#[path = "angles_tests.rs"]
mod tests;
