//! Composite shots in the app: which one is open, and making, showing and
//! breaking them apart.
//!
//! The project itself is always kept at its main timeline, which is what is
//! saved, exported and handed to agents. While a shot is open the editing
//! surfaces are given [`ProjectSession::view`] instead: the same project with
//! the shot's tracks, rate, size, markers and mix where the main timeline's
//! were. They need no knowledge of shots, and every edit they plan is
//! addressed to the shot in one place, [`ProjectSession::send_manual_to`].

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::sync::Arc;

use eframe::egui;
use kinewright_core::{
    ClipContent, ClipId, Command, CompositeId, Document, FrameSampling, IncidentSubject,
    MAIN_TIMELINE, OpError, Operation, TimeCode, TimeRemap, Track, TrackId, TrackKind,
    clip_time_map,
};

use crate::{
    app::KinewrightApp,
    icons::{self, Icon},
    project::ProjectSession,
    selection::Selection,
    theme::{self, color, space, type_size},
    timeline_ui::{format_timecode, linked_members, nominal_fps},
};

pub(crate) const MAIN_TIMELINE_NAME: &str = "Main timeline";
/// How long a shot with nothing in it yet is shown for, in seconds.
const EMPTY_SHOT_SECONDS: i64 = 5;
const THUMBNAIL_WIDTH: u32 = 256;

/// Which shot of a project is open, and what is remembered about the others.
#[derive(Default)]
pub(crate) struct OpenShots {
    /// The open shot last, and the shots it was opened through before it.
    /// Empty at the main timeline.
    path: Vec<CompositeId>,
    /// The project opened at the last shot in `path`: `Some` exactly while one
    /// is open. Rebuilt when the project or the path changes, never per frame.
    view: Option<Arc<Document>>,
    /// Where the person was on each timeline that is not on screen.
    places: BTreeMap<CompositeId, Place>,
    /// A step asked for while drawing. It is taken before the next frame, so
    /// everything drawn in one frame reads and edits one timeline.
    wanted: Option<Step>,
    /// The shot being made, until the project shows it.
    making: Option<CompositeId>,
    /// The name field that should take the keyboard.
    name_focus: Option<(NameField, CompositeId)>,
    /// The name being typed, and where.
    name_draft: Option<(NameField, CompositeId, String)>,
    /// Clips the person chose to keep silent.
    silent: BTreeSet<ClipId>,
    /// Counts up when a shot's picture may have changed.
    drawn: BTreeMap<CompositeId, u64>,
    thumbnails: BTreeMap<CompositeId, Thumbnail>,
    /// The shot whose thumbnail is being rendered.
    rendering: Option<CompositeId>,
}

/// Where a shot's name can be edited. Both can be on screen for one shot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NameField {
    Bin,
    Inspector,
}

#[derive(Clone)]
struct Place {
    position: TimeCode,
    zoom: f32,
    zoom_target: f32,
    scroll_target: f32,
    selection: Selection,
}

