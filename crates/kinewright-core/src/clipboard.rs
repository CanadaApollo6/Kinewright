//! Clips held outside any timeline, and where a paste puts them.
//!
//! A copy is taken by value, so cutting or editing the originals later does
//! not change what is pasted. It refers to media, looks and composite shots by
//! id, so it only means something in the project it came from, unless
//! [`CopiedClips::stands_alone`].

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    ops::Range,
};

use thiserror::Error;

use crate::{
    Clip, ClipContent, ClipId, CompositeId, Document, LUT_ASSET_ID_PARAMETER, LinkId, LutAssetId,
    OpError, Operation, PastedClip, Rational, ThreePointMode, TimeCode, Track, TrackId, TrackKind,
    is_lut_color_node, operation::paste::coverage,
};

/// Why clips could not be copied or pasted.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PasteError {
    #[error("No clips selected.")]
    NothingCopied,
    #[error("Clip {0} is not on this timeline.")]
    MissingClip(ClipId),
    #[error("Copied at {} fps. This timeline is {} fps.", rate(*copied), rate(*timeline))]
    DifferentRate {
        copied: Rational,
        timeline: Rational,
    },
    #[error("The copied media is no longer in this project.")]
    MissingMedia,
    #[error("The copied look is no longer in this project.")]
    MissingLook,
    #[error("The copied composite shot is no longer in this project.")]
    MissingShot,
    #[error("Composite shot {0} would contain itself.")]
    ShotInsideItself(CompositeId),
    #[error("Copy the clips on the track matte too.")]
    MatteNotCopied,
    #[error(transparent)]
    Operation(#[from] OpError),
}

fn rate(fps: Rational) -> String {
    if fps.denominator() == 1 {
        fps.numerator().to_string()
    } else {
        format!("{}/{}", fps.numerator(), fps.denominator())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CopiedTrack {
    id: TrackId,
    kind: TrackKind,
    /// Its place among the tracks of its kind, from the bottom or first.
    place: usize,
    /// Starts count from the first copied clip's.
    clips: Vec<Clip>,
}

/// Clips taken from one timeline, with their spacing and tracks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopiedClips {
    fps: Rational,
    /// The timeline they were copied from.
    timeline: CompositeId,
    /// Tracks with a copied clip, bottom to top.
    tracks: Vec<CopiedTrack>,
    /// Where the first clip started.
    start: TimeCode,
    duration: TimeCode,
}

/// Tracks to add, in order.
type NewTracks = Vec<(TrackId, TrackKind)>;

/// The edits that paste, and what they add.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PastePlan {
    /// One batch for the timeline the paste was planned on.
    pub operations: Vec<Operation>,
    /// The new clips, bottom track first and then in time order.
    pub clips: Vec<ClipId>,
    /// Tracks made because the timeline had too few.
    pub new_tracks: Vec<TrackId>,
    pub duration: TimeCode,
}

impl PastePlan {
    /// The clips on the timeline `document` is open at that lie under the new
    /// ones, and the frames they share, in time order.
    ///
    /// # Errors
    /// Returns an error when a clip's length cannot be worked out.
    pub fn overlaps(
        &self,
        document: &Document,
    ) -> Result<BTreeMap<ClipId, Vec<Range<TimeCode>>>, OpError> {
        for operation in &self.operations {
            if let Operation::PasteClips { clips, .. } = operation {
                return coverage(document.timeline(), clips);
            }
        }
        Ok(BTreeMap::new())
    }
}

impl CopiedClips {
    /// Copy `clips` from the timeline `document` is open at.
    ///
    /// A link stays only while at least two of its clips are copied. Motion
    /// track links stay with the originals: the copies keep the movement as
    /// ordinary keyframes.
    ///
    /// # Errors
    /// Returns an error for an empty selection, a clip that is not on this
    /// timeline, or one whose length cannot be worked out.
    pub fn copy(document: &Document, clips: &BTreeSet<ClipId>) -> Result<Self, PasteError> {
        let mut missing = clips.clone();
        let mut places = [0_usize; 2];
        let mut start = TimeCode(i64::MAX);
        let mut end = TimeCode::ZERO;
        let mut members = BTreeMap::<LinkId, usize>::new();
        let mut tracks = Vec::new();
        for track in &document.tracks {
            let next = &mut places[usize::from(track.kind == TrackKind::Audio)];
            let place = *next;
            *next += 1;
            let mut copied = Vec::new();
            for clip in track.clips.iter().filter(|clip| missing.remove(&clip.id)) {
                start = start.min(clip.timeline_start);
                end = end.max(document.clip_end(clip)?);
                if let Some(link) = clip.link {
                    *members.entry(link).or_default() += 1;
                }
                copied.push(clip.clone());
            }
            if !copied.is_empty() {
                tracks.push(CopiedTrack {
                    id: track.id,
                    kind: track.kind,
                    place,
                    clips: copied,
                });
            }
        }
        if let Some(clip) = missing.first() {
            return Err(PasteError::MissingClip(*clip));
        }
        if tracks.is_empty() {
            return Err(PasteError::NothingCopied);
        }
        for clip in tracks.iter_mut().flat_map(|track| &mut track.clips) {
            clip.timeline_start.0 -= start.0;
            clip.link = clip.link.filter(|link| members[link] > 1);
        }
        Ok(Self {
            fps: document.fps,
            timeline: document.timeline_id(),
            tracks,
            start,
            duration: TimeCode(end.0 - start.0),
        })
    }

