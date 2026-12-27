//! Composite shots: a timeline kept inside the project and used like a clip.
//!
//! A shot holds everything a timeline holds. Working on one is a *swap*: its
//! timeline becomes the document's own (`tracks`, `audio_mix`, `markers`,
//! `fps`, `resolution`, `duration`) and the main timeline is parked in its
//! place under [`MAIN_TIMELINE`]. Code that reads or edits `document.tracks`
//! therefore works on an open shot without knowing about shots, and closing it
//! is the same swap back. The media pool and every other project-wide field
//! are never duplicated, and clip and track ids are unique across the project.
//!
//! Design: `docs/MO3-COMPOSITE-SHOTS.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::operation::{TitleEnds, clear_track_range, validate_clip_selection};
use crate::{
    AUDIO_EDIT_RATE, AudioMix, Clip, ClipContent, ClipId, Document, LinkId, Marker, OpError,
    PanLaw, Rational, TimeCode, Track, TrackId, TrackKind, TrackMix, frame_to_samples,
    model::CompositeId, rebase_clip_curve,
};
use crate::{parenting, track_matte};

/// The id the main timeline is parked under while a shot is open. No shot may
/// use it, and no clip may reference it.
pub const MAIN_TIMELINE: CompositeId = CompositeId(0);

/// How many shots deep a timeline may reach. Rendering opens one offscreen
/// picture per level.
pub const COMPOSITE_DEPTH_MAX: usize = 8;

/// The longest accepted shot name, in bytes.
pub const COMPOSITE_NAME_MAX_BYTES: usize = 128;

/// The most layers one frame of a shot can come to, counting the layers of the
/// shots inside it each time they are shown. A few shots that each show the
/// next one several times would otherwise be a tiny file nothing could draw.
pub const COMPOSITE_LAYERS_MAX: usize = 1024;
/// The most clips a timeline can reach inside the shots on it, counting a shot
/// again wherever it is used. Ten shots of ten clips, nested eight deep, would
/// otherwise come to a hundred million, and playback has to prepare each one.
pub const COMPOSITE_CLIPS_MAX: usize = 100_000;

#[derive(Clone, Copy)]
pub(crate) enum ScreenTracks {
    Omit,
    Video,
    All,
}

/// The most template fields one shot may expose.
pub const TEMPLATE_FIELDS_MAX: usize = 128;

/// The longest accepted template field name, in bytes.
pub const TEMPLATE_FIELD_NAME_MAX_BYTES: usize = 128;

/// A title's text or a solid's colour that a shot's author offers for editing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TemplateField {
    /// A title, solid or shape on a video track of the shot.
    pub clip: ClipId,
    /// The label shown for the field, unique in the shot ignoring ASCII case.
    pub name: String,
    /// The colour of a shape's outline, rather than of the shape itself.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub outline: bool,
}

/// Which titles, solids and shapes of a shot can be changed when it is copied
/// as a template.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TemplateFields {
    /// Every title, solid and shape.
    #[default]
    All,
    /// Only these, in this order. An empty list offers nothing.
    Selected(Vec<TemplateField>),
}

impl TemplateFields {
    const fn is_all(&self) -> bool {
        matches!(self, Self::All)
    }

    /// Check these fields against the tracks of the shot they belong to.
    ///
    /// # Errors
    /// Returns [`OpError::InvalidTemplateFields`] when there are too many
    /// fields, a name is malformed or repeated, or a clip is repeated or has
    /// nothing a copy can change.
    pub fn validate(&self, composite: CompositeId, tracks: &[Track]) -> Result<(), OpError> {
        let Self::Selected(fields) = self else {
            return Ok(());
        };
        let refuse = |reason| Err(OpError::InvalidTemplateFields { composite, reason });
        if fields.len() > TEMPLATE_FIELDS_MAX {
            return refuse(format!("at most {TEMPLATE_FIELDS_MAX} fields are allowed"));
        }
        let layers = template_layers(tracks);
        let mut clips = BTreeSet::new();
        let mut names = BTreeSet::new();
        for TemplateField {
            clip,
            name,
            outline,
        } in fields
        {
            if name.is_empty() {
                return refuse(format!("layer {clip} needs a name"));
            }
            if name.trim() != name {
                return refuse(format!("the name for layer {clip} has spaces around it"));
            }
            if name.len() > TEMPLATE_FIELD_NAME_MAX_BYTES {
                return refuse(format!(
                    "the name for layer {clip} is longer than {TEMPLATE_FIELD_NAME_MAX_BYTES} bytes"
                ));
            }
            if name.chars().any(char::is_control) {
                return refuse(format!(
                    "the name for layer {clip} contains a control character"
                ));
            }
            if !clips.insert((*clip, *outline)) {
                return refuse(format!("layer {clip} is listed twice"));
            }
            if !names.insert(name.to_ascii_lowercase()) {
                return refuse(format!("the name for layer {clip} is already used"));
            }
            let Some(content) = layers.get(clip) else {
                return refuse(format!(
                    "layer {clip} is not a title, solid or shape on a video track of the shot"
                ));
            };
            if *outline && !has_outline(content) {
                return refuse(format!("layer {clip} has no outline of its own"));
            }
        }
        Ok(())
    }
}

/// Whether a layer has an outline with a colour apart from its own.
const fn has_outline(content: &ClipContent) -> bool {
    matches!(content, ClipContent::Shape(kind) if !kind.is_line())
}

fn template_layers(tracks: &[Track]) -> BTreeMap<ClipId, &ClipContent> {
    tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Video)
        .flat_map(|track| &track.clips)
        .filter(|clip| {
            matches!(
                clip.content,
                ClipContent::Title(_) | ClipContent::Solid(_) | ClipContent::Shape(_)
            )
        })
        .map(|clip| (clip.id, &clip.content))
        .collect()
}

/// A composite shot: a named timeline that clips can show.
///
/// `duration` is where the contents end. A clip showing the shot keeps its own
/// length when the contents change, and shows nothing past their end.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CompositeShot {
    pub id: CompositeId,
    pub name: String,
    /// Video and audio tracks, ordered z-bottom to top.
    pub tracks: Vec<Track>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(default)]
    pub markers: Vec<Marker>,
    #[serde(default, skip_serializing_if = "AudioMix::is_empty")]
    #[schemars(default)]
    pub audio_mix: AudioMix,
    pub fps: Rational,
    pub resolution: (u32, u32),
    pub duration: TimeCode,
    /// What a copy of this shot can change.
    #[serde(default, skip_serializing_if = "TemplateFields::is_all")]
    #[schemars(default)]
    pub template_fields: TemplateFields,
}

/// Which shot a document is open at. Never stored: a saved project is always
/// at its main timeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenComposite {
    pub id: CompositeId,
    pub name: String,
    pub template_fields: TemplateFields,
}

/// One timeline of the project, borrowed, with the project it belongs to.
#[derive(Clone, Copy)]
pub struct Timeline<'a> {
    pub project: &'a Document,
    pub id: CompositeId,
    pub tracks: &'a [Track],
    pub markers: &'a [Marker],
    pub audio_mix: &'a AudioMix,
    pub fps: Rational,
    pub resolution: (u32, u32),
    pub duration: TimeCode,
}

impl<'a> From<&'a Document> for Timeline<'a> {
    fn from(document: &'a Document) -> Self {
        document.timeline()
    }
}

impl Timeline<'_> {
    /// How long a clip on this timeline lasts here.
    ///
    /// # Errors
    /// Returns an operation error when the clip's source is missing or its
    /// frames cannot be mapped.
    pub fn clip_duration(&self, clip: &Clip) -> Result<TimeCode, OpError> {
        if let Some(remap) = &clip.time_remap {
            return Ok(remap.duration);
        }
        self.project
            .clip_duration_at(clip, clip.speed_percent, self.fps)
    }
}

