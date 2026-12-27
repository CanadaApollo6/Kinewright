//! Track mattes: a clip that takes its shape from another track.
//!
//! A clip names a *track* of its own timeline, never a clip, so splitting or
//! trimming either side leaves nothing dangling. What the named track shows at
//! a frame decides how much of the clip is there, and the track is not drawn on
//! its own meanwhile.
//!
//! Design: `docs/MO5-MATTES-AND-KEYS.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::composite::Timeline;
use crate::operation::find_clip;
use crate::{Clip, ClipId, Document, OpError, TimeCode, Track, TrackId, TrackKind};

/// How many mattes may follow one another: a clip shaped by a track whose clip
/// is itself shaped by another track, and so on. Each needs a picture of its own.
pub const TRACK_MATTE_DEPTH_MAX: usize = 8;
const TOO_DEEP: &str = "at most 8 mattes can follow one another";
const _: () = assert!(TRACK_MATTE_DEPTH_MAX == 8, "TOO_DEEP names the limit");

/// Which part of the matte track's picture is read.
#[derive(
    Debug,
    Default,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum MatteChannel {
    /// How opaque it is.
    #[default]
    Alpha,
    /// How bright it is. Where it is transparent it counts as black.
    Luma,
}

impl MatteChannel {
    /// Every channel, in declaration order.
    pub const ALL: [Self; 2] = [Self::Alpha, Self::Luma];
}

/// Where a clip takes its shape from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TrackMatte {
    /// A video track of the same timeline, other than the clip's own.
    pub track: TrackId,
    #[serde(default)]
    pub channel: MatteChannel,
    /// Show the clip where the matte is empty instead.
    #[serde(default)]
    pub invert: bool,
}

impl Clip {
    pub(crate) fn matte_track(&self) -> Option<TrackId> {
        self.track_matte.map(|matte| matte.track)
    }
}

impl Timeline<'_> {
    /// The clips here that use `track` as their matte, in track order.
    pub fn matte_users(&self, track: TrackId) -> impl Iterator<Item = &Clip> {
        self.tracks
            .iter()
            .flat_map(|track| &track.clips)
            .filter(move |clip| clip.matte_track() == Some(track))
    }

    /// Whether a new clip on `track` across `span` would be drawn as a layer:
    /// the track is empty there, and shapes no clip that plays then.
    #[must_use]
    pub fn has_room_for_a_layer(&self, track: &Track, span: &Range<TimeCode>) -> bool {
        (track.clips.iter())
            .chain(self.matte_users(track.id))
            .all(|clip| {
                self.clip_span(clip)
                    .is_ok_and(|taken| taken.end <= span.start || span.end <= taken.start)
            })
    }

    /// The tracks a clip here could use as its matte, in track order: every
    /// other video track that the clip's own does not shape in turn, and that
    /// leaves no more than [`TRACK_MATTE_DEPTH_MAX`] mattes in a row.
    #[must_use]
    pub fn matte_choices(&self, clip: ClipId) -> Vec<&Track> {
        let Some(own) = (self.tracks.iter())
            .find(|track| track.clips.iter().any(|other| other.id == clip))
            .filter(|track| track.kind == TrackKind::Video)
        else {
            return Vec::new();
        };
        // Which track shapes which, and the other way round. The clip's own
        // matte is about to be replaced, so it does not count.
        let mut shapes = BTreeSet::new();
        for track in self.tracks {
            for other in track.clips.iter().filter(|other| other.id != clip) {
                shapes.extend(other.matte_track().map(|matte| (matte, track.id)));
            }
        }
        let shaped_by = shapes.iter().map(|(matte, user)| (*user, *matte)).collect();
        let (above, users) = follow(own.id, &shapes);
        (self.tracks.iter())
            .filter(|track| track.kind == TrackKind::Video && !users.contains(&track.id))
            .filter(|track| above + 1 + follow(track.id, &shaped_by).0 <= TRACK_MATTE_DEPTH_MAX)
            .collect()
    }

    fn clip_span(&self, clip: &Clip) -> Result<Range<TimeCode>, OpError> {
        let end = clip
            .timeline_start
            .checked_add(self.clip_duration(clip)?)
            .ok_or(OpError::TimeOverflow)?;
        Ok(clip.timeline_start..end)
    }
}