impl Default for Place {
    fn default() -> Self {
        Self {
            position: TimeCode::ZERO,
            zoom: 6.0,
            zoom_target: 6.0,
            scroll_target: 0.0,
            selection: Selection::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Step {
    path: Vec<CompositeId>,
    /// Where to put the playhead, or `None` for where it was last time.
    at: Option<TimeCode>,
    /// The clip to select there, or `None` for what was selected last time.
    select: Option<ClipId>,
}

struct Thumbnail {
    drawn: u64,
    /// `None` when the shot could not be drawn.
    texture: Option<egui::TextureHandle>,
}

/// `command` with every edit in it addressed to `timeline`. Undo and redo name
/// history rather than a timeline, and an edit that already names its shot
/// keeps it.
pub(crate) fn addressed(command: Command, timeline: CompositeId) -> Command {
    let inside = |operations: Vec<Operation>| {
        operations
            .into_iter()
            .map(|operation| operation.inside(timeline))
            .collect()
    };
    match command {
        Command::Do(operation) => Command::Do(operation.inside(timeline)),
        Command::DoBatch(operations) => Command::DoBatch(inside(operations)),
        Command::DoBatchCoalesced {
            operations,
            coalesce_key,
        } => Command::DoBatchCoalesced {
            operations: inside(operations),
            coalesce_key,
        },
        Command::DoIfRevision {
            expected,
            operation,
            token,
        } => Command::DoIfRevision {
            expected,
            operation: operation.inside(timeline),
            token,
        },
        Command::DoBatchIfRevision {
            expected,
            operations,
        } => Command::DoBatchIfRevision {
            expected,
            operations: inside(operations),
        },
        other @ (Command::Undo | Command::Redo | Command::Query(_)) => other,
    }
}

impl ProjectSession {
    /// The timeline on screen, as a whole project: `document` itself at the
    /// main timeline, or the project opened at the open shot.
    pub(crate) fn view(&self) -> &Arc<Document> {
        self.shots.view.as_ref().unwrap_or(&self.document)
    }

    /// The timeline on screen: the open shot, or [`MAIN_TIMELINE`].
    pub(crate) fn open_timeline(&self) -> CompositeId {
        // Read from the view, so an edit always goes where it was planned.
        self.shots
            .view
            .as_ref()
            .map_or(MAIN_TIMELINE, |view| view.timeline_id())
    }

    pub(crate) fn open_path(&self) -> &[CompositeId] {
        &self.shots.path
    }

    /// Take the project's new state. Returns whether the timeline on screen is
    /// now another one, because the open shot no longer exists.
    pub(crate) fn adopt_document(&mut self, document: Arc<Document>) -> bool {
        self.note_drawn_shots(&document);
        self.document = document;
        let open = self.open_timeline();
        let document = &self.document;
        self.shots.path.retain(|shot| document.has_composite(*shot));
        self.shots
            .places
            .retain(|shot, _| *shot == MAIN_TIMELINE || document.has_composite(*shot));
        self.build_view();
        self.keep_fitting_tool();
        if self.open_timeline() == open {
            return false;
        }
        self.enter_place(None);
        true
    }

    /// Names the project and the timeline on screen, for measurements of a
    /// frame: every timeline has its own frame 0. The project's own id at the
    /// main timeline.
    pub(crate) fn screen_id(&self) -> u64 {
        self.id ^ (self.open_timeline().0 << 32)
    }

    /// One timeline of the project as a whole project, on screen or not.
    pub(crate) fn timeline_view(&self, timeline: CompositeId) -> Option<Arc<Document>> {
        if timeline == self.open_timeline() {
            Some(Arc::clone(self.view()))
        } else if timeline == MAIN_TIMELINE {
            Some(Arc::clone(&self.document))
        } else {
            self.document.opened_at(timeline).map(Arc::new)
        }
    }

    /// The timeline that holds a clip.
    pub(crate) fn timeline_with_clip(&self, clip: ClipId) -> Option<CompositeId> {
        self.document.timeline_of_clip(clip)
    }

    fn build_view(&mut self) {
        self.shots.view = self
            .shots
            .path
            .last()
            .and_then(|shot| self.document.opened_at(*shot))
            .map(Arc::new);
    }

    /// Go to the timeline at the end of `path`. Returns whether that is
    /// another timeline than the one on screen.
    fn go_to(&mut self, path: Vec<CompositeId>, at: Option<TimeCode>) -> bool {
        if path.iter().any(|shot| !self.document.has_composite(*shot)) {
            return false;
        }
        let open = self.open_timeline();
        let to = path.last().copied().unwrap_or(MAIN_TIMELINE);
        if to == open {
            self.shots.path = path;
            if let Some(at) = at {
                self.position = at;
                self.keep_position_inside();
            }
            return false;
        }
        let place = Place {
            position: self.position,
            zoom: self.pixels_per_frame,
            zoom_target: self.timeline_zoom_target,
            scroll_target: self.timeline_scroll_target,
            selection: self.selection(),
        };
        self.shots.places.insert(open, place);
        self.shots.path = path;
        self.build_view();
        self.enter_place(at);
        true
    }

    /// Put the timeline now on screen back the way the person left it.
    fn enter_place(&mut self, at: Option<TimeCode>) {
        let place = self
            .shots
            .places
            .remove(&self.open_timeline())
            .unwrap_or_default();
        self.position = at.unwrap_or(place.position);
        self.pixels_per_frame = place.zoom;
        self.timeline_zoom_target = place.zoom_target;
        self.timeline_scroll_target = place.scroll_target;
        let selection = place.selection.still_in(self.view());
        self.set_selection(selection);
        self.selected_marker = None;
        self.title_text_draft = None;
        self.title_text_focus = None;
        self.marker_label_draft = None;
        self.transcript_selection = None;
        self.envelope_hover = None;
        self.key_lane_hover = None;
        self.keep_position_inside();
        self.reconcile_source_state();
    }

    /// Hold the playhead inside the timeline on screen.
    pub(crate) fn keep_position_inside(&mut self) {
        let last = self.view().duration.0.saturating_sub(1).max(0);
        self.position = TimeCode(self.position.0.clamp(0, last));
    }

    /// Move the main timeline's playhead, whether or not it is on screen.
    pub(crate) fn set_main_position(&mut self, at: TimeCode) {
        if self.open_timeline() == MAIN_TIMELINE {
            self.position = at;
        } else {
            self.shots.places.entry(MAIN_TIMELINE).or_default().position = at;
        }
    }

    /// The main timeline's playhead, whether or not it is on screen.
    pub(crate) fn main_position(&self) -> TimeCode {
        if self.open_timeline() == MAIN_TIMELINE {
            self.position
        } else {
            self.shots
                .places
                .get(&MAIN_TIMELINE)
                .map_or(TimeCode::ZERO, |place| place.position)
        }
    }

    /// What certified playback shows: `inputs`, at the open shot.
    pub(crate) fn certified_view(
        &self,
        inputs: Arc<kinewright_media::owned_io::PlaybackInputs>,
    ) -> Option<Arc<kinewright_media::owned_io::PlaybackInputs>> {
        match &self.shots.view {
            None => Some(inputs),
            Some(view) => inputs.with_document(Arc::clone(view)).ok().map(Arc::new),
        }
    }

    /// Note which shots' pictures `next` may have changed.
    fn note_drawn_shots(&mut self, next: &Document) {
        let previous = Arc::clone(&self.document);
        let media_changed = previous.media_pool != next.media_pool
            || previous.lut_assets != next.lut_assets
            || previous.model_assets != next.model_assets;
        for shot in &next.composites {
            if media_changed || previous.composite(shot.id) != Some(shot) {
                *self.shots.drawn.entry(shot.id).or_default() += 1;
            }
        }
        let shots = &mut self.shots;
        shots.drawn.retain(|shot, _| next.has_composite(*shot));
        shots.thumbnails.retain(|shot, _| next.has_composite(*shot));
    }
}

/// The shot frame that a clip shows at `at`, a position on the clip's own
/// timeline. The nearest one when `at` is outside the clip.
fn frame_shown(document: &Document, clip: ClipId, at: TimeCode) -> Option<(CompositeId, TimeCode)> {
    let clip = document.clip(clip)?;
    let shot = clip.content.pictured_shot()?;
    let last = document
        .clip_duration(clip)
        .ok()?
        .0
        .saturating_sub(1)
        .max(0);
    let into = at.0.saturating_sub(clip.timeline_start.0).clamp(0, last);
    let rate = document.composite_fps(shot)?;
    if clip.content.model_screen().is_some() {
        let source = clip.source_range.start.checked_add(TimeCode(into))?;
        let frame = kinewright_core::map_frames_with_rounding(
            source,
            document.fps,
            rate,
            kinewright_core::FrameRounding::Floor,
        )
        .ok()?;
        let end = document.composite_timeline(shot)?.duration.0;
        return Some((shot, TimeCode(frame.0.min(end.saturating_sub(1).max(0)))));
    }
    let map = clip_time_map(rate, clip).ok()?;
    let moment = map.moment(&clip.source_range, TimeCode(into), document.fps);
    Some((shot, moment.ok()?.frame))
}

/// The first unused "Composite shot" name.
pub(crate) fn default_name(document: &Document) -> String {
    (1..=document.composites.len() + 2)
        .map(|number| format!("Composite shot {number}"))
        .find(|name| {
            !document.composites.iter().any(|shot| shot.name == *name)
                && document
                    .opened
                    .as_ref()
                    .is_none_or(|open| open.name != *name)
        })
        .expect("one more name than there are shots leaves one free")
}

/// Whether a shot has sound on its tracks of `kind`. A clip on a video track
/// plays what is on the shot's video tracks, and one on an audio track plays
/// what is on its audio tracks.
pub(crate) fn has_sound(document: &Document, shot: CompositeId, kind: TrackKind) -> bool {
    let mut seen = BTreeSet::new();
    let mut waiting = vec![shot];
    while let Some(next) = waiting.pop() {
        let Some(shot) = document
            .composite_timeline(next)
            .filter(|_| seen.insert(next))
        else {
            continue;
        };
        for clip in shot
            .tracks
            .iter()
            .filter(|track| track.kind == kind)
            .flat_map(|track| &track.clips)
        {
            match &clip.content {
                ClipContent::Media if document.clip_plays_media(clip) => return true,
                ClipContent::Composite(inner) => waiting.push(*inner),
                _ => {}
            }
        }
    }
    false
}

/// How many times a shot is used, on every timeline. A picture and the sound
/// linked to it are one use.
fn times_used(document: &Document, shot: CompositeId) -> usize {
    document
        .timelines()
        .map(|timeline| {
            let mut linked = BTreeSet::new();
            timeline
                .tracks
                .iter()
                .flat_map(|track| &track.clips)
                .filter(|clip| clip.content.pictured_shot() == Some(shot))
                .filter(|clip| {
                    clip.link
                        .is_none_or(|link| linked.insert((link, clip.timeline_start)))
                })
                .count()
        })
        .sum()
}

fn new_track(id: TrackId, kind: TrackKind) -> Operation {
    Operation::AddTrack {
        track: Track {
            id,
            kind,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        },
    }
}

/// A track of `kind` with room across `span`: the topmost video track or the
/// first audio track that has it.
fn free_track(document: &Document, kind: TrackKind, span: &Range<TimeCode>) -> Option<TrackId> {
    let free = |track: &&Track| {
        track.kind == kind && document.timeline().has_room_for_a_layer(track, span)
    };
    match kind {
        TrackKind::Video => document.tracks.iter().rev().find(free),
        TrackKind::Audio => document.tracks.iter().find(free),
    }
    .map(|track| track.id)
}

/// Show a shot at `at`, with its sound beside it when it has any.
fn place_operations(
    document: &Document,
    shot: CompositeId,
    at: TimeCode,
) -> Result<Vec<Operation>, OpError> {
    let timeline = document
        .composite_timeline(shot)
        .ok_or(OpError::MissingComposite(shot))?;
    let duration = if timeline.duration > TimeCode::ZERO {
        timeline.duration
    } else {
        TimeCode(i64::from(nominal_fps(timeline.fps).max(1)) * EMPTY_SHOT_SECONDS)
    };
    let mut working = document.clone();
    let mut operations = Vec::new();
    let mut placed = Vec::new();
    let mut kinds = vec![TrackKind::Video];
    if has_sound(document, shot, TrackKind::Audio) {
        kinds.push(TrackKind::Audio);
    }
    for kind in kinds {
        let (steps, clip) = show_on_free_track(&working, kind, shot, at, TimeCode::ZERO..duration)?;
        for step in steps {
            step.apply(&mut working)?;
            operations.push(step);
        }
        placed.push(clip);
    }
    if placed.len() > 1 {
        operations.push(Operation::LinkClips { clips: placed });
    }
    Ok(operations)
}

/// The operations that show a shot on the first free track of `kind`, making
/// one when none is free, and the id the clip gets.
fn show_on_free_track(
    document: &Document,
    kind: TrackKind,
    shot: CompositeId,
    at: TimeCode,
    source: Range<TimeCode>,
) -> Result<(Vec<Operation>, ClipId), OpError> {
    let fps = document
        .composite_fps(shot)
        .ok_or(OpError::MissingComposite(shot))?;
    let duration = kinewright_core::map_source_range_to_project(source.clone(), fps, document.fps)
        .map_err(|_| OpError::TimeOverflow)?;
    let span = at..at.checked_add(duration).ok_or(OpError::TimeOverflow)?;
    let mut operations = Vec::new();
    let track = if let Some(track) = free_track(document, kind, &span) {
        track
    } else {
        let track = document.next_track_id()?;
        operations.push(new_track(track, kind));
        track
    };
    operations.push(Operation::AddCompositeClip {
        track,
        composite: shot,
        at,
        source,
    });
    Ok((operations, document.next_clip_id()?))
}

/// The clips on the open timeline that show a shot whose sound nothing here
/// plays, topmost track first.
fn unheard(document: &Document) -> impl Iterator<Item = (ClipId, CompositeId)> + '_ {
    let span = |clip: &kinewright_core::Clip| {
        let start = clip.timeline_start.0;
        let duration = document.clip_duration(clip).map_or(0, |value| value.0);
        start..start.saturating_add(duration)
    };
    document
        .tracks
        .iter()
        .rev()
        .filter(|track| track.kind == TrackKind::Video)
        .flat_map(|track| &track.clips)
        .filter_map(|clip| Some((clip, clip.content.composite()?)))
        .filter(|(_, shot)| has_sound(document, *shot, TrackKind::Audio))
        .filter(move |(clip, shot)| {
            let shown = span(clip);
            !document
                .tracks
                .iter()
                .filter(|track| track.kind == TrackKind::Audio)
                .flat_map(|track| &track.clips)
                .any(|other| {
                    let heard = span(other);
                    other.content.composite() == Some(*shot)
                        && heard.start < shown.end
                        && shown.start < heard.end
                })
        })
        .map(|(clip, shot)| (clip.id, shot))
}

/// Play a shot's sound beside the clip that shows its picture, linked to it.
fn sound_operations(document: &Document, picture: ClipId) -> Result<Vec<Operation>, OpError> {
    let clip = document
        .clip(picture)
        .ok_or(OpError::MissingClip(picture))?;
    let shot = clip
        .content
        .composite()
        .ok_or(OpError::NotACompositeClip(picture))?;
    let (mut operations, sound) = show_on_free_track(
        document,
        TrackKind::Audio,
        shot,
        clip.timeline_start,
        clip.source_range.clone(),
    )?;
    if let Some(remap) = &clip.time_remap {
        let mut remap = TimeRemap::clone(remap);
        remap.sampling = FrameSampling::Nearest;
        operations.push(Operation::SetClipTimeRemap { clip: sound, remap });
    } else if clip.speed_percent != 100 {
        operations.push(Operation::SetClipSpeed {
            clip: sound,
            speed_percent: clip.speed_percent,
        });
    }
    let mut clips: Vec<ClipId> = linked_members(document, picture)
        .into_iter()
        .map(|(_, clip)| clip.id)
        .collect();
    clips.push(sound);
    operations.push(Operation::LinkClips { clips });
    Ok(operations)
}

/// Why core refused an edit to a shot, for a person.
pub(crate) fn refusal(document: &Document, error: &OpError) -> String {
    let name = |shot: &CompositeId| {
        document.composite_name(*shot).map_or_else(
            || "This shot".to_owned(),
            |name| format!("\u{201c}{name}\u{201d}"),
        )
    };
    match error {
        OpError::CompositeNotBreakable { reason, .. } => {
            format!("This shot cannot be broken apart: {reason}.")
        }
        OpError::CompositeNotMakeable { reason } => {
            format!("These clips cannot become one shot: {reason}.")
        }
        OpError::CompositeContainsItself(shot) => {
            format!("{} cannot be placed inside itself.", name(shot))
        }
        OpError::CompositeTooDeep { limit } => {
            format!("Shots can be placed inside each other at most {limit} deep.")
        }
        OpError::CompositeTooManyLayers { limit } => format!(
            "That would stack more than {limit} layers in one frame, counting the shots inside."
        ),
        OpError::CompositeTooManyClips { limit } => format!(
            "The shots on this timeline would come to more than {limit} clips, counting each use."
        ),
        OpError::CompositeInUse(shot) => format!(
            "{} is still used on a timeline. Delete the clips that show it first.",
            name(shot)
        ),
        OpError::MissingComposite(_) => "This shot no longer exists.".to_owned(),
        OpError::InvalidCompositeName(_) => format!(
            "Give the shot a name of 1 to {} characters.",
            kinewright_core::COMPOSITE_NAME_MAX_BYTES
        ),
        OpError::NotACompositeClip(_) => {
            "Select one composite shot, with its sound if it has any.".to_owned()
        }
        OpError::InvalidTrackMatte { reason, .. } => {
            format!("That track matte cannot be used: {reason}.")
        }
        OpError::InvalidClipParent { reason, .. } => {
            format!("That parent cannot be used: {reason}.")
        }
        OpError::MissingClipParent { .. } => {
            "Another layer follows a clip that would go. Clear its parent first.".to_owned()
        }
        other => other.to_string(),
    }
}

impl KinewrightApp {
    /// Send edits to the open timeline, or say in plain words why they cannot
    /// be made. Core gives the same answer, but later and in its own terms.
    fn send_shot_edit(&mut self, operations: Result<Vec<Operation>, OpError>) -> bool {
        let document = Arc::clone(self.focused().view());
        let at = self.focused().position;
        let planned = operations.and_then(|operations| {
            let operations = crate::parent_ui::letting_go(&document, at, operations);
            let mut working = Document::clone(&document);
            for operation in &operations {
                operation.apply(&mut working)?;
            }
            Ok(operations)
        });
        match planned {
            Ok(mut operations) if operations.len() == 1 => {
                self.send_operation(operations.remove(0));
                true
            }
            Ok(operations) => {
                self.send_planned_operations(operations);
                true
            }
            Err(error) => {
                self.status = refusal(&document, &error);
                false
            }
        }
    }

    /// Whether the next frame shows another timeline.
    pub(crate) fn step_wanted(&self) -> bool {
        self.focused().shots.wanted.is_some()
    }

    /// Ask to go to another timeline before the next frame.
    fn want_step(&mut self, path: Vec<CompositeId>, at: Option<TimeCode>) {
        self.focused_mut().shots.wanted = Some(Step {
            path,
            at,
            select: None,
        });
    }

    /// Select the last clip of `clips`, opening the shots of those before it.
    /// The first is on the main timeline, which must be on screen.
    pub(crate) fn reveal_clip(&mut self, clips: &[ClipId]) {
        let session = self.focused();
        let (mut document, mut at) = (Arc::clone(session.view()), session.position);
        let mut path = Vec::new();
        let Some((&select, around)) = clips.split_last() else {
            return;
        };
        for clip in around {
            let Some((shot, shown)) = frame_shown(&document, *clip, at) else {
                return;
            };
            let Some(inside) = session.document.opened_at(shot) else {
                return;
            };
            (document, at) = (Arc::new(inside), shown);
            path.push(shot);
        }
        let main = around.first().copied().unwrap_or(select);
        self.focused_mut().set_selection(Selection::one(main));
        self.focused_mut().shots.wanted = Some(Step {
            path,
            at: Some(at),
            select: Some(select),
        });
    }

    /// Open the shot a clip shows, at the moment under the playhead.
    pub(crate) fn open_shot_in_clip(&mut self, clip: ClipId) {
        let session = self.focused();
        let Some((shot, at)) = frame_shown(session.view(), clip, session.position) else {
            return;
        };
        let mut path = session.open_path().to_vec();
        path.push(shot);
        self.want_step(path, Some(at));
    }

    /// Open a shot by name, where the person last was in it.
    pub(crate) fn open_shot(&mut self, shot: CompositeId) {
        let path = self.focused().open_path();
        let path = match path.iter().position(|open| *open == shot) {
            Some(index) => path[..=index].to_vec(),
            None => vec![shot],
        };
        self.want_step(path, None);
    }

    /// Step out until `depth` shots are open: none is the main timeline.
    fn step_out_to(&mut self, depth: usize) {
        let path = self.focused().open_path();
        if depth < path.len() {
            let path = path[..depth].to_vec();
            self.want_step(path, None);
        }
    }

    /// Step out to the timeline that shows the open shot.
    pub(crate) fn step_out_of_shot(&mut self) {
        let depth = self.focused().open_path().len();
        if depth == 0 {
            "This is the main timeline".clone_into(&mut self.status);
        } else {
            self.step_out_to(depth - 1);
        }
    }

    /// Go to the main timeline now, for work that is about the whole project.
    pub(crate) fn leave_shots(&mut self) {
        self.focused_mut().shots.wanted = None;
        if self.focused_mut().go_to(Vec::new(), None) {
            self.show_other_timeline();
        }
    }

    /// Take the step asked for in the last frame. Call before anything is
    /// drawn or any shortcut is read.
    pub(crate) fn take_timeline_step(&mut self, ctx: &egui::Context) {
        // A version is a whole programme, so Studio works from the main one.
        let studio = &self.focused().studio;
        if studio.selection.is_some() || studio.mode == crate::studio::Mode::Studio {
            self.leave_shots();
        }
        if let Some(step) = self.focused_mut().shots.wanted.take() {
            if self.focused_mut().go_to(step.path, step.at) {
                self.show_other_timeline();
            }
            if let Some(clip) = step.select
                && self.focused().view().clip(clip).is_some()
            {
                self.focused_mut().set_selection(Selection::one(clip));
            }
        }
        self.end_stale_gestures(ctx);
    }

    /// Let go of every timeline drag, with nothing edited, when another
    /// project or shot is open or playback has started since the last frame.
    pub(crate) fn end_stale_gestures(&mut self, ctx: &egui::Context) {
        let open = Some((self.focused().id, self.focused().open_timeline()));
        if self.drawn_timeline != open {
            self.drawn_timeline = open;
            crate::timeline_ui::forget_gestures(ctx);
        }
    }

    /// Put the timeline now open on the preview and drop what was about the
    /// one before it.
    pub(crate) fn show_other_timeline(&mut self) {
        self.forget_drawn_timeline();
        self.show_open_timeline();
    }

    /// Drop what was about the timeline on screen until now.
    pub(crate) fn forget_drawn_timeline(&mut self) {
        // The open gesture's undo step belongs to the timeline left behind.
        self.begin_edit_gesture();
        self.edit_loop = None;
        self.playback.pause();
        self.playing = false;
        self.resume_after_scrub = false;
        self.pending_resume = None;
        self.meter_levels = [0.0; 2];
        self.mixer_levels = crate::mixer_ui::MixerMeterLevels::default();
        self.mixer_selection = None;
        self.clear_preview();
    }

    /// Send edits to the timeline they were planned for, open or not. For work
    /// that finishes after the person may have stepped elsewhere.
    pub(crate) fn send_operations_to(
        &mut self,
        timeline: CompositeId,
        operations: Vec<Operation>,
        coalesce_key: Option<String>,
    ) {
        if self.refuse_ja1_manual_edit() || operations.is_empty() {
            return;
        }
        let command = match coalesce_key {
            Some(coalesce_key) => Command::DoBatchCoalesced {
                operations,
                coalesce_key,
            },
            None => Command::DoBatch(operations),
        };
        if let Err(error) = self.focused_mut().send_manual_to(timeline, command, None) {
            self.note_manual_send_error(
                error,
                IncidentSubject::Project,
                "Core actor stopped while applying the edit",
            );
        }
    }

    /// Hand the focused project's open timeline to the preview engine.
    pub(crate) fn show_open_timeline(&mut self) {
        let session = self.focused();
        let position = session.position;
        if session.is_owned() {
            let inputs = session
                .studio
                .manual_inputs
                .clone()
                .filter(|inputs| inputs.document() == &*session.document)
                .and_then(|inputs| session.certified_view(inputs));
            let Some(inputs) = inputs else {
                return;
            };
            let stamp = self.lut_publisher.set_certified_document(inputs);
            self.presenter.set_context(stamp.epoch, None);
        } else {
            let view = Arc::clone(session.view());
            session.media().playback.set_document(view);
            self.presenter
                .set_context(self.playback.stamp().epoch, None);
        }
        self.playback.seek(position);
        self.playback.request_frame(position);
    }

    /// Turn the selected clips into one shot in their place.
    pub(crate) fn make_composite_shot(&mut self) {
        let view = Arc::clone(self.focused().view());
        let clips: Vec<ClipId> = self.focused().selected_clips().into_iter().collect();
        if clips.is_empty() {
            "Select the clips to put in the shot first".clone_into(&mut self.status);
            return;
        }
        let shot = view.next_composite_id();
        let made = shot.as_ref().ok().copied();
        let operations = shot.map(|composite| {
            vec![Operation::MakeComposite {
                composite,
                name: default_name(&view),
                clips,
            }]
        });
        if self.send_shot_edit(operations) {
            self.focused_mut().shots.making = made;
        }
    }

    /// Put clips in place of the shot a clip shows.
    pub(crate) fn break_shot_apart(&mut self, clip: ClipId) {
        let view = Arc::clone(self.focused().view());
        let shown = view.clip(clip).map(|clip| clip.content.clone());
        let clips = linked_members(&view, clip)
            .into_iter()
            .filter(|(_, member)| Some(&member.content) == shown.as_ref())
            .map(|(_, member)| member.id)
            .collect();
        self.send_shot_edit(Ok(vec![Operation::BreakComposite { clips }]));
    }

    /// Select a shot the person just made and offer its name for editing.
    pub(crate) fn settle_made_shot(&mut self, project_index: usize) {
        let session = &mut self.projects[project_index];
        let Some(shot) = session.shots.making else {
            return;
        };
        if !session.document.has_composite(shot) {
            return;
        }
        session.shots.making = None;
        let clip = session
            .view()
            .tracks
            .iter()
            .flat_map(|track| &track.clips)
            .find(|clip| clip.content.composite() == Some(shot))
            .map(|clip| clip.id);
        if let Some(clip) = clip {
            session.selected_marker = None;
            session.selected_asset = None;
            session.reconcile_source_state();
            session.set_selection(Selection::one(clip));
        }
        session.shots.name_focus = Some((NameField::Inspector, shot));
    }

    /// Whether the inspector is about to take the keyboard for a shot's name.
    pub(crate) fn naming_in_inspector(&self) -> bool {
        matches!(
            self.focused().shots.name_focus,
            Some((NameField::Inspector, _))
        )
    }

    fn new_empty_shot(&mut self) {
        let view = Arc::clone(self.focused().view());
        let shot = view.next_composite_id();
        let made = shot.as_ref().ok().copied();
        let operations = shot.map(|composite| {
            vec![Operation::AddComposite {
                composite,
                name: default_name(&view),
            }]
        });
        if self.send_shot_edit(operations) {
            self.focused_mut().shots.name_focus = made.map(|shot| (NameField::Bin, shot));
        }
    }

    /// Show a shot at the playhead of the open timeline.
    pub(crate) fn add_shot_to_timeline(&mut self, shot: CompositeId) {
        let view = Arc::clone(self.focused().view());
        let operations = place_operations(&view, shot, self.focused().position);
        self.send_shot_edit(operations);
    }

    pub(crate) fn add_shot_sound(&mut self, picture: ClipId) {
        let view = Arc::clone(self.focused().view());
        self.send_shot_edit(sound_operations(&view, picture));
    }

    /// A shot's name, edited in place. Enter or leaving the field renames it.
    pub(crate) fn shot_name_field(
        &mut self,
        ui: &mut egui::Ui,
        field: NameField,
        shot: CompositeId,
        width: f32,
    ) {
        let Some(name) = self
            .focused()
            .document
            .composite_name(shot)
            .map(str::to_owned)
        else {
            return;
        };
        let shots = &mut self.focused_mut().shots;
        let focus = shots.name_focus == Some((field, shot));
        let mut draft = shots
            .name_draft
            .take_if(|(place, drafted, _)| (*place, *drafted) == (field, shot))
            .map_or_else(|| name.clone(), |(_, _, draft)| draft);
        let output = ui
            .scope(|ui| {
                theme::apply_input_visuals(ui);
                egui::TextEdit::singleline(&mut draft)
                    .desired_width(width)
                    .hint_text("Shot name")
                    .show(ui)
            })
            .inner;
        crate::mixer_ui::record_keyed_rect("shot_name", shot.0, output.response.rect);
        if focus {
            output.response.request_focus();
            let mut state = output.state;
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::two(
                    egui::text::CCursor::new(0),
                    egui::text::CCursor::new(draft.chars().count()),
                )));
            state.store(ui.ctx(), output.response.id);
            self.focused_mut().shots.name_focus = None;
        }
        if output.response.lost_focus() {
            let cancelled =
                ui.input_mut(|input| input.consume_key(input.modifiers, egui::Key::Escape));
            let draft = draft.trim();
            if !cancelled && !draft.is_empty() && draft != name {
                self.send_shot_edit(Ok(vec![Operation::RenameComposite {
                    composite: shot,
                    name: draft.to_owned(),
                }]));
            }
        } else if output.response.has_focus() || focus {
            self.focused_mut().shots.name_draft = Some((field, shot, draft));
        }
    }