/// The frames a clip draws from when they run at a rate of their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipSource {
    pub fps: Rational,
    /// Where the source ends. `None` for a composite shot, whose clips may run
    /// past its contents.
    pub end: Option<TimeCode>,
}

impl ClipSource {
    /// The last source frame an edit covering `project_duration` could reach.
    pub(crate) fn search_end(
        self,
        source_start: TimeCode,
        project_duration: TimeCode,
        project_fps: Rational,
        speed_percent: u32,
    ) -> TimeCode {
        self.end.unwrap_or_else(|| {
            let numerator = i128::from(project_duration.0)
                .checked_mul(i128::from(self.fps.numerator()))
                .and_then(|frames| frames.checked_mul(i128::from(project_fps.denominator())))
                .and_then(|frames| frames.checked_mul(i128::from(speed_percent)));
            let denominator =
                (i128::from(self.fps.denominator()) * i128::from(project_fps.numerator()) * 100)
                    .max(1);
            let span = numerator
                .and_then(|numerator| i64::try_from(numerator / denominator + 2).ok())
                .unwrap_or(i64::MAX);
            TimeCode(source_start.0.saturating_add(span))
        })
    }
}

impl Document {
    /// A shot by id. `None` for the shot that is open, whose timeline is the
    /// document's own.
    #[must_use]
    pub fn composite(&self, id: CompositeId) -> Option<&CompositeShot> {
        self.composites
            .iter()
            .find(|shot| shot.id == id && id != MAIN_TIMELINE)
    }

    /// Whether `id` names a shot in this project, open or not.
    #[must_use]
    pub fn has_composite(&self, id: CompositeId) -> bool {
        self.opened.as_ref().is_some_and(|open| open.id == id) || self.composite(id).is_some()
    }

    /// A shot's name, open or not.
    #[must_use]
    pub fn composite_name(&self, id: CompositeId) -> Option<&str> {
        match &self.opened {
            Some(open) if open.id == id => Some(&open.name),
            _ => self.composite(id).map(|shot| shot.name.as_str()),
        }
    }

    /// The fields offered when copying a shot, whether or not the shot is open.
    #[must_use]
    pub fn composite_template_fields(&self, id: CompositeId) -> Option<&TemplateFields> {
        match &self.opened {
            Some(open) if open.id == id => Some(&open.template_fields),
            _ => self.composite(id).map(|shot| &shot.template_fields),
        }
    }

    /// The rate a shot's frames run at, open or not.
    #[must_use]
    pub fn composite_fps(&self, id: CompositeId) -> Option<Rational> {
        match &self.opened {
            Some(open) if open.id == id => Some(self.fps),
            _ => self.composite(id).map(|shot| shot.fps),
        }
    }

    /// The timeline this document is at: a shot, or [`MAIN_TIMELINE`].
    #[must_use]
    pub fn timeline_id(&self) -> CompositeId {
        self.opened.as_ref().map_or(MAIN_TIMELINE, |open| open.id)
    }