    fn clips(&self) -> impl Iterator<Item = &Clip> {
        self.tracks.iter().flat_map(|track| &track.clips)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.tracks.iter().map(|track| track.clips.len()).sum()
    }

    /// Never true: copying nothing is refused.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    /// Where the first clip started on the timeline it was copied from.
    #[must_use]
    pub const fn start(&self) -> TimeCode {
        self.start
    }

    /// From the start of the first clip to the end of the last.
    #[must_use]
    pub const fn duration(&self) -> TimeCode {
        self.duration
    }

    /// Whether the clips use no media, look, composite shot or matte that was
    /// left behind, and so mean the same thing in any project.
    #[must_use]
    pub fn stands_alone(&self) -> bool {
        self.clips().all(|clip| {
            !clip.content.references_asset()
                && clip.content.composite().is_none()
                && looks(clip).next().is_none()
                && self.matte_left_behind(clip).is_none()
        })
    }

    /// The track that shapes a copied clip, when nothing on it was copied.
    fn matte_left_behind(&self, clip: &Clip) -> Option<TrackId> {
        clip.track_matte
            .map(|matte| matte.track)
            .filter(|track| self.tracks.iter().all(|copied| copied.id != *track))
    }

    /// Whether everything the clips use is still in the project.
    ///
    /// # Errors
    /// Returns what is missing.
    pub fn check_project(&self, document: &Document) -> Result<(), PasteError> {
        let assets: HashSet<_> = document.media_pool.iter().map(|asset| asset.id).collect();
        for clip in self.clips() {
            if clip.content.references_asset() && !assets.contains(&clip.asset) {
                return Err(PasteError::MissingMedia);
            }
            if let ClipContent::Composite(shot) = clip.content
                && !document.has_composite(shot)
            {
                return Err(PasteError::MissingShot);
            }
            if looks(clip).any(|look| document.lut_asset(look).is_none()) {
                return Err(PasteError::MissingLook);
            }
            if let Some(matte) = self.matte_left_behind(clip)
                && !shows_pictures(document.every_track(), matte)
            {
                return Err(PasteError::MatteNotCopied);
            }
        }
        Ok(())
    }

    /// Plan pasting on the timeline `document` is open at, with the first clip
    /// at `at`.
    ///
    /// Clips go on the tracks they came from when this timeline has all of
    /// them, and otherwise on the tracks in the same places, counting video and
    /// audio apart. Missing tracks are added.
    ///
    /// # Errors
    /// Returns why these clips cannot go on this timeline.
    pub fn paste(
        &self,
        document: &Document,
        at: TimeCode,
        mode: ThreePointMode,
    ) -> Result<PastePlan, PasteError> {
        if at < TimeCode::ZERO {
            return Err(OpError::NegativeTimelinePosition(at).into());
        }
        if self.fps != document.fps {
            return Err(PasteError::DifferentRate {
                copied: self.fps,
                timeline: document.fps,
            });
        }
        self.check_project(document)?;
        let here = document.timeline_id();
        for shot in self.clips().filter_map(|clip| clip.content.composite()) {
            if document.composite_shows(shot, here) {
                return Err(PasteError::ShotInsideItself(shot));
            }
        }
        let (tracks, new_tracks) = self.destinations(document)?;
        let landed: BTreeMap<_, _> = (self.tracks.iter().map(|copied| copied.id))
            .zip(tracks.iter().copied())
            .collect();
        let mut operations: Vec<_> = new_tracks
            .iter()
            .map(|(id, kind)| Operation::AddTrack {
                track: Track {
                    id: *id,
                    kind: *kind,
                    name: None,
                    sync_lock: true,
                    clips: Vec::new(),
                },
            })
            .collect();
        let mut next_clip = document.next_clip_id()?.0;
        let mut next_link = document.next_link_id().ok();
        let mut links = BTreeMap::new();
        let mut pasted = Vec::with_capacity(self.len());
        for (copied, track) in self.tracks.iter().zip(tracks) {
            for clip in &copied.clips {
                let mut clip = clip.clone();
                clip.id = ClipId(next_clip);
                self.follow_matte(&mut clip, &landed, document)?;
                next_clip = next_clip.checked_add(1).ok_or(OpError::ClipIdExhausted)?;
                if let Some(link) = &mut clip.link {
                    if let Some(fresh) = links.get(link) {
                        *link = *fresh;
                    } else {
                        let fresh = next_link.ok_or(OpError::LinkIdExhausted)?;
                        next_link = fresh.0.checked_add(1).map(LinkId);
                        links.insert(*link, fresh);
                        *link = fresh;
                    }
                }
                clip.timeline_start = at
                    .checked_add(clip.timeline_start)
                    .ok_or(OpError::TimeOverflow)?;
                pasted.push(PastedClip { track, clip });
            }
        }
        let clips = pasted.iter().map(|pasted| pasted.clip.id).collect();
        operations.push(Operation::PasteClips {
            mode,
            clips: pasted,
        });
        Ok(PastePlan {
            operations,
            clips,
            new_tracks: new_tracks.into_iter().map(|(id, _)| id).collect(),
            duration: self.duration,
        })
    }