    /// The row above the timeline: where the person is, and a shot's missing
    /// sound. Nothing is drawn when there is nothing to say.
    pub(crate) fn shot_row(&mut self, ui: &mut egui::Ui) {
        let view = Arc::clone(self.focused().view());
        let path = self.focused().open_path().to_vec();
        let silent = &self.focused().shots.silent;
        let hint = unheard(&view).find(|(clip, _)| !silent.contains(clip));
        if path.is_empty() && hint.is_none() {
            return;
        }
        ui.horizontal(|ui| {
            if !path.is_empty() {
                self.breadcrumb(ui, &view, &path);
            }
            if let Some((clip, shot)) = hint {
                self.sound_hint(ui, &view, clip, shot);
            }
        });
    }

    fn breadcrumb(&mut self, ui: &mut egui::Ui, view: &Document, path: &[CompositeId]) {
        let names = std::iter::once(MAIN_TIMELINE_NAME).chain(
            path.iter()
                .map(|shot| view.composite_name(*shot).unwrap_or("Shot")),
        );
        for (depth, name) in names.enumerate() {
            if depth > 0 {
                ui.colored_label(color::TEXT_MUTED, ">");
            }
            if depth == path.len() {
                ui.label(egui::RichText::new(name).font(theme::semibold(type_size::BODY)));
                continue;
            }
            let part = ui.add(egui::Button::new(name).frame(false)).on_hover_text(
                if depth + 1 == path.len() {
                    "Step out to this timeline (Ctrl+Up)"
                } else {
                    "Step out to this timeline"
                },
            );
            crate::mixer_ui::record_keyed_rect("shot_breadcrumb", depth as u64, part.rect);
            if part.clicked() {
                self.step_out_to(depth);
            }
        }
    }

