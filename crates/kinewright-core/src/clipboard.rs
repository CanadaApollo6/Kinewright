//! Clips held outside any timeline, and where a paste puts them.
//!
//! A copy is taken by value, so cutting or editing the originals later does
//! not change what is pasted. It refers to media, models, looks and shots by
//! id, so it only means something in the project it came from, unless
//! [`CopiedClips::stands_alone`].

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ops::Range,
};

use thiserror::Error;

use crate::{
    AssetId, Clip, ClipContent, ClipId, CompositeId, Document, JournalCommand,
    LUT_ASSET_ID_PARAMETER, LinkId, LutAssetId, ModelAssetId, OpError, Operation, PastedClip,
    Rational, ThreePointMode, TimeCode, Timeline, Track, TrackId, TrackKind, is_lut_color_node,
    operation::paste::{coverage, extent},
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
    #[error("Copy the parent clip too.")]
    ParentNotCopied,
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
    /// Original placements on the copied timeline.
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
    /// A copied file-specific surface can outlive its original clip.
    pinned_models: BTreeMap<ModelAssetId, String>,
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
    /// This plan, also taking `clips` off the timeline it was planned on, in
    /// the same operation. Deleting them first would shorten the timeline and
    /// cut the automation past its new end.
    #[must_use]
    pub fn removing(mut self, clips: &BTreeSet<ClipId>) -> Self {
        for operation in &mut self.operations {
            if let Operation::PasteClips { remove, .. } = operation {
                remove.extend(clips);
            }
        }
        self
    }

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
            if let Operation::PasteClips { clips, remove, .. } = operation {
                return coverage(document.timeline(), clips, remove);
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
        let mut pinned_models = BTreeMap::new();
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
                if let ClipContent::Model(model) = &clip.content
                    && model
                        .screen()
                        .is_some_and(crate::ModelScreen::file_specific)
                {
                    let id = model.asset();
                    let asset = document
                        .model_asset(id)
                        .ok_or(OpError::UnknownModelAsset(id))?;
                    pinned_models
                        .entry(id)
                        .or_insert_with(|| asset.sha256.clone());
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
            clip.link = clip.link.filter(|link| members[link] > 1);
        }
        Ok(Self {
            fps: document.fps,
            timeline: document.timeline_id(),
            tracks,
            pinned_models,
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

    /// Whether the clips use no media, model, look, shot, matte or parent that
    /// was left behind, and so mean the same thing in any project.
    #[must_use]
    pub fn stands_alone(&self) -> bool {
        self.clips().all(|clip| {
            !clip.content.references_asset()
                && !matches!(clip.content, ClipContent::Model(_))
                && clip.content.pictured_shot().is_none()
                && looks(clip).next().is_none()
                && self.matte_left_behind(clip).is_none()
        }) && self.parents_left_behind().is_empty()
    }

    /// The track that shapes a copied clip, when nothing on it was copied.
    fn matte_left_behind(&self, clip: &Clip) -> Option<TrackId> {
        clip.track_matte
            .map(|matte| matte.track)
            .filter(|track| self.tracks.iter().all(|copied| copied.id != *track))
    }

    /// The clips that copied ones follow and that were not copied.
    fn parents_left_behind(&self) -> HashSet<ClipId> {
        let copied: HashSet<_> = self.clips().map(|clip| clip.id).collect();
        self.clips()
            .filter_map(Clip::parent_clip)
            .filter(|parent| !copied.contains(parent))
            .collect()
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
            if let ClipContent::Model(model) = &clip.content {
                let asset = document.model_asset(model.asset());
                model.validate(clip.id, asset)?;
                if let Some(screen) = model.screen()
                    && screen.file_specific()
                    && self.pinned_models.get(&model.asset()) != asset.map(|asset| &asset.sha256)
                {
                    return Err(screen.missing(clip.id).into());
                }
            }
            if let Some(shot) = clip.content.pictured_shot()
                && !document.has_composite(shot)
            {
                return Err(PasteError::MissingShot);
            }
            if looks(clip).any(|look| document.lut_asset(look).is_none()) {
                return Err(PasteError::MissingLook);
            }
            if let Some(matte) = self.matte_left_behind(clip)
                && video_track(document, self.timeline, matte).is_none()
            {
                return Err(PasteError::MatteNotCopied);
            }
        }
        let mut parents = self.parents_left_behind();
        if !parents.is_empty() {
            for clip in video_clips(document, self.timeline) {
                parents.remove(&clip.id);
            }
        }
        if !parents.is_empty() {
            return Err(PasteError::ParentNotCopied);
        }
        Ok(())
    }

    /// Whether the clips still mean what was copied, now that `change` took the
    /// project from `before` to `after`. Ids are given out again, so finding one
    /// in the project is not enough.
    ///
    /// Editing something the clips use keeps them. Taking it out of the project
    /// does not, even when the same edit gives its id to something new. A change
    /// that does not list its edits, such as an undo, keeps them only when what
    /// they use is the same on both sides. A new picture size lets them go: a
    /// clip is cropped and placed for the frame it was copied from.
    #[must_use]
    pub fn same_after(
        &self,
        before: &Document,
        after: &Document,
        change: Option<&JournalCommand>,
    ) -> bool {
        let size = |document: &Document| timeline(document, self.timeline).map(|it| it.resolution);
        let resized = size(before)
            .zip(size(after))
            .is_some_and(|(old, new)| old != new);
        !resized
            && self.check_project(after).is_ok()
            && self.keeps_parents(before, after)
            && match change {
                Some(JournalCommand::Do(operation)) => !self.loses_to(operation),
                Some(
                    JournalCommand::DoBatch(operations)
                    | JournalCommand::DoBatchCoalesced { operations, .. },
                ) => !operations.iter().any(|operation| self.loses_to(operation)),
                Some(JournalCommand::Undo | JournalCommand::Redo) | None => {
                    self.uses_the_same(before, after)
                }
            }
    }

    /// Whether the clips that copied ones follow are still the same ones, and not
    /// others that were given their ids. Their values may have been edited.
    fn keeps_parents(&self, before: &Document, after: &Document) -> bool {
        let parents = self.parents_left_behind();
        if parents.is_empty() {
            return true;
        }
        let [before, after] = [before, after].map(|document| self.by_id(document));
        (parents.iter()).all(|id| {
            (before.get(id).zip(after.get(id)))
                .is_some_and(|(old, new)| old.content == new.content && old.asset == new.asset)
        })
    }

    /// Whether what carries the clips is the same in two projects.
    fn carried_alike(&self, before: &Document, after: &Document) -> bool {
        let mut left: Vec<_> = self.parents_left_behind().into_iter().collect();
        if left.is_empty() {
            return true;
        }
        let [before, after] = [before, after].map(|document| self.by_id(document));
        let mut seen = HashSet::new();
        while let Some(id) = left.pop() {
            if !seen.insert(id) {
                continue;
            }
            let (Some(old), Some(new)) = (before.get(&id), after.get(&id)) else {
                return false;
            };
            if old != new {
                return false;
            }
            left.extend(new.parent_clip());
        }
        true
    }

    /// The clips with a picture on the timeline these were copied from.
    fn by_id<'a>(&self, document: &'a Document) -> HashMap<ClipId, &'a Clip> {
        video_clips(document, self.timeline)
            .map(|clip| (clip.id, clip))
            .collect()
    }

    /// Whether `operation` takes something the clips use out of the project.
    /// No operation removes media.
    fn loses_to(&self, operation: &Operation) -> bool {
        let left_behind = |id: Option<TrackId>| {
            (self.clips().filter_map(|clip| self.matte_left_behind(clip)))
                .any(|track| id.is_none_or(|id| id == track))
        };
        match operation.edit() {
            Operation::RemoveTrack { track } => left_behind(Some(*track)),
            Operation::RemoveModelAsset { model_asset } => self
                .clips()
                .any(|clip| clip.content.model_asset() == Some(*model_asset)),
            Operation::RemoveLutAsset { lut_asset } => {
                self.clips().flat_map(looks).any(|look| look == *lut_asset)
            }
            Operation::RemoveComposite { composite } => {
                self.clips()
                    .any(|clip| clip.content.pictured_shot() == Some(*composite))
                    || (*composite == self.timeline && left_behind(None))
            }
            _ => false,
        }
    }

    /// Whether the media, models, looks, shots, parents and matte tracks the clips
    /// use, and everything those use in turn, are the same in two projects.
    fn uses_the_same(&self, before: &Document, after: &Document) -> bool {
        if !self.carried_alike(before, after) {
            return false;
        }
        let mut mattes: Vec<_> = self
            .clips()
            .filter_map(|clip| self.matte_left_behind(clip))
            .collect();
        let mut clips: Vec<_> = self.clips().collect();
        let (mut seen_mattes, mut seen_shots) = (BTreeSet::new(), BTreeSet::new());
        while let Some(id) = mattes.pop() {
            if !seen_mattes.insert(id) {
                continue;
            }
            let (Some(old), Some(new)) = (
                video_track(before, self.timeline, id),
                video_track(after, self.timeline, id),
            ) else {
                return false;
            };
            if !same_shape(old, new) {
                return false;
            }
            mattes.extend((new.clips.iter()).filter_map(|clip| Some(clip.track_matte?.track)));
            clips.extend(&new.clips);
        }
        while let Some(clip) = clips.pop() {
            if (clip.content.references_asset() && !same_file(before, after, clip.asset))
                || looks(clip).any(|look| !same_look(before, after, look))
            {
                return false;
            }
            if let Some(id) = clip.content.model_asset()
                && before
                    .model_asset(id)
                    .zip(after.model_asset(id))
                    .is_none_or(|(old, new)| old.sha256 != new.sha256)
            {
                return false;
            }
            if let Some(shot) = clip.content.pictured_shot()
                && seen_shots.insert(shot)
            {
                let (Some(old), Some(new)) = (timeline(before, shot), timeline(after, shot)) else {
                    return false;
                };
                if !same_shot(old, new) {
                    return false;
                }
                clips.extend(new.tracks.iter().flat_map(|track| &track.clips));
            }
        }
        true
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
        for shot in self.clips().filter_map(|clip| clip.content.pictured_shot()) {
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
        let copies: BTreeMap<_, _> = (self.clips().map(|clip| clip.id))
            .zip((next_clip..).map(ClipId))
            .collect();
        let mut next_link = document.next_link_id().ok();
        let mut links = BTreeMap::new();
        let mut pasted = Vec::with_capacity(self.len());
        for (copied, track) in self.tracks.iter().zip(tracks) {
            for clip in &copied.clips {
                let mut clip = clip.clone();
                clip.id = ClipId(next_clip);
                self.follow_matte(&mut clip, &landed, document)?;
                if crate::parenting::rename(std::iter::once(&mut clip), &copies).is_some()
                    && here != self.timeline
                {
                    return Err(PasteError::ParentNotCopied);
                }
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
                clip.rebase_placement(self.start, at, self.fps)?;
                pasted.push(PastedClip { track, clip });
            }
        }
        let (_, duration) = extent(document.timeline(), &pasted)?;
        let clips = pasted.iter().map(|pasted| pasted.clip.id).collect();
        operations.push(Operation::PasteClips {
            mode,
            clips: pasted,
            remove: Vec::new(),
        });
        Ok(PastePlan {
            operations,
            clips,
            new_tracks: new_tracks.into_iter().map(|(id, _)| id).collect(),
            duration,
        })
    }

    /// Point a copy's matte at the track its shape went to. A shape that was
    /// not copied is only there on the clip's own timeline, where
    /// [`Self::check_project`] found it.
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
        } else if document.timeline_id() != self.timeline {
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

/// One timeline of a project, whichever it is open at.
fn timeline(document: &Document, id: CompositeId) -> Option<Timeline<'_>> {
    document.timelines().find(|timeline| timeline.id == id)
}

fn video_track(document: &Document, on: CompositeId, id: TrackId) -> Option<&Track> {
    (timeline(document, on)?.tracks.iter())
        .find(|track| track.id == id && track.kind == TrackKind::Video)
}

fn video_clips(document: &Document, on: CompositeId) -> impl Iterator<Item = &Clip> {
    timeline(document, on)
        .into_iter()
        .flat_map(|timeline| timeline.video_clips())
}

/// Whether two states of a matte track show the same clips. Where they start
/// does not matter: a ripple moves them, and a paste reads the matte elsewhere.
fn same_shape(old: &Track, new: &Track) -> bool {
    old.clips.len() == new.clips.len()
        && old.clips.iter().zip(&new.clips).all(|(old, new)| {
            old == new
                || Clip {
                    timeline_start: new.timeline_start,
                    ..old.clone()
                } == *new
        })
}

/// Whether two states of a shot look and sound the same, going by the ids of
/// what they show.
fn same_shot(old: Timeline<'_>, new: Timeline<'_>) -> bool {
    old.fps == new.fps
        && old.resolution == new.resolution
        && old.audio_mix == new.audio_mix
        && old.tracks.len() == new.tracks.len()
        && old
            .tracks
            .iter()
            .zip(new.tracks)
            .all(|(old, new)| old.id == new.id && old.kind == new.kind && old.clips == new.clips)
}

/// Whether media `id` is one file in both projects: the same contents where both
/// are known, or else at the same place.
fn same_file(before: &Document, after: &Document, id: AssetId) -> bool {
    let (Some(old), Some(new)) = (before.asset(id), after.asset(id)) else {
        return false;
    };
    let (old_contents, new_contents) = (&old.source_fingerprint, &new.source_fingerprint);
    if old_contents.is_verified() && new_contents.is_verified() {
        return old_contents == new_contents;
    }
    let place = old.display_location();
    !place.is_empty() && place == new.display_location()
}

fn same_look(before: &Document, after: &Document, id: LutAssetId) -> bool {
    let contents = |document: &Document| document.lut_asset(id).map(|look| look.sha256.clone());
    contents(before).is_some_and(|old| contents(after) == Some(old))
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
                        .filter_map(|clip| clip.content.pictured_shot()),
                );
            }
        }
        false
    }
}

#[cfg(test)]
mod tests;