    /// The timeline this document is at, borrowed.
    #[must_use]
    pub fn timeline(&self) -> Timeline<'_> {
        Timeline {
            project: self,
            id: self.timeline_id(),
            tracks: &self.tracks,
            markers: &self.markers,
            audio_mix: &self.audio_mix,
            fps: self.fps,
            resolution: self.resolution,
            duration: self.duration,
        }
    }

    /// Every timeline in the project, starting with the one this document is at.
    pub fn timelines(&self) -> impl Iterator<Item = Timeline<'_>> {
        std::iter::once(self.timeline()).chain(
            self.composites
                .iter()
                .map(|shot| self.stored_timeline(shot)),
        )
    }

    /// A shot's timeline, open or not.
    #[must_use]
    pub fn composite_timeline(&self, id: CompositeId) -> Option<Timeline<'_>> {
        match &self.opened {
            Some(open) if open.id == id => Some(self.timeline()),
            _ => self.composite(id).map(|shot| self.stored_timeline(shot)),
        }
    }

    /// The timeline of `shot`, which may be a changed copy that is not in the
    /// project.
    #[must_use]
    pub fn stored_timeline<'a>(&'a self, shot: &'a CompositeShot) -> Timeline<'a> {
        Timeline {
            project: self,
            id: shot.id,
            tracks: &shot.tracks,
            markers: &shot.markers,
            audio_mix: &shot.audio_mix,
            fps: shot.fps,
            resolution: shot.resolution,
            duration: shot.duration,
        }
    }

    /// Every track in the project, across the main timeline and all shots.
    pub fn every_track(&self) -> impl Iterator<Item = &Track> {
        self.tracks
            .iter()
            .chain(self.composites.iter().flat_map(|shot| &shot.tracks))
    }

    /// Every clip in the project, across the main timeline and all shots.
    pub fn every_clip(&self) -> impl Iterator<Item = &Clip> {
        self.every_track().flat_map(|track| &track.clips)
    }

    /// Whether a clip plays the sound of its media: it has some, and the clip is
    /// not there for the picture alone. A speed change still mutes it.
    #[must_use]
    pub fn clip_plays_media(&self, clip: &Clip) -> bool {
        (clip.content.is_media() || clip.sample_audio().is_some())
            && !clip.picture_only
            && self
                .asset(clip.asset)
                .is_some_and(|asset| asset.kind.supports(TrackKind::Audio))
    }

    /// Whether a clip on a track of `kind` has sound to play. One showing a shot
    /// plays the shot's tracks of its own kind. `heard` leaves out sound that a
    /// track inside the shot mutes.
    #[must_use]
    pub fn clip_has_sound(&self, clip: &Clip, kind: TrackKind, heard: bool) -> bool {
        let mut seen = BTreeSet::new();
        let mut waiting = Vec::new();
        let mut plays = |clip: &Clip, waiting: &mut Vec<CompositeId>| {
            if !clip.plays_in_real_time() {
                return false;
            }
            if let ClipContent::Composite(shot) = clip.content {
                if seen.insert(shot) {
                    waiting.push(shot);
                }
                return false;
            }
            self.clip_plays_media(clip)
        };
        if plays(clip, &mut waiting) {
            return true;
        }
        while let Some(shot) = waiting.pop() {
            let Some(shot) = self.composite_timeline(shot) else {
                continue;
            };
            for track in shot.tracks.iter().filter(|track| track.kind == kind) {
                if heard && !shot.audio_mix.audible(track.id) {
                    continue;
                }
                if track.clips.iter().any(|clip| plays(clip, &mut waiting)) {
                    return true;
                }
            }
        }
        false
    }

    /// The tracks that contribute to what this timeline shows and plays: its
    /// own, and those of every shot it reaches.
    #[must_use]
    pub fn reachable_tracks(&self) -> Vec<&Track> {
        self.dependency_tracks(ScreenTracks::Video)
    }

    /// Tracks in the open timeline and its ordinary shot placements. This
    /// excludes shots seen only on silent model screens. Like `reachable_tracks`,
    /// this includes muted tracks and disabled clips.
    #[must_use]
    pub fn sound_reachable_tracks(&self) -> Vec<&Track> {
        self.dependency_tracks(ScreenTracks::Omit)
    }

    pub(crate) fn dependency_tracks(&self, include: ScreenTracks) -> Vec<&Track> {
        let mut tracks: Vec<&Track> = self.tracks.iter().collect();
        let mut screens = Vec::new();
        let mut seen = BTreeSet::new();
        let mut next = 0;
        while let Some(track) = tracks.get(next).copied() {
            next += 1;
            for clip in &track.clips {
                if let Some(screen) = clip.content.model_screen() {
                    if !matches!(include, ScreenTracks::Omit) {
                        screens.push(screen.shot);
                    }
                } else if let Some(id) = clip.content.composite()
                    && seen.insert(id)
                    && let Some(shot) = self.composite(id)
                {
                    tracks.extend(&shot.tracks);
                }
            }
        }
        // Visit ordinary placements first. A shot shared with a screen can
        // still play sound there, including through its own nested shots.
        while let Some(id) = screens.pop() {
            if seen.insert(id)
                && let Some(shot) = self.composite(id)
            {
                for track in &shot.tracks {
                    if matches!(include, ScreenTracks::All) || track.kind == TrackKind::Video {
                        tracks.push(track);
                        screens.extend(
                            track
                                .clips
                                .iter()
                                .filter_map(|clip| clip.content.pictured_shot()),
                        );
                    }
                }
            }
        }
        tracks
    }

    /// Which timeline holds a clip: a shot, or [`MAIN_TIMELINE`].
    #[must_use]
    pub fn timeline_of_clip(&self, id: ClipId) -> Option<CompositeId> {
        self.timelines()
            .find(|timeline| {
                timeline
                    .tracks
                    .iter()
                    .any(|track| track.clips.iter().any(|clip| clip.id == id))
            })
            .map(|timeline| timeline.id)
    }

    /// The first unused clip id, across every timeline.
    ///
    /// # Errors
    /// Returns [`OpError::ClipIdExhausted`] when no larger id exists.
    pub fn next_clip_id(&self) -> Result<ClipId, OpError> {
        next_id(self.every_clip().map(|clip| clip.id.0))
            .map(ClipId)
            .ok_or(OpError::ClipIdExhausted)
    }

    /// The first unused link id, across every timeline.
    ///
    /// # Errors
    /// Returns [`OpError::LinkIdExhausted`] when no larger id exists.
    pub fn next_link_id(&self) -> Result<LinkId, OpError> {
        next_id(
            self.every_clip()
                .filter_map(|clip| clip.link)
                .map(|link| link.0),
        )
        .map(LinkId)
        .ok_or(OpError::LinkIdExhausted)
    }

    /// The first unused track id, across every timeline.
    ///
    /// # Errors
    /// Returns [`OpError::TrackIdExhausted`] when no larger id exists.
    pub fn next_track_id(&self) -> Result<TrackId, OpError> {
        next_id(self.every_track().map(|track| track.id.0))
            .map(TrackId)
            .ok_or(OpError::TrackIdExhausted)
    }

    /// The first unused shot id.
    ///
    /// # Errors
    /// Returns [`OpError::CompositeIdExhausted`] when no larger id exists.
    pub fn next_composite_id(&self) -> Result<CompositeId, OpError> {
        next_id(
            self.composites
                .iter()
                .map(|shot| shot.id.0)
                .chain(self.opened.iter().map(|open| open.id.0)),
        )
        .map(CompositeId)
        .ok_or(OpError::CompositeIdExhausted)
    }

    /// This project open at `id`, or at its main timeline for
    /// [`MAIN_TIMELINE`]. `None` when there is no such shot.
    #[must_use]
    pub fn opened_at(&self, id: CompositeId) -> Option<Self> {
        if id != MAIN_TIMELINE && !self.has_composite(id) {
            return None;
        }
        let mut view = self.clone();
        view.enter(id).ok()?;
        Some(view)
    }

    /// Move to another timeline in place, returning the one left behind.
    pub(crate) fn enter(&mut self, id: CompositeId) -> Result<CompositeId, OpError> {
        let previous = self.timeline_id();
        if previous == id {
            return Ok(previous);
        }
        if id != MAIN_TIMELINE && self.composite(id).is_none() {
            return Err(OpError::MissingComposite(id));
        }
        if let Some(open) = self.opened.take() {
            let index = self
                .composites
                .iter()
                .position(|shot| shot.id == MAIN_TIMELINE)
                .ok_or(OpError::MissingComposite(MAIN_TIMELINE))?;
            self.swap_timeline(index);
            self.composites[index].id = open.id;
            self.composites[index].name = open.name;
            self.composites[index].template_fields = open.template_fields;
        }
        if id != MAIN_TIMELINE {
            let index = self
                .composites
                .iter()
                .position(|shot| shot.id == id)
                .ok_or(OpError::MissingComposite(id))?;
            self.swap_timeline(index);
            let shot = &mut self.composites[index];
            shot.id = MAIN_TIMELINE;
            self.opened = Some(OpenComposite {
                id,
                name: std::mem::take(&mut shot.name),
                template_fields: std::mem::take(&mut shot.template_fields),
            });
        }
        Ok(previous)
    }

    fn swap_timeline(&mut self, index: usize) {
        use std::mem::swap;
        let shot = &mut self.composites[index];
        swap(&mut self.tracks, &mut shot.tracks);
        swap(&mut self.markers, &mut shot.markers);
        swap(&mut self.audio_mix, &mut shot.audio_mix);
        swap(&mut self.fps, &mut shot.fps);
        swap(&mut self.resolution, &mut shot.resolution);
        swap(&mut self.duration, &mut shot.duration);
    }

    /// The frames a clip draws from, or `None` when its `source_range` is
    /// already a span of project frames.
    pub(crate) fn clip_source(&self, clip: &Clip) -> Result<Option<ClipSource>, OpError> {
        match clip.content {
            ClipContent::SampleAudio(_) => Err(crate::sample_audio::invalid(
                clip.id,
                "edit this recording in samples",
            )),
            ClipContent::Media => {
                let asset = self
                    .asset(clip.asset)
                    .ok_or(OpError::MissingAsset(clip.asset))?;
                Ok(Some(ClipSource {
                    fps: asset.fps,
                    end: Some(asset.duration),
                }))
            }
            ClipContent::Composite(id) => Ok(Some(ClipSource {
                fps: self
                    .composite_fps(id)
                    .ok_or(OpError::MissingComposite(id))?,
                end: None,
            })),
            ClipContent::Title(_)
            | ClipContent::Freeze(_)
            | ClipContent::Adjustment
            | ClipContent::Solid(_)
            | ClipContent::Shape(_)
            | ClipContent::Model(_)
            | ClipContent::Particles(_) => Ok(None),
        }
    }
}

fn next_id(ids: impl Iterator<Item = u64>) -> Option<u64> {
    ids.max().unwrap_or(0).checked_add(1)
}

fn composites_on(tracks: &[Track]) -> impl Iterator<Item = CompositeId> {
    tracks
        .iter()
        .flat_map(|track| &track.clips)
        .filter_map(|clip| clip.content.pictured_shot())
}

fn validate_name(id: CompositeId, name: &str) -> Result<(), OpError> {
    if name.trim().is_empty() || name.len() > COMPOSITE_NAME_MAX_BYTES {
        return Err(OpError::InvalidCompositeName(id));
    }
    Ok(())
}