    fn sound_hint(&mut self, ui: &mut egui::Ui, view: &Document, clip: ClipId, shot: CompositeId) {
        let name = view.composite_name(shot).unwrap_or("This shot");
        ui.colored_label(
            color::TEXT_MUTED,
            format!("\u{201c}{name}\u{201d} has sound that is not playing here."),
        );
        let add = ui
            .small_button("Add its sound")
            .on_hover_text("Play the shot's sound on an audio track, linked to its picture");
        crate::mixer_ui::record_strip_rect("shot_add_sound", add.rect);
        if add.clicked() {
            self.add_shot_sound(clip);
        }
        if ui
            .small_button("Keep it silent")
            .on_hover_text("Hide this hint for this clip")
            .clicked()
        {
            self.focused_mut().shots.silent.insert(clip);
        }
    }

    /// The media bin's list of shots.
    pub(crate) fn shot_list(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new("Composite shots").font(theme::semibold(type_size::BODY)));
            self.add_graphic_button(ui);
            let new = ui
                .small_button("New shot")
                .on_hover_text("Make an empty composite shot");
            crate::mixer_ui::record_strip_rect("shot_new", new.rect);
            if new.clicked() {
                self.new_empty_shot();
            }
        });
        let document = Arc::clone(&self.focused().document);
        // Every copy of a template is a shot, so the list scrolls and leaves
        // room for the media under it.
        egui::ScrollArea::vertical()
            .id_salt("shot-list")
            .max_height((ui.available_height() * 0.5).max(120.0))
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for shot in &document.composites {
                    self.shot_card(ui, &document, shot);
                    ui.add_space(space::ONE);
                }
            });
        ui.add_space(space::ONE);
        ui.separator();
        ui.add_space(space::ONE);
    }

    fn shot_card(
        &mut self,
        ui: &mut egui::Ui,
        document: &Arc<Document>,
        shot: &kinewright_core::CompositeShot,
    ) {
        let open = self.focused().open_timeline();
        let used = times_used(document, shot.id);
        let inside_itself = document.composite_shows(shot.id, open);
        let texture = self.shot_thumbnail(ui.ctx(), shot.id);
        theme::card_frame(open == shot.id).show(ui, |ui| {
            ui.horizontal(|ui| {
                let (rect, picture) =
                    ui.allocate_exact_size(egui::vec2(64.0, 36.0), egui::Sense::click());
                paint_shot_picture(ui, rect, texture.as_ref());
                crate::mixer_ui::record_keyed_rect("shot_picture", shot.id.0, rect);
                if picture
                    .on_hover_text("Double-click to open this shot")
                    .double_clicked()
                {
                    self.open_shot(shot.id);
                }
                ui.vertical(|ui| {
                    let width = ui.available_width();
                    self.shot_name_field(ui, NameField::Bin, shot.id, width);
                    let length = if shot.duration > TimeCode::ZERO {
                        format_timecode(shot.duration, shot.fps)
                    } else {
                        "Empty".to_owned()
                    };
                    let usage = match used {
                        0 => "not used".to_owned(),
                        1 => "used once".to_owned(),
                        count => format!("used {count} times"),
                    };
                    ui.colored_label(color::TEXT_MUTED, format!("{length} · {usage}"));
                });
            });
            ui.horizontal(|ui| {
                let open_button =
                    ui.add_enabled(open != shot.id, egui::Button::new("Open").small());
                crate::mixer_ui::record_keyed_rect("shot_open", shot.id.0, open_button.rect);
                if open_button.clicked() {
                    self.open_shot(shot.id);
                }
                let add = ui
                    .add_enabled(!inside_itself, egui::Button::new("Add to timeline").small())
                    .on_hover_text(
                        "Show this shot at the playhead. Edits to it show everywhere it is used",
                    )
                    .on_disabled_hover_text("A shot cannot be placed inside itself");
                crate::mixer_ui::record_keyed_rect("shot_add", shot.id.0, add.rect);
                if add.clicked() {
                    self.add_shot_to_timeline(shot.id);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_enabled_ui(used == 0 && open != shot.id, |ui| {
                        let delete = icons::button(ui, Icon::Delete, "Delete this shot")
                            .on_disabled_hover_text(if used == 0 {
                                "Step out of this shot to delete it"
                            } else {
                                "This shot is used on a timeline"
                            });
                        crate::mixer_ui::record_keyed_rect("shot_delete", shot.id.0, delete.rect);
                        if delete.clicked() {
                            self.send_shot_edit(Ok(vec![Operation::RemoveComposite {
                                composite: shot.id,
                            }]));
                        }
                    });
                });
            });
            self.template_buttons(ui, shot);
        });
    }

    /// A small picture of a shot, rendered in the background when the shot
    /// changed. The last one stays up while the next is made.
    pub(crate) fn shot_thumbnail(
        &mut self,
        ctx: &egui::Context,
        shot: CompositeId,
    ) -> Option<egui::TextureHandle> {
        let shots = &self.focused().shots;
        let wanted = drawn_stamp(&self.focused().document, &shots.drawn, shot);
        let held = shots.thumbnails.get(&shot);
        let texture = held.and_then(|held| held.texture.clone());
        let current = held.is_some_and(|held| held.drawn == wanted);
        // Rendering waits for a pause: a drag changes the shot every frame,
        // and playback needs the renderer more.
        let busy = shots.rendering.is_some()
            || self.playing
            || ctx.input(|input| input.pointer.any_down());
        if current || busy {
            return texture;
        }
        let Some(timeline) = self.focused().document.composite_timeline(shot) else {
            return texture;
        };
        if timeline.duration <= TimeCode::ZERO {
            return None;
        }
        // The middle, because an animated shot often starts and ends empty.
        let at = TimeCode(timeline.duration.0 / 2);
        let document = Arc::clone(&self.focused().document);
        let analysis = self.focused().analysis();
        let session = self.focused().id;
        self.focused_mut().shots.rendering = Some(shot);
        self.off_ui(
            ctx,
            move || {
                let view = document.opened_at(shot)?;
                analysis
                    .thumbnail_for_document(Arc::new(view), at, THUMBNAIL_WIDTH)
                    .ok()
            },
            move |app, ctx, frame| {
                let Some(index) = crate::project::session_index_by_id(session, &app.projects)
                else {
                    return;
                };
                let texture = frame.map(|frame| {
                    ctx.load_texture(
                        format!("shot-{session}-{}", shot.0),
                        egui::ColorImage::from_rgba_unmultiplied(
                            [frame.width as usize, frame.height as usize],
                            &frame.pixels,
                        ),
                        egui::TextureOptions::LINEAR,
                    )
                });
                let shots = &mut app.projects[index].shots;
                shots.rendering = None;
                shots.thumbnails.insert(
                    shot,
                    Thumbnail {
                        drawn: wanted,
                        texture,
                    },
                );
            },
        );
        texture
    }
}