    /// Point a copy's matte at the track its shape went to. A shape that was
    /// not copied is only there on the clip's own timeline.
    fn follow_matte(
        &self,
        clip: &mut Clip,
        landed: &BTreeMap<TrackId, TrackId>,
        document: &Document,
    ) -> Result<(), PasteError> {
        let Some(matte) = &mut clip.track_matte else {
            return Ok(());
        };
        if let Some(track) = landed.get(&matte.track) {
            matte.track = *track;
        } else if document.timeline_id() != self.timeline
            || !shows_pictures(document.tracks.iter(), matte.track)
        {
            return Err(PasteError::MatteNotCopied);
        }
        Ok(())
    }

    /// A track for each copied one, and those that have to be made.
    fn destinations(&self, document: &Document) -> Result<(Vec<TrackId>, NewTracks), OpError> {
        let exists = |copied: &CopiedTrack| {
            document
                .tracks
                .iter()
                .any(|track| track.id == copied.id && track.kind == copied.kind)
        };
        if self.tracks.iter().all(exists) {
            return Ok((
                self.tracks.iter().map(|track| track.id).collect(),
                Vec::new(),
            ));
        }
        let mut next = document.next_track_id()?.0;
        let mut made = Vec::new();
        let mut tracks = Vec::with_capacity(self.tracks.len());
        for copied in &self.tracks {
            let here = document
                .tracks
                .iter()
                .filter(|track| track.kind == copied.kind)
                .nth(copied.place);
            tracks.push(if let Some(track) = here {
                track.id
            } else {
                let id = TrackId(next);
                next = next.checked_add(1).ok_or(OpError::TrackIdExhausted)?;
                made.push((id, copied.kind));
                id
            });
        }
        Ok((tracks, made))
    }
}

/// Whether `id` is one of `tracks` and a video track.
fn shows_pictures<'a>(mut tracks: impl Iterator<Item = &'a Track>, id: TrackId) -> bool {
    tracks.any(|track| track.id == id && track.kind == TrackKind::Video)
}

/// The looks a clip's effects use, at any time.
fn looks(clip: &Clip) -> impl Iterator<Item = LutAssetId> + '_ {
    clip.effects
        .iter()
        .filter(|effect| is_lut_color_node(&effect.name))
        .flat_map(|effect| {
            let stored = effect.static_integer_parameter(LUT_ASSET_ID_PARAMETER);
            let keyed = effect
                .keyframes
                .get(LUT_ASSET_ID_PARAMETER)
                .into_iter()
                .flat_map(|curve| curve.keyframes.iter().map(|key| key.value));
            stored.into_iter().chain(keyed)
        })
        .map(|id| LutAssetId(u64::try_from(id).unwrap_or_default()))
}

impl Document {
    /// Whether `shot` is `timeline` or shows it at any depth, so that putting
    /// it there would make a shot contain itself.
    #[must_use]
    pub fn composite_shows(&self, shot: CompositeId, timeline: CompositeId) -> bool {
        let mut seen = BTreeSet::new();
        let mut waiting = vec![shot];
        while let Some(next) = waiting.pop() {
            if next == timeline {
                return true;
            }
            if seen.insert(next)
                && let Some(shot) = self.composite_timeline(next)
            {
                waiting.extend(
                    shot.tracks
                        .iter()
                        .flat_map(|track| &track.clips)
                        .filter_map(|clip| clip.content.composite()),
                );
            }
        }
        false
    }
}

#[cfg(test)]
mod tests;