/// Shot ids and names, that every shown shot exists, and that no shot reaches
/// itself or nests too deep. Each timeline's own contents are checked with the
/// rest of the document.
pub(crate) fn validate_composites(doc: &Document) -> Result<(), OpError> {
    if doc.composites.is_empty() && doc.opened.is_none() {
        return match composites_on(&doc.tracks).next() {
            Some(id) => Err(OpError::MissingComposite(id)),
            None => Ok(()),
        };
    }
    let mut ids = BTreeSet::new();
    let shots = doc
        .composites
        .iter()
        .map(|shot| (shot.id, shot.name.as_str()))
        .chain(doc.opened.iter().map(|open| (open.id, open.name.as_str())));
    for (id, name) in shots {
        if !ids.insert(id) {
            return Err(OpError::DuplicateComposite(id));
        }
        if id != MAIN_TIMELINE {
            validate_name(id, name)?;
        }
    }
    // The main timeline is parked in the list exactly while a shot is open.
    if ids.remove(&MAIN_TIMELINE) != doc.opened.is_some() {
        return Err(OpError::MissingComposite(MAIN_TIMELINE));
    }
    for shot in &doc.composites {
        shot.template_fields.validate(shot.id, &shot.tracks)?;
    }
    if let Some(open) = &doc.opened {
        open.template_fields.validate(open.id, &doc.tracks)?;
    }
    let mut nested = BTreeMap::new();
    for timeline in doc.timelines() {
        let shown: BTreeSet<_> = composites_on(timeline.tracks).collect();
        if let Some(missing) = shown.iter().find(|id| !ids.contains(id)) {
            return Err(OpError::MissingComposite(*missing));
        }
        nested.insert(timeline.id, shown);
    }
    let mut depths = BTreeMap::new();
    for id in nested.keys() {
        let depth = nesting_depth(*id, &nested, &mut depths, &mut Vec::new())?;
        // A shot is one level down wherever it is shown, so a chain that is too
        // deep to show is refused before someone tries.
        if *id != MAIN_TIMELINE && depth + 1 > COMPOSITE_DEPTH_MAX {
            return Err(OpError::CompositeTooDeep {
                limit: COMPOSITE_DEPTH_MAX,
            });
        }
    }
    let mut layers = BTreeMap::new();
    let mut clips = BTreeMap::new();
    for timeline in doc.timelines() {
        if timeline.id != MAIN_TIMELINE && most_layers(timeline, &mut layers) > COMPOSITE_LAYERS_MAX
        {
            return Err(OpError::CompositeTooManyLayers {
                limit: COMPOSITE_LAYERS_MAX,
            });
        }
        if clips_in_shots(timeline, &mut clips) > COMPOSITE_CLIPS_MAX {
            return Err(OpError::CompositeTooManyClips {
                limit: COMPOSITE_CLIPS_MAX,
            });
        }
    }
    Ok(())
}

/// How many clips playing a timeline reaches inside its shots, counted again
/// each time a shot is used. The caller has checked that shots do not reach
/// themselves.
fn clips_in_shots(timeline: Timeline<'_>, known: &mut BTreeMap<CompositeId, usize>) -> usize {
    if let Some(clips) = known.get(&timeline.id) {
        return *clips;
    }
    let mut clips = 0_usize;
    for id in composites_on(timeline.tracks) {
        if let Some(shot) = timeline.project.composite_timeline(id) {
            let own: usize = shot.tracks.iter().map(|track| track.clips.len()).sum();
            clips = (clips.saturating_add(own)).saturating_add(clips_in_shots(shot, known));
        }
    }
    known.insert(timeline.id, clips);
    clips
}

/// The most layers one frame of a timeline can come to. The caller has checked
/// that shots do not reach themselves.
fn most_layers(timeline: Timeline<'_>, known: &mut BTreeMap<CompositeId, usize>) -> usize {
    if let Some(layers) = known.get(&timeline.id) {
        return *layers;
    }
    let mut layers = 0_usize;
    let mut tracks = BTreeMap::new();
    for track in timeline.tracks {
        let mut shot_layers = |id| {
            let shot = timeline.project.composite_timeline(id);
            shot.map_or(0, |shot| most_layers(shot, known))
        };
        let most = track_matte::most_layers(timeline, track.id, &mut tracks, &mut shot_layers);
        layers = layers.saturating_add(most);
    }
    known.insert(timeline.id, layers);
    layers
}

fn nesting_depth(
    id: CompositeId,
    shows: &BTreeMap<CompositeId, BTreeSet<CompositeId>>,
    depths: &mut BTreeMap<CompositeId, usize>,
    path: &mut Vec<CompositeId>,
) -> Result<usize, OpError> {
    if let Some(depth) = depths.get(&id) {
        return Ok(*depth);
    }
    if path.contains(&id) {
        return Err(OpError::CompositeContainsItself(id));
    }
    let too_deep = OpError::CompositeTooDeep {
        limit: COMPOSITE_DEPTH_MAX,
    };
    // Bounds the recursion too, so a crafted project cannot exhaust the stack.
    if path.len() > COMPOSITE_DEPTH_MAX {
        return Err(too_deep);
    }
    path.push(id);
    let mut depth = 0;
    for shown in shows.get(&id).into_iter().flatten() {
        depth = depth.max(1 + nesting_depth(*shown, shows, depths, path)?);
    }
    path.pop();
    if depth > COMPOSITE_DEPTH_MAX {
        return Err(too_deep);
    }
    depths.insert(id, depth);
    Ok(depth)
}

fn check_unused(doc: &Document, id: CompositeId, name: &str) -> Result<(), OpError> {
    if id == MAIN_TIMELINE || doc.has_composite(id) {
        return Err(OpError::DuplicateComposite(id));
    }
    validate_name(id, name)
}

/// Add an empty shot with this timeline's rate and size.
pub(crate) fn add_composite(
    doc: &mut Document,
    id: CompositeId,
    name: &str,
) -> Result<(), OpError> {
    check_unused(doc, id, name)?;
    doc.composites.push(CompositeShot {
        id,
        name: name.to_owned(),
        tracks: Vec::new(),
        markers: Vec::new(),
        // `Balance`, whatever the project uses: the track that plays the shot
        // applies the project's law, and `ConstantPower` lowers centred sound.
        audio_mix: AudioMix::default(),
        fps: doc.fps,
        resolution: doc.resolution,
        duration: TimeCode::ZERO,
        template_fields: TemplateFields::All,
    });
    Ok(())
}

pub(crate) fn rename_composite(
    doc: &mut Document,
    id: CompositeId,
    name: &str,
) -> Result<(), OpError> {
    validate_name(id, name)?;
    let slot = match &mut doc.opened {
        Some(open) if open.id == id => &mut open.name,
        _ => doc
            .composites
            .iter_mut()
            .find(|shot| shot.id == id && id != MAIN_TIMELINE)
            .map(|shot| &mut shot.name)
            .ok_or(OpError::MissingComposite(id))?,
    };
    name.clone_into(slot);
    Ok(())
}

pub(crate) fn set_template_fields(
    doc: &mut Document,
    id: CompositeId,
    fields: &TemplateFields,
) -> Result<(), OpError> {
    let (slot, tracks) = match &mut doc.opened {
        Some(open) if open.id == id => (&mut open.template_fields, &doc.tracks),
        _ => doc
            .composites
            .iter_mut()
            .find(|shot| shot.id == id && id != MAIN_TIMELINE)
            .map(|shot| (&mut shot.template_fields, &shot.tracks))
            .ok_or(OpError::MissingComposite(id))?,
    };
    fields.validate(id, tracks)?;
    fields.clone_into(slot);
    Ok(())
}

/// Forget fields whose layer is gone, before its clip id can be used again. A
/// shot left with none still offers nothing, so no hidden layer reappears.
pub(crate) fn drop_missing_template_fields(doc: &mut Document) {
    let prune = |fields: &mut TemplateFields, tracks: &[Track]| {
        if let TemplateFields::Selected(fields) = fields
            && !fields.is_empty()
        {
            let layers = template_layers(tracks);
            fields.retain(|field| {
                (layers.get(&field.clip))
                    .is_some_and(|content| !field.outline || has_outline(content))
            });
        }
    };
    if let Some(open) = &mut doc.opened {
        prune(&mut open.template_fields, &doc.tracks);
    }
    for shot in &mut doc.composites {
        prune(&mut shot.template_fields, &shot.tracks);
    }
}

/// Remove a shot that no clip shows.
pub(crate) fn remove_composite(doc: &mut Document, id: CompositeId) -> Result<(), OpError> {
    if !doc.has_composite(id) {
        return Err(OpError::MissingComposite(id));
    }
    if doc.timeline_id() == id
        || doc
            .every_clip()
            .any(|clip| clip.content.pictured_shot() == Some(id))
    {
        return Err(OpError::CompositeInUse(id));
    }
    doc.composites.retain(|shot| shot.id != id);
    Ok(())
}