/// A number that changes when a shot, or any shot inside it, does.
fn drawn_stamp(document: &Document, drawn: &BTreeMap<CompositeId, u64>, shot: CompositeId) -> u64 {
    let mut seen = BTreeSet::new();
    let mut waiting = vec![shot];
    let mut stamp = 0;
    while let Some(next) = waiting.pop() {
        if !seen.insert(next) {
            continue;
        }
        stamp += drawn.get(&next).copied().unwrap_or(0);
        if let Some(timeline) = document.composite_timeline(next) {
            waiting.extend(
                timeline
                    .tracks
                    .iter()
                    .flat_map(|track| &track.clips)
                    .filter_map(|clip| clip.content.pictured_shot()),
            );
        }
    }
    stamp
}

fn paint_shot_picture(ui: &egui::Ui, rect: egui::Rect, texture: Option<&egui::TextureHandle>) {
    let painter = ui.painter();
    painter.rect_filled(rect, theme::radius::SM, color::MEDIA_SHADOW);
    if let Some(texture) = texture {
        painter.image(
            texture.id(),
            rect,
            egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
    } else {
        Icon::Filmstrip
            .image(20.0)
            .tint(color::TEXT_MUTED)
            .paint_at(
                ui,
                egui::Rect::from_center_size(rect.center(), egui::vec2(20.0, 20.0)),
            );
    }
}

#[cfg(test)]
#[path = "shots_tests.rs"]
pub(crate) mod tests;