/// The most `links` in a row from `start`, and every track they reach, `start`
/// included. It stops one past the limit, so a loop cannot hold it.
fn follow(start: TrackId, links: &BTreeSet<(TrackId, TrackId)>) -> (usize, BTreeSet<TrackId>) {
    let mut reached = BTreeSet::from([start]);
    let mut ends = reached.clone();
    let mut steps = 0;
    while steps <= TRACK_MATTE_DEPTH_MAX {
        ends = (links.iter())
            .filter(|(from, _)| ends.contains(from))
            .map(|(_, to)| *to)
            .collect();
        if ends.is_empty() {
            break;
        }
        steps += 1;
        reached.extend(&ends);
    }
    (steps, reached)
}

pub(crate) fn set(
    doc: &mut Document,
    clip: ClipId,
    matte: Option<TrackMatte>,
) -> Result<(), OpError> {
    let (track, index) = find_clip(doc, clip)?;
    doc.tracks[track].clips[index].track_matte = matte;
    Ok(())
}

/// Refuse to leave a clip naming a track that is gone.
pub(crate) fn check_unused(timeline: Timeline<'_>, track: TrackId) -> Result<(), OpError> {
    match timeline.matte_users(track).next() {
        Some(clip) => Err(OpError::TrackMatteInUse {
            track,
            clip: clip.id,
        }),
        None => Ok(()),
    }
}

/// Every matte on one timeline names another video track there, and no chain of
/// them comes back round or is too long.
///
/// The check is per track and ignores when the clips play, so that moving a
/// clip in time can never close a loop.
pub(crate) fn validate(timeline: Timeline<'_>) -> Result<(), OpError> {
    let mut uses: BTreeMap<TrackId, BTreeMap<TrackId, ClipId>> = BTreeMap::new();
    for track in timeline.tracks {
        for clip in &track.clips {
            let Some(matte) = clip.matte_track() else {
                continue;
            };
            let refuse = |reason| {
                Err(OpError::InvalidTrackMatte {
                    clip: clip.id,
                    reason,
                })
            };
            if track.kind != TrackKind::Video {
                return refuse("it is on an audio track and has no picture to shape");
            }
            if matte == track.id {
                return refuse("a track cannot be the matte for its own clips");
            }
            match timeline.tracks.iter().find(|other| other.id == matte) {
                None => return Err(OpError::MissingTrack(matte)),
                Some(other) if other.kind != TrackKind::Video => {
                    return refuse("the matte is an audio track; choose a video track");
                }
                Some(_) => {}
            }
            uses.entry(track.id)
                .or_default()
                .entry(matte)
                .or_insert(clip.id);
        }
    }
    let mut depths = BTreeMap::new();
    for track in uses.keys() {
        chain_length(*track, &uses, &mut depths, &mut Vec::new())?;
    }
    Ok(())
}

fn chain_length(
    track: TrackId,
    uses: &BTreeMap<TrackId, BTreeMap<TrackId, ClipId>>,
    lengths: &mut BTreeMap<TrackId, usize>,
    path: &mut Vec<TrackId>,
) -> Result<usize, OpError> {
    if let Some(length) = lengths.get(&track) {
        return Ok(*length);
    }
    path.push(track);
    let mut longest = 0;
    for (matte, clip) in uses.get(&track).into_iter().flatten() {
        let refuse = |reason| {
            Err(OpError::InvalidTrackMatte {
                clip: *clip,
                reason,
            })
        };
        if path.contains(matte) {
            return refuse(
                "the matte track is itself shaped by this one, directly or through others",
            );
        }
        // Bounds the recursion too, so a crafted project cannot exhaust the stack.
        if path.len() > TRACK_MATTE_DEPTH_MAX {
            return refuse(TOO_DEEP);
        }
        let length = 1 + chain_length(*matte, uses, lengths, path)?;
        if length > TRACK_MATTE_DEPTH_MAX {
            return refuse(TOO_DEEP);
        }
        longest = longest.max(length);
    }
    path.pop();
    lengths.insert(track, longest);
    Ok(longest)
}