pub(crate) fn add_composite_clip(
    doc: &mut Document,
    track: TrackId,
    composite: CompositeId,
    at: TimeCode,
    source: Range<TimeCode>,
) -> Result<(), OpError> {
    if at < TimeCode::ZERO {
        return Err(OpError::NegativeTimelinePosition(at));
    }
    if !doc.has_composite(composite) {
        return Err(OpError::MissingComposite(composite));
    }
    let index = track_index(doc, track)?;
    let clip = Clip::showing(
        doc.next_clip_id()?,
        ClipContent::Composite(composite),
        source,
        at,
    );
    insert_clip(&mut doc.tracks[index], clip);
    Ok(())
}

fn track_index(doc: &Document, id: TrackId) -> Result<usize, OpError> {
    doc.tracks
        .iter()
        .position(|track| track.id == id)
        .ok_or(OpError::MissingTrack(id))
}

fn insert_clip(track: &mut Track, clip: Clip) {
    track.clips.push(clip);
    track.clips.sort_by_key(Clip::placement_key);
}

impl Clip {
    /// Move a selection between frame origins on the same clock. Subtract
    /// absolute sample boundaries before adding the destination boundary.
    pub(crate) fn rebase_placement(
        &mut self,
        from: TimeCode,
        to: TimeCode,
        fps: Rational,
    ) -> Result<(), OpError> {
        self.timeline_start = if let ClipContent::SampleAudio(audio) = &mut self.content {
            let sample = |frame| frame_to_samples(frame, AUDIO_EDIT_RATE, fps);
            audio.at = audio
                .at
                .checked_sub(sample(from))
                .and_then(|offset| sample(to).checked_add(offset))
                .ok_or(OpError::TimeOverflow)?;
            audio.frames(fps)?.start
        } else {
            self.timeline_start
                .checked_sub(from)
                .and_then(|offset| to.checked_add(offset))
                .ok_or(OpError::TimeOverflow)?
        };
        Ok(())
    }
}

fn new_track(id: TrackId, kind: TrackKind, name: Option<String>) -> Track {
    Track {
        id,
        kind,
        name,
        sync_lock: true,
        clips: Vec::new(),
    }
}

fn is_free(doc: &Document, track: &Track, span: &Range<TimeCode>) -> Result<bool, OpError> {
    for clip in &track.clips {
        if clip.timeline_start < span.end && doc.clip_end(clip)? > span.start {
            return Ok(false);
        }
    }
    Ok(true)
}

/// How one audio track reaches the mix, apart from its own id: two tracks with
/// equal routes treat the same signal identically.
#[derive(PartialEq, Eq)]
struct AudioRoute {
    mix: TrackMix,
    bus: Option<crate::AudioBusId>,
    keys: Vec<crate::AudioBusId>,
}

impl AudioRoute {
    fn of(mix: &AudioMix, track: TrackId) -> Self {
        let buses = |member: fn(&crate::AudioBus) -> &Vec<TrackId>| {
            mix.buses
                .iter()
                .filter(move |bus| member(bus).contains(&track))
                .map(|bus| bus.id)
        };
        let mut own = mix.track(track);
        own.track = TrackId::default();
        Self {
            mix: own,
            bus: buses(|bus| &bus.tracks).next(),
            keys: buses(|bus| &bus.ducking_sidechain_tracks).collect(),
        }
    }

    fn is_plain(&self) -> bool {
        self.mix.is_neutral() && self.bus.is_none() && self.keys.is_empty()
    }

    /// Send `track` the same way.
    fn apply(&self, mix: &mut AudioMix, track: TrackId) {
        store_mix(mix, track, self.mix.clone());
        for bus in &mut mix.buses {
            if self.bus == Some(bus.id) {
                bus.tracks.push(track);
            }
            if self.keys.contains(&bus.id) {
                bus.ducking_sidechain_tracks.push(track);
            }
        }
    }
}

fn store_mix(mix: &mut AudioMix, track: TrackId, mut entry: TrackMix) {
    entry.track = track;
    mix.tracks.retain(|existing| existing.track != track);
    if !entry.is_neutral() {
        mix.tracks.push(entry);
        mix.tracks.sort_by_key(|entry| entry.track);
    }
}

/// What `PanLaw::ConstantPower` takes off a centred track, in tenths of a dB.
const CONSTANT_POWER_CENTRE_TENTH_DB: i32 = 30;

const fn is_panned(mix: &TrackMix) -> bool {
    mix.pan_percent != 0 || mix.pan_curve.is_some()
}

fn shift_mix(entry: &mut TrackMix, delta: TimeCode, duration: TimeCode) {
    for curve in [&mut entry.gain_curve, &mut entry.pan_curve]
        .into_iter()
        .flatten()
    {
        *curve = rebase_clip_curve(curve, delta, duration);
    }
}

/// Move the selected clips into a new shot and show it where they were.
///
/// Clips keep their ids, order, effects and timing. The picture goes on a
/// selected video track that keeps it above and below the same clips, topmost
/// first, and the sound on the first selected audio track. Either gets a new
/// track when none has room, or when its tracks were mixed differently and the
/// mix has to go inside.
pub(crate) fn make_composite(
    doc: &mut Document,
    id: CompositeId,
    name: &str,
    clips: &[ClipId],
) -> Result<(), OpError> {
    add_composite(doc, id, name)?;
    validate_clip_selection(doc, clips, 1)?;
    let selected: BTreeSet<_> = clips.iter().copied().collect();
    let mut start = TimeCode(i64::MAX);
    let mut end = TimeCode::ZERO;
    let mut heard = BTreeSet::new();
    for track in &doc.tracks {
        for clip in track
            .clips
            .iter()
            .filter(|clip| selected.contains(&clip.id))
        {
            start = start.min(clip.timeline_start);
            end = end.max(doc.clip_end(clip)?);
            if has_sound(doc, clip) {
                heard.insert(track.id);
            }
        }
    }
    let span = start..end;
    let stacking = Stacking::of(doc, &selected)?;
    let mattes = track_matte::Making::of(doc, &selected)?;
    parenting::check_going(doc, &selected)?;

    unlink_split_groups(doc, &selected);
    let origin = shot_origin(doc, &selected, start)?;
    let moved = move_clips_inside(doc, &selected, &(origin..end))?;

    let routed: Vec<_> = (moved.iter())
        .filter(|track| heard.contains(&track.outer))
        .map(|track| (*track, AudioRoute::of(&doc.audio_mix, track.outer)))
        .collect();
    let of_kind = |kind| routed.iter().filter(move |(track, _)| track.kind == kind);
    // Tracks that were all mixed alike keep that mix outside. Otherwise each
    // one's level, pan and bus go inside with it, picture and sound alike.
    let mix_inside = [TrackKind::Video, TrackKind::Audio].iter().any(|kind| {
        let mut mixes = of_kind(*kind).map(|(_, route)| route);
        let first = mixes.next();
        mixes.any(|mix| Some(mix) != first)
    });

    let mut shown_on = Vec::new();
    for kind in [TrackKind::Video, TrackKind::Audio] {
        let outer: Vec<_> = (moved.iter())
            .filter(|track| track.kind == kind)
            .map(|track| track.outer)
            .collect();
        let Some(last) = outer.last() else {
            continue;
        };
        let (candidates, above) = match kind {
            TrackKind::Video => match &stacking {
                Some(stacking) => (stacking.keeps.clone(), stacking.above),
                None => (outer.clone(), *last),
            },
            TrackKind::Audio => (outer.clone(), *last),
        };
        let route = of_kind(kind).map(|(_, route)| route).next();
        let place = if mix_inside && route.is_some() {
            None
        } else {
            let alike = candidates.into_iter().filter(|track| {
                route.is_none_or(|route| *route == AudioRoute::of(&doc.audio_mix, *track))
            });
            first_free(doc, alike, &span)?
        };
        let shown = match (place, route) {
            (Some(track), _) => track,
            (None, Some(route)) if !mix_inside => {
                let track = insert_track_above(doc, above)?;
                route.apply(&mut doc.audio_mix, track);
                track
            }
            (None, _) => insert_track_above(doc, above)?,
        };
        if kind == TrackKind::Video {
            let alone = (outer.len() == 1).then_some(*last);
            mattes.check(shown, &span, alone)?;
        }
        shown_on.push(shown);
    }
    if mix_inside {
        let playing: Vec<_> = (shown_on.iter().copied())
            .filter(|track| {
                let kind =
                    (doc.tracks.iter().find(|other| other.id == *track)).map(|track| track.kind);
                kind.is_some_and(|kind| of_kind(kind).next().is_some())
            })
            .collect();
        move_mix_inside(doc, &routed, &playing, &span, origin)?;
    }
    let link = (shown_on.len() > 1)
        .then(|| doc.next_link_id())
        .transpose()?;
    for track in shown_on {
        show(doc, track, id, &span, origin, link)?;
    }
    Ok(())
}

/// Whether a clip can be heard at all.
fn has_sound(doc: &Document, clip: &Clip) -> bool {
    match clip.content {
        ClipContent::Media | ClipContent::SampleAudio(_) => doc.clip_plays_media(clip),
        ClipContent::Composite(_) => true,
        _ => false,
    }
}

/// Where a shot made of selected video clips can go so that it stays above and
/// below the same clips they did.
struct Stacking {
    /// Selected video tracks that do, topmost first.
    keeps: Vec<TrackId>,
    /// The track to go directly above when none of them has room.
    above: TrackId,
}

impl Stacking {
    fn of(doc: &Document, selected: &BTreeSet<ClipId>) -> Result<Option<Self>, OpError> {
        let mut layers = Vec::new();
        for (index, track) in doc.tracks.iter().enumerate() {
            for clip in &track.clips {
                if track.kind == TrackKind::Video {
                    let when = clip.timeline_start..doc.clip_end(clip)?;
                    layers.push((index, selected.contains(&clip.id), when));
                }
            }
        }
        let moving: BTreeSet<_> = (layers.iter())
            .filter(|(_, selected, _)| *selected)
            .map(|(index, ..)| *index)
            .collect();
        let Some(topmost) = moving.last().copied() else {
            return Ok(None);
        };
        // Tracks the shot has to stay above, and below.
        let (mut above, mut below) = (None, usize::MAX);
        for (at, _, when) in layers.iter().filter(|(_, selected, _)| *selected) {
            for (other, _, meets) in layers.iter().filter(|(_, selected, _)| !*selected) {
                if when.start < meets.end && meets.start < when.end {
                    match other.cmp(at) {
                        std::cmp::Ordering::Less => above = above.max(Some(*other)),
                        std::cmp::Ordering::Greater => below = below.min(*other),
                        std::cmp::Ordering::Equal => {}
                    }
                }
            }
        }
        // Clips that were on both sides of another cannot be one layer and
        // stay there. The shot then goes where its topmost clip was.
        if above.is_some_and(|above| above >= below) {
            (above, below) = (None, usize::MAX);
        }
        let id = |index: usize| doc.tracks[index].id;
        let keeps: Vec<_> = (moving.iter().rev().copied())
            .filter(|index| Some(*index) > above && *index < below)
            .collect();
        let over = keeps.first().copied().or(above).unwrap_or(topmost);
        Ok(Some(Self {
            keeps: keeps.into_iter().map(id).collect(),
            above: id(over),
        }))
    }
}

/// One track whose selected clips moved into the shot being made.
#[derive(Clone, Copy)]
struct MovedTrack {
    kind: TrackKind,
    /// Where the clips were.
    outer: TrackId,
    /// The shot track they are on now.
    inner: TrackId,
}

/// Rebase a recording directly when it fits. A nested shot also has
/// internal frame boundaries, so preserve their 48 kHz phase together.
fn shot_origin(
    doc: &Document,
    selected: &BTreeSet<ClipId>,
    start: TimeCode,
) -> Result<TimeCode, OpError> {
    if !doc.fps.is_valid() {
        return Err(OpError::TimeOverflow);
    }
    let frames = u64::from(doc.fps.numerator());
    let samples = u64::from(doc.fps.denominator()) * u64::from(AUDIO_EDIT_RATE);
    let period = i64::try_from(frames / crate::audible::gcd(frames, samples))
        .map_err(|_| OpError::TimeOverflow)?;
    let aligned = TimeCode(start.0 - start.0 % period);
    if aligned == start {
        return Ok(start);
    }
    let sample = |frame| frame_to_samples(frame, AUDIO_EDIT_RATE, doc.fps);
    let first = sample(start);
    let mut seen = BTreeSet::new();
    for clip in doc.tracks.iter().flat_map(|track| &track.clips) {
        if !selected.contains(&clip.id) {
            continue;
        }
        if let Some(audio) = clip.sample_audio() {
            let end = audio.frames(doc.fps)?.end;
            let local_end = end.checked_sub(start).ok_or(OpError::TimeOverflow)?;
            if audio.project()?.end > first.saturating_add(sample(local_end)) {
                return Ok(aligned);
            }
        } else if let ClipContent::Composite(id) = clip.content
            && contains_sample_audio(doc, id, &mut seen)
        {
            return Ok(aligned);
        }
    }
    Ok(start)
}

fn contains_sample_audio(
    doc: &Document,
    id: CompositeId,
    seen: &mut BTreeSet<CompositeId>,
) -> bool {
    seen.insert(id)
        && doc.composite_timeline(id).is_some_and(|shot| {
            shot.tracks
                .iter()
                .flat_map(|track| &track.clips)
                .any(|clip| match clip.content {
                    ClipContent::SampleAudio(_) => true,
                    ClipContent::Composite(child) => contains_sample_audio(doc, child, seen),
                    _ => false,
                })
        })
}

/// Move the selected clips onto matching tracks of the last shot.
fn move_clips_inside(
    doc: &mut Document,
    selected: &BTreeSet<ClipId>,
    span: &Range<TimeCode>,
) -> Result<Vec<MovedTrack>, OpError> {
    let mut moved = Vec::new();
    for index in 0..doc.tracks.len() {
        let inner = doc.next_track_id()?;
        let track = &mut doc.tracks[index];
        let (mut inside, outside): (Vec<_>, Vec<_>) = std::mem::take(&mut track.clips)
            .into_iter()
            .partition(|clip| selected.contains(&clip.id));
        track.clips = outside;
        if inside.is_empty() {
            continue;
        }
        for clip in &mut inside {
            clip.rebase_placement(span.start, TimeCode::ZERO, doc.fps)?;
        }
        moved.push(MovedTrack {
            kind: track.kind,
            outer: track.id,
            inner,
        });
        let mut copy = new_track(inner, track.kind, track.name.clone());
        copy.clips = inside;
        let shot = doc.composites.last_mut().expect("the shot being made");
        shot.tracks.push(copy);
    }
    let shot = doc.composites.last_mut().expect("the shot being made");
    shot.duration = span
        .end
        .checked_sub(span.start)
        .ok_or(OpError::TimeOverflow)?;
    let inner = moved
        .iter()
        .map(|track| (track.outer, track.inner))
        .collect();
    let inside = shot.tracks.iter_mut().flat_map(|track| &mut track.clips);
    track_matte::rename(inside, &inner);
    Ok(moved)
}