/// What making a shot of some clips has to respect about mattes.
pub(crate) struct Making {
    /// Clips staying outside that use the track of a clip going in, with
    /// whether they are on screen together.
    outside: Vec<(TrackId, Range<TimeCode>, bool)>,
}

impl Making {
    /// Read before the clips move. Refuses when a clip would be parted from
    /// what shapes it.
    pub(crate) fn of(doc: &Document, selected: &BTreeSet<ClipId>) -> Result<Self, OpError> {
        let timeline = doc.timeline();
        let mut outside = Vec::new();
        for clip in timeline.tracks.iter().flat_map(|track| &track.clips) {
            let Some(matte) = clip.matte_track() else {
                continue;
            };
            let track = (timeline.tracks.iter().find(|track| track.id == matte))
                .ok_or(OpError::MissingTrack(matte))?;
            let when = timeline.clip_span(clip)?;
            let (mut goes, mut meets_going, mut meets_staying) = (false, false, false);
            for other in &track.clips {
                let going = selected.contains(&other.id);
                goes |= going;
                let span = timeline.clip_span(other)?;
                if span.start < when.end && when.start < span.end {
                    meets_going |= going;
                    meets_staying |= !going;
                }
            }
            if !selected.contains(&clip.id) {
                if goes {
                    outside.push((matte, when, meets_going));
                }
            } else if !goes || meets_staying {
                return Err(OpError::CompositeNotMakeable {
                    reason: "a chosen clip uses a track as its matte; choose the clips it uses there too",
                });
            }
        }
        Ok(Self { outside })
    }

    /// Check where the shot's picture went. `alone` is the only video track it
    /// was made from, when there was one.
    pub(crate) fn check(
        &self,
        shown_on: TrackId,
        span: &Range<TimeCode>,
        alone: Option<TrackId>,
    ) -> Result<(), OpError> {
        for (matte, when, met) in &self.outside {
            let here = shown_on == *matte;
            let touched = *met || (here && span.start < when.end && when.start < span.end);
            if touched && !(here && alone == Some(*matte)) {
                return Err(OpError::CompositeNotMakeable {
                    reason: "a clip left out uses one of these tracks as its matte; choose that clip too",
                });
            }
        }
        Ok(())
    }
}

/// Point the mattes of `clips` at the tracks their matte tracks became.
pub(crate) fn rename<'a>(
    clips: impl Iterator<Item = &'a mut Clip>,
    renamed: &BTreeMap<TrackId, TrackId>,
) {
    for matte in clips.filter_map(|clip| clip.track_matte.as_mut()) {
        if let Some(track) = renamed.get(&matte.track) {
            matte.track = *track;
        }
    }
}

/// Whether a clip on screen during `when` uses `track` as its matte.
pub(crate) fn used_during(
    timeline: Timeline<'_>,
    track: TrackId,
    when: &Range<TimeCode>,
) -> Result<bool, OpError> {
    for clip in timeline.matte_users(track) {
        let span = timeline.clip_span(clip)?;
        if span.start < when.end && when.start < span.end {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The most layers one frame of a track can come to, the mattes its clips use
/// included. `shot` gives the layers of a composite shot. The caller has
/// checked that mattes do not loop.
pub(crate) fn most_layers(
    timeline: Timeline<'_>,
    track: TrackId,
    known: &mut BTreeMap<TrackId, usize>,
    shot: &mut impl FnMut(crate::CompositeId) -> usize,
) -> usize {
    if let Some(layers) = known.get(&track) {
        return *layers;
    }
    let mut most = 0;
    let clips = (timeline.tracks.iter())
        .filter(|other| other.id == track)
        .flat_map(|track| &track.clips);
    for clip in clips {
        let mut layers = match clip.content.pictured_shot() {
            Some(id) if clip.content.model_screen().is_some() => shot(id).saturating_add(1),
            Some(id) => shot(id).max(1),
            None => 1,
        };
        if let Some(matte) = clip.matte_track() {
            layers = layers.saturating_add(most_layers(timeline, matte, known, shot));
        }
        most = most.max(layers);
    }
    known.insert(track, most);
    most
}