fn first_free(
    doc: &Document,
    candidates: impl Iterator<Item = TrackId>,
    span: &Range<TimeCode>,
) -> Result<Option<TrackId>, OpError> {
    for id in candidates {
        if is_free(doc, &doc.tracks[track_index(doc, id)?], span)? {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

/// Insert an empty track of the same kind directly above another.
fn insert_track_above(doc: &mut Document, below: TrackId) -> Result<TrackId, OpError> {
    let id = doc.next_track_id()?;
    let index = track_index(doc, below)?;
    let kind = doc.tracks[index].kind;
    doc.tracks.insert(index + 1, new_track(id, kind, None));
    Ok(id)
}

fn show(
    doc: &mut Document,
    track: TrackId,
    composite: CompositeId,
    span: &Range<TimeCode>,
    origin: TimeCode,
    link: Option<LinkId>,
) -> Result<(), OpError> {
    let index = track_index(doc, track)?;
    let local = |frame: TimeCode| frame.checked_sub(origin).ok_or(OpError::TimeOverflow);
    let mut clip = Clip::showing(
        doc.next_clip_id()?,
        ClipContent::Composite(composite),
        local(span.start)?..local(span.end)?,
        span.start,
    );
    clip.link = link;
    insert_clip(&mut doc.tracks[index], clip);
    Ok(())
}

/// Take each track's level, pan and bus into the shot being made, and leave the
/// tracks that play it (`shown_on`) neutral.
fn move_mix_inside(
    doc: &mut Document,
    routed: &[(MovedTrack, AudioRoute)],
    shown_on: &[TrackId],
    span: &Range<TimeCode>,
    origin: TimeCode,
) -> Result<(), OpError> {
    let refuse = |reason| Err(OpError::CompositeNotMakeable { reason });
    let duration = span.end.checked_sub(origin).ok_or(OpError::TimeOverflow)?;
    let every = |member: &dyn Fn(&AudioRoute) -> bool| routed.iter().all(|(_, r)| member(r));
    let any = |member: &dyn Fn(&AudioRoute) -> bool| routed.iter().any(|(_, r)| member(r));

    // Ducking follows one track's level. Say so where a shot would lose the
    // track it follows, or have it follow more than it did.
    let stays = |tracks: &[TrackId]| -> Result<bool, OpError> {
        for track in tracks {
            if !is_free(doc, &doc.tracks[track_index(doc, *track)?], span)? {
                return Ok(true);
            }
        }
        Ok(false)
    };
    for bus in &doc.audio_mix.buses {
        let keyed = |route: &AudioRoute| route.keys.contains(&bus.id);
        if any(&keyed) && !every(&keyed) && stays(&bus.tracks)? {
            return refuse("some of its tracks, but not all, duck something that stays outside");
        }
        let carried = |route: &AudioRoute| route.bus == Some(bus.id);
        if any(&carried) && !every(&carried) && stays(&bus.ducking_sidechain_tracks)? {
            return refuse("one of its tracks ducks under something that stays outside");
        }
    }

    let inside = |tracks: &[TrackId]| -> Vec<TrackId> {
        (routed.iter())
            .filter(|(moved, _)| tracks.contains(&moved.outer))
            .map(|(moved, _)| moved.inner)
            .collect()
    };
    let kind_of = |doc: &Document, id| doc.tracks.iter().find(|t| t.id == id).map(|t| t.kind);
    // A solo inside only silences the shot's other tracks, so the shot itself
    // must be soloed to be heard where its soloed track was.
    let soloed: Vec<_> = (shown_on.iter())
        .filter(|track| {
            let kind = kind_of(doc, **track);
            (routed.iter()).any(|(moved, route)| Some(moved.kind) == kind && route.mix.solo)
        })
        .copied()
        .collect();
    let outer = &mut doc.audio_mix;
    let shot = doc.composites.last_mut().expect("the shot being made");
    for (moved, route) in routed {
        let mut mix = route.mix.clone();
        shift_mix(&mut mix, origin, duration);
        store_mix(&mut shot.audio_mix, moved.inner, mix);
    }
    // Panned tracks need the project's law inside, so its centre level is
    // taken twice. This restores it to within a hundredth of a decibel.
    let law_inside = outer.pan_law != PanLaw::Balance && any(&|route| is_panned(&route.mix));
    if law_inside {
        shot.audio_mix.pan_law = outer.pan_law;
    }
    for track in shown_on {
        let mut mix = TrackMix::neutral(*track);
        mix.solo = soloed.contains(track);
        if law_inside {
            mix.gain_tenth_db = CONSTANT_POWER_CENTRE_TENTH_DB;
        }
        store_mix(outer, *track, mix);
    }
    for bus in &mut outer.buses {
        if every(&|route| route.keys.contains(&bus.id)) {
            bus.ducking_sidechain_tracks.extend(shown_on);
        }
        if every(&|route| route.bus == Some(bus.id)) {
            bus.tracks.extend(shown_on);
            continue;
        }
        let tracks = inside(&bus.tracks);
        if tracks.is_empty() {
            continue;
        }
        let mut copy = bus.clone();
        copy.tracks = tracks;
        copy.ducking_sidechain_tracks = inside(&bus.ducking_sidechain_tracks);
        if copy.ducking_sidechain_tracks.is_empty() {
            copy.effects.retain(|effect| effect.name != "audio_ducking");
        }
        if let Some(curve) = &mut copy.gain_curve {
            *curve = rebase_clip_curve(curve, origin, duration);
        }
        for curve in copy
            .effects
            .iter_mut()
            .flat_map(|effect| effect.keyframes.values_mut())
        {
            *curve = rebase_clip_curve(curve, origin, duration);
        }
        shot.audio_mix.buses.push(copy);
    }
    Ok(())
}

/// A link group cannot span two timelines: clips leaving a group are unlinked
/// from it, and so is a clip left behind on its own.
fn unlink_split_groups(doc: &mut Document, selected: &BTreeSet<ClipId>) {
    let mut groups: BTreeMap<LinkId, (usize, usize)> = BTreeMap::new();
    for clip in doc.tracks.iter().flat_map(|track| &track.clips) {
        if let Some(link) = clip.link {
            let (inside, outside) = groups.entry(link).or_default();
            if selected.contains(&clip.id) {
                *inside += 1;
            } else {
                *outside += 1;
            }
        }
    }
    for clip in doc.tracks.iter_mut().flat_map(|track| &mut track.clips) {
        let Some((inside, outside)) = clip.link.and_then(|link| groups.get(&link)) else {
            continue;
        };
        if *inside > 0 && *outside > 0 && (selected.contains(&clip.id) || *outside == 1) {
            clip.link = None;
        }
    }
}

/// Replace clips showing a shot with copies of what they show.
///
/// The shot stays in the project. Anything the copies could not reproduce,
/// such as an effect on the whole shot, is refused rather than dropped. The
/// layers are then on this timeline like any others, so blend modes and
/// adjustments among them reach what lies below.
pub(crate) fn break_composite(doc: &mut Document, clips: &[ClipId]) -> Result<(), OpError> {
    validate_clip_selection(doc, clips, 1)?;
    let shown: Vec<(TrackId, Clip)> = doc
        .tracks
        .iter()
        .flat_map(|track| track.clips.iter().map(move |clip| (track.id, clip)))
        .filter(|(_, clip)| clips.contains(&clip.id))
        .map(|(track, clip)| (track, clip.clone()))
        .collect();
    let id = check_breakable(doc, &shown)?;
    let first = &shown[0].1;
    let window = first.source_range.clone();
    let at = first.timeline_start;
    let until = TimeCode(at.0.saturating_add(window.end.0 - window.start.0));

    let mut inside = doc.opened_at(id).ok_or(OpError::MissingComposite(id))?;
    check_cuts(&inside, &window, first.id)?;
    for track in 0..inside.tracks.len() {
        let track = inside.tracks[track].id;
        let past = inside.duration.max(window.end).0.saturating_add(1);
        for range in [TimeCode::ZERO..window.start, window.end..TimeCode(past)] {
            clear_track_range(&mut inside, track, range, TitleEnds::Cut)?;
        }
    }

    let mut links = BTreeMap::new();
    let mut landed = BTreeMap::new();
    let mut pairs = BTreeMap::new();
    for (outer, _) in &shown {
        let kind = doc.tracks[track_index(doc, *outer)?].kind;
        let shapes = track_matte::used_during(doc.timeline(), *outer, &(at..until))?;
        let outer_route = AudioRoute::of(&doc.audio_mix, *outer);
        let mut below = *outer;
        let mut first = true;
        for track in &inside.tracks {
            // An empty track still matters to a clip that uses it as a matte.
            let used = inside.timeline().matte_users(track.id).next().is_some();
            if track.kind != kind || (track.clips.is_empty() && !used) {
                continue;
            }
            let route = AudioRoute::of(&inside.audio_mix, track.id);
            let silent = !inside.track_audible(track.id);
            // The lowest layer fits where the shot was. The rest go above it.
            let target = if first && route.is_plain() && !silent {
                *outer
            } else {
                let target = insert_track_above(doc, below)?;
                let index = track_index(doc, target)?;
                doc.tracks[index].name.clone_from(&track.name);
                outer_route.apply(&mut doc.audio_mix, target);
                if !route.is_plain() || silent {
                    let mut mix = route.mix.clone();
                    mix.solo = false;
                    mix.mute |= silent;
                    shift_mix(
                        &mut mix,
                        TimeCode(window.start.0 - at.0),
                        doc.duration.max(until),
                    );
                    store_mix(&mut doc.audio_mix, target, mix);
                }
                target
            };
            if shapes && target != *outer {
                return Err(OpError::CompositeNotBreakable {
                    clip: shown[0].1.id,
                    reason: "another clip uses its track as a matte, and its layers would not fit on one track",
                });
            }
            landed.insert(track.id, target);
            first = false;
            below = target;
            for clip in &track.clips {
                let mut copy = clip.clone();
                copy.id = doc.next_clip_id()?;
                pairs.insert(clip.id, copy.id);
                copy.rebase_placement(window.start, at, doc.fps)?;
                if copy.sample_audio().is_some() && doc.clip_end(&copy)? > until {
                    return Err(OpError::CompositeNotBreakable {
                        clip: shown[0].1.id,
                        reason: "the recording would extend past the end of the shot",
                    });
                }
                if let Some(link) = clip.link {
                    let fresh = match links.get(&link) {
                        Some(fresh) => *fresh,
                        None => doc.next_link_id()?,
                    };
                    links.insert(link, fresh);
                    copy.link = Some(fresh);
                }
                let index = track_index(doc, target)?;
                insert_clip(&mut doc.tracks[index], copy);
            }
        }
    }
    let copies = doc.tracks.iter_mut().flat_map(|track| &mut track.clips);
    track_matte::rename(copies, &landed);
    parenting::after_break(doc, &pairs, shown[0].1.id)?;
    let gone = clips.iter().copied().collect();
    parenting::hand_over(doc, &gone, &pairs.values().copied().collect());
    // Last, so that no copy takes the id of a clip it replaces.
    for track in &mut doc.tracks {
        track.clips.retain(|clip| !gone.contains(&clip.id));
    }
    Ok(())
}

/// Refuse to cut a shot's contents where a fade or transition is under way:
/// what is left of one cannot be written as a shorter one.
fn check_cuts(inside: &Document, window: &Range<TimeCode>, shown: ClipId) -> Result<(), OpError> {
    for clip in inside.tracks.iter().flat_map(|track| &track.clips) {
        let end = inside.clip_end(clip)?;
        let transition =
            (clip.transition_in.as_ref()).map_or(TimeCode::ZERO, |transition| transition.duration);
        let title = clip.content.title();
        let fade_in = (clip.audio_fade_in_frames)
            .max(transition)
            .max(title.map_or(TimeCode::ZERO, |title| title.fade_in_frames));
        let fade_out = (clip.audio_fade_out_frames)
            .max(title.map_or(TimeCode::ZERO, |title| title.fade_out_frames));
        let cuts = |at: TimeCode| clip.timeline_start < at && at < end;
        if (cuts(window.start) && window.start.0 - clip.timeline_start.0 < fade_in.0)
            || (cuts(window.end) && end.0 - window.end.0 < fade_out.0)
        {
            return Err(OpError::CompositeNotBreakable {
                clip: shown,
                reason: "it is trimmed part-way through a fade or transition inside it",
            });
        }
    }
    Ok(())
}

/// Whether copies of the contents can stand in for these clips exactly.
fn check_breakable(doc: &Document, shown: &[(TrackId, Clip)]) -> Result<CompositeId, OpError> {
    let first = &shown[0].1;
    let ClipContent::Composite(id) = first.content else {
        return Err(OpError::NotACompositeClip(first.id));
    };
    let shot = doc.composite(id).ok_or(OpError::MissingComposite(id))?;
    let mut kinds = BTreeSet::new();
    for (track, clip) in shown {
        let refuse = |reason| {
            Err(OpError::CompositeNotBreakable {
                clip: clip.id,
                reason,
            })
        };
        if clip.content != first.content {
            return Err(OpError::NotACompositeClip(clip.id));
        }
        if clip.timeline_start != first.timeline_start || clip.source_range != first.source_range {
            return refuse("its picture and sound no longer line up");
        }
        let kind = doc.tracks[track_index(doc, *track)?].kind;
        let audio = kind == TrackKind::Audio;
        if !kinds.insert(audio) {
            return refuse("it was selected together with another copy of the shot");
        }
        if !clip.plays_in_real_time() {
            return refuse("its speed was changed");
        }
        if !clip.enabled || clip.enabled_curve.is_some() {
            return refuse("it is turned off for some or all of its length");
        }
        if clip.transition_in.is_some() {
            return refuse("it has a transition");
        }
        if !audio && (!clip.effects.is_empty() || !clip.blend_mode.is_normal()) {
            return refuse("it has effects or a blend mode of its own");
        }
        if clip.track_matte.is_some() {
            return refuse("it has a track matte of its own");
        }
        if clip.parent.is_some() {
            return refuse("it follows another clip, or keeps an offset to one");
        }
        let heard = (shot.tracks.iter())
            .filter(|track| track.kind == kind)
            .flat_map(|track| &track.clips)
            .any(|clip| has_sound(doc, clip));
        if heard
            && (clip.audio_gain_tenth_db != 0
                || clip.audio_gain_curve.is_some()
                || clip.audio_fade_in_frames != TimeCode::ZERO
                || clip.audio_fade_out_frames != TimeCode::ZERO)
        {
            return refuse("it has a volume change or a fade of its own");
        }
        if shot.fps != doc.fps || (!audio && shot.resolution != doc.resolution) {
            return refuse("the shot's frame rate or size differs from this timeline's");
        }
        if heard {
            let mix = &shot.audio_mix;
            let mixed = !mix.tracks.is_empty();
            if !mix.buses.is_empty() || !mix.master.is_neutral() {
                return refuse("the shot has audio buses or a master chain of its own");
            }
            // The two pan laws only combine into one when the shot's is neutral.
            let one_law = mix.pan_law == PanLaw::Balance
                && (doc.audio_mix.pan_law == PanLaw::Balance || !mix.tracks.iter().any(is_panned));
            if !one_law || (mixed && !AudioRoute::of(&doc.audio_mix, *track).is_plain()) {
                return refuse("both the shot's tracks and this track change its sound");
            }
        }
    }
    Ok(id)
}
