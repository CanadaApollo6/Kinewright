//! What dragging a clip, a trim handle or a marker edits.
//!
//! The edit comes from where the pointer is now and where it took hold, both
//! in timeline frames. It is never a sum of per-frame deltas, so it survives a
//! scroll or a zoom in the middle of the gesture, and egui's `drag_delta`,
//! which is zero on the frame that releases, has no part in it.
//!
//! While the pointer is down the timeline draws the document the release would
//! produce, so linked clips, trims and track changes preview exactly.

pub(super) mod trim;

use std::collections::BTreeSet;

use super::{
    Arc, Clip, ClipBounds, ClipContent, ClipId, ClipMove, Document, KinewrightApp, MarkerId,
    Operation, TimeCode, TrackId, TrackKind, TrimEdge, collect_clip_bounds, constant_rate, egui,
    linked_members, linked_minimum_primary_start, linked_moves, linked_trim_operations,
    linked_trims_by, marker_snap_candidates, nearest_snap, project_delta_to_source, shot_rate,
    snap_candidates, snap_move, speed_ramps,
};
use kinewright_core::{BatchError, OpError, TimelineRevision, apply_batch};
#[cfg(test)]
use trim::TimelineTool;

const MEMORY_ID: &str = "timeline-drag";
/// How long a released drag keeps its preview while the core answers. Without
/// it the clip would flash back to its old place for a frame or two.
const SETTLE_SECONDS: f64 = 0.5;
const TIMELINE_CHANGED: &str = "The timeline changed during the drag. Drag again to retry.";

#[derive(Clone, PartialEq, Debug)]
pub(super) enum DragTarget {
    Clip(ClipId),
    ClipStart(ClipId),
    ClipEnd(ClipId),
    Marker(MarkerId),
    Trim(trim::Gesture),
    /// MO4: part of a clip's speed line.
    Speed(speed_ramps::Grip),
}

#[derive(Clone, PartialEq, Debug)]
struct Held {
    target: DragTarget,
    /// The selected clips that move along with a held one, itself included.
    /// Empty when only the held clip was selected.
    along: BTreeSet<ClipId>,
    /// The timeline frame that was under the pointer when it pressed.
    grabbed_at: f64,
}

/// The document one set of operations would produce, or why it cannot.
#[derive(Clone)]
struct Preview {
    revision: TimelineRevision,
    playhead: TimeCode,
    /// What the gesture asks for.
    asked: Vec<Operation>,
    /// The same, and letting go of the layers that follow what it covers.
    operations: Vec<Operation>,
    outcome: Result<Arc<Document>, String>,
}

impl Preview {
    /// Layers are let go where they are at the playhead. Without any, it does
    /// not matter where that is.
    fn is_for(&self, revision: TimelineRevision, playhead: TimeCode, asked: &[Operation]) -> bool {
        self.revision == revision
            && self.asked == asked
            && (self.playhead == playhead || self.operations == self.asked)
    }
}

#[derive(Clone)]
enum State {
    Dragging(Held, Option<Preview>),
    Settling(Preview, f64),
}

/// What the plan reads from the pointer and the viewport.
#[derive(Clone, Copy, Debug)]
pub(super) struct DragView {
    /// Timeline frame under the pointer.
    pub(super) pointer_frame: f64,
    pub(super) pointer_y: f32,
    /// Track lane under the pointer.
    pub(super) track: Option<TrackId>,
    pub(super) playhead: i64,
    pub(super) pixels_per_frame: f32,
    pub(super) snapping_disabled: bool,
}

/// Where a refused clip move would have landed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Ghost {
    pub(super) track: TrackId,
    pub(super) start: i64,
    pub(super) duration: i64,
}

#[derive(Default, Debug)]
pub(super) struct Plan {
    pub(super) operations: Vec<Operation>,
    pub(super) guide: Option<i64>,
    pub(super) ghost: Option<Ghost>,
    pub(super) refusal: Option<String>,
    pub(super) readout: Option<Readout>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct Readout {
    pub(super) text: String,
    pub(super) refusal: Option<String>,
    pub(super) frame: i64,
    pub(super) track: TrackId,
}

/// One frame of the gesture, for the timeline to draw and send.
pub(super) struct DragFrame {
    /// The document to lay out and paint.
    pub(super) shown: Arc<Document>,
    pub(super) guide: Option<i64>,
    pub(super) held: Option<DragTarget>,
    /// Drawn when the drop would be refused.
    pub(super) refused: Option<Ghost>,
    /// Sent on the frame the pointer is released.
    pub(super) commit: Option<Vec<Operation>>,
    /// Told to the person when a released drop could not land.
    pub(super) notice: Option<String>,
    pub(super) readout: Option<Readout>,
}

impl DragFrame {
    fn refuse(&mut self, ghost: Option<Ghost>, reason: String, released: bool) {
        self.refused = ghost;
        if let Some(readout) = &mut self.readout {
            readout.refusal = Some(reason.clone());
        }
        if released {
            self.notice = Some(reason);
        }
    }

    pub(super) fn holds_clip(&self, id: ClipId) -> bool {
        match &self.held {
            Some(
                DragTarget::Clip(held) | DragTarget::ClipStart(held) | DragTarget::ClipEnd(held),
            ) => *held == id,
            Some(DragTarget::Trim(gesture)) => gesture.holds_clip(id),
            // Its picture stays in view while its line moves.
            Some(DragTarget::Speed(_) | DragTarget::Marker(_)) | None => false,
        }
    }
}

/// Let go without editing anything.
pub(super) fn forget(ctx: &egui::Context) {
    ctx.data_mut(|data| data.remove::<State>(egui::Id::new(MEMORY_ID)));
}

/// Take hold of `target`. Call on the frame its `Response` starts a drag.
pub(super) fn start(
    ui: &egui::Ui,
    target: DragTarget,
    along: BTreeSet<ClipId>,
    frame_at: impl Fn(f32) -> f64,
) {
    // The press, not the current position: egui reports a drag only once the
    // pointer has moved, and those first points belong to the edit.
    let Some(origin) = ui.input(|input| {
        input
            .pointer
            .press_origin()
            .or_else(|| input.pointer.interact_pos())
    }) else {
        return;
    };
    let held = Held {
        target,
        along,
        grabbed_at: frame_at(origin.x),
    };
    ui.data_mut(|data| data.insert_temp(egui::Id::new(MEMORY_ID), State::Dragging(held, None)));
}

/// Advance the gesture by one frame. Call before laying out the lanes.
pub(super) fn frame(
    ui: &egui::Ui,
    document: &Arc<Document>,
    revision: TimelineRevision,
    view: Option<DragView>,
) -> DragFrame {
    let id = egui::Id::new(MEMORY_ID);
    let mut out = DragFrame {
        shown: Arc::clone(document),
        guide: None,
        held: None,
        refused: None,
        commit: None,
        notice: None,
        readout: None,
    };
    let Some(state) = ui.data(|data| data.get_temp::<State>(id)) else {
        return out;
    };
    let forget = || {
        ui.data_mut(|data| data.remove::<State>(id));
    };
    let (held, cached) = match state {
        State::Settling(preview, until) => {
            match preview.outcome {
                Ok(shown) if preview.revision == revision && ui.input(|i| i.time) < until => {
                    out.shown = shown;
                    ui.ctx().request_repaint();
                }
                _ => forget(),
            }
            return out;
        }
        State::Dragging(held, cached) => (held, cached),
    };
    if match &held.target {
        DragTarget::Trim(gesture) => gesture.is_stale(revision),
        DragTarget::Speed(grip) => grip.is_stale(revision),
        _ => false,
    } {
        forget();
        out.notice = Some(TIMELINE_CHANGED.to_owned());
        return out;
    }
    let cancelled =
        ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    let plan = view
        .filter(|_| !cancelled)
        .and_then(|view| Some((TimeCode(view.playhead), plan(document, &held, &view)?)));
    let Some((playhead, plan)) = plan else {
        // Escape, or an agent removed the clip from under the pointer.
        forget();
        return out;
    };
    out.held = Some(held.target.clone());
    out.guide = plan.guide;
    let released = !ui.input(|input| input.pointer.primary_down());
    out.readout = plan.readout;
    if let Some(reason) = plan.refusal {
        out.refuse(plan.ghost, reason, released);
        if released {
            forget();
        }
        return out;
    }
    if plan.operations.is_empty() {
        if released {
            forget();
        }
        return out;
    }
    let preview = cached
        .filter(|cached| cached.is_for(revision, playhead, &plan.operations))
        .unwrap_or_else(|| preview(document, revision, playhead, plan.operations));
    match &preview.outcome {
        Ok(shown) => {
            out.shown = Arc::clone(shown);
            if let DragTarget::Trim(gesture) = &held.target
                && let Some(readout) = &mut out.readout
            {
                gesture.show_slip_points(shown, readout);
            }
        }
        Err(reason) => out.refuse(plan.ghost, reason.clone(), released),
    }
    let next = if !released {
        Some(State::Dragging(held, Some(preview)))
    } else if preview.outcome.is_ok() {
        out.commit = Some(preview.operations.clone());
        Some(State::Settling(
            preview,
            ui.input(|input| input.time) + SETTLE_SECONDS,
        ))
    } else {
        None
    };
    match next {
        Some(next) => {
            ui.data_mut(|data| data.insert_temp(id, next));
        }
        None => forget(),
    }
    out
}

fn preview(
    document: &Document,
    revision: TimelineRevision,
    playhead: TimeCode,
    asked: Vec<Operation>,
) -> Preview {
    let operations = crate::parent_ui::letting_go(document, playhead, asked.clone());
    let mut candidate = document.clone();
    let outcome = match apply_batch(&mut candidate, &operations) {
        Ok(()) => Ok(Arc::new(candidate)),
        Err(BatchError::OperationFailed {
            error: OpError::ClipOverlap { .. },
            ..
        }) => Err("That would overlap another clip that is moving with it.".to_owned()),
        Err(BatchError::OperationFailed {
            error: OpError::UnrepresentableSplit { clip, at },
            ..
        }) => Err(format!(
            "Clip {clip} has no frame that starts at {at}, so it cannot be cut there. Drop one frame to either side."
        )),
        Err(BatchError::OperationFailed {
            error: OpError::UnrepresentableEditBoundary { clip, at },
            ..
        }) => Err(format!(
            "Clip {clip} has no source frame that starts at {at}. Move one frame to either side."
        )),
        Err(BatchError::OperationFailed { error, .. }) => Err(error.to_string()),
        Err(error) => Err(error.to_string()),
    };
    Preview {
        revision,
        playhead,
        asked,
        operations,
        outcome,
    }
}

/// A selection lands as a single Core operation. Single-clip moves elsewhere
/// in the editor still refuse overlaps.
fn drop_operations(moves: Vec<ClipMove>) -> Vec<Operation> {
    if moves.is_empty() {
        Vec::new()
    } else {
        vec![Operation::OverwriteMove { moves }]
    }
}

fn plan(document: &Document, held: &Held, view: &DragView) -> Option<Plan> {
    // Frame distances on screen are far below `f64`'s exact integer range.
    #[allow(clippy::cast_possible_truncation)]
    let delta = (view.pointer_frame - held.grabbed_at).round() as i64;
    match &held.target {
        DragTarget::Clip(id) if moves_others(document, *id, &held.along) => {
            plan_move_all(document, *id, &held.along, delta, view)
        }
        DragTarget::Clip(id) => plan_move(document, *id, delta, view),
        DragTarget::ClipStart(id) => plan_trim(document, *id, delta, TrimEdge::Left, view),
        DragTarget::ClipEnd(id) => plan_trim(document, *id, delta, TrimEdge::Right, view),
        DragTarget::Marker(id) => plan_marker(document, *id, delta, view),
        DragTarget::Trim(gesture) => Some(trim::plan(document, gesture, delta, view)),
        DragTarget::Speed(grip) => speed_ramps::plan(document, grip, delta, view),
    }
}

fn plan_move(document: &Document, id: ClipId, delta: i64, view: &DragView) -> Option<Plan> {
    let (track, clip) = find(document, id)?;
    let duration = document.clip_duration(clip).ok()?.0;
    let start = clip.timeline_start.0;
    let minimum = linked_minimum_primary_start(document, id);
    let raw = start.saturating_add(delta).max(minimum);
    let bounds = collect_clip_bounds(document);
    let (to, guide) = if view.snapping_disabled {
        (raw, None)
    } else {
        // The clip's own edges join in, so a clip let go near home settles
        // there. The ruler's ticks do not: every frame has to be reachable.
        let mut candidates = snap_candidates(&bounds, &document.markers, id, view.playhead);
        candidates.extend([start, start.saturating_add(duration)]);
        snap_move(raw, duration, &candidates, view.pixels_per_frame)
    };
    let to = to.max(minimum);
    let to_track = view
        .track
        .filter(|target| {
            document
                .tracks
                .iter()
                .any(|candidate| candidate.id == *target && candidate.kind == track.1)
        })
        .unwrap_or(track.0);
    let moves = if to == start && to_track == track.0 {
        Vec::new()
    } else {
        linked_moves(document, id, to_track, TimeCode(to))
    };
    Some(Plan {
        operations: drop_operations(moves),
        guide,
        ghost: Some(Ghost {
            track: to_track,
            start: to,
            duration,
        }),
        ..Plan::default()
    })
}

/// Whether more is selected than the held clip and what is linked to it.
fn moves_others(document: &Document, id: ClipId, along: &BTreeSet<ClipId>) -> bool {
    let own = linked_members(document, id);
    along
        .iter()
        .any(|clip| !own.iter().any(|(_, member)| member.id == *clip))
}

/// Move every selected clip by the same time, each on its own track.
fn plan_move_all(
    document: &Document,
    id: ClipId,
    along: &BTreeSet<ClipId>,
    delta: i64,
    view: &DragView,
) -> Option<Plan> {
    let (track, clip) = find(document, id)?;
    let duration = document.clip_duration(clip).ok()?.0;
    let start = clip.timeline_start.0;
    let moving: Vec<(TrackId, &Clip)> = document
        .tracks
        .iter()
        .flat_map(|track| track.clips.iter().map(move |clip| (track.id, clip)))
        .filter(|(_, clip)| along.contains(&clip.id))
        .collect();
    let earliest = moving.iter().map(|(_, clip)| clip.timeline_start.0).min()?;
    // The earliest clip stops at the start of the timeline, and the rest keep
    // their distance from it.
    let minimum = start.saturating_sub(earliest);
    let raw = start.saturating_add(delta).max(minimum);
    let (to, guide) = if view.snapping_disabled {
        (raw, None)
    } else {
        let mut bounds = collect_clip_bounds(document);
        bounds.retain(|bounds| !along.contains(&bounds.id));
        let mut candidates = snap_candidates(&bounds, &document.markers, id, view.playhead);
        candidates.extend([start, start.saturating_add(duration)]);
        snap_move(raw, duration, &candidates, view.pixels_per_frame)
    };
    let to = to.max(minimum);
    let delta = to.saturating_sub(start);
    let moves = if delta == 0 {
        Vec::new()
    } else {
        moving
            .into_iter()
            .map(|(track, clip)| ClipMove {
                clip: clip.id,
                to_track: track,
                to: TimeCode(clip.timeline_start.0.saturating_add(delta)),
            })
            .collect()
    };
    Some(Plan {
        operations: drop_operations(moves),
        guide,
        ghost: Some(Ghost {
            track: track.0,
            start: to,
            duration,
        }),
        ..Plan::default()
    })
}

fn plan_trim(
    document: &Document,
    id: ClipId,
    delta: i64,
    edge: TrimEdge,
    view: &DragView,
) -> Option<Plan> {
    let (_, clip) = find(document, id)?;
    let start = clip.timeline_start.0;
    let end = start.saturating_add(document.clip_duration(clip).ok()?.0);
    let home = match edge {
        TrimEdge::Left => start,
        TrimEdge::Right => end,
    };
    let bounds = collect_clip_bounds(document);
    // A trim stops at its neighbour. Every linked clip moves the same edge, so
    // the nearest neighbour of any of them is the limit.
    let room = trim_room(document, id, &bounds, edge);
    let room = if clip.time_remap.is_some() {
        speed_ramps::spare(document, clip, edge, room)
    } else {
        room
    };
    let clamp = |at: i64| match edge {
        TrimEdge::Left => at.max(start.saturating_sub(room)).min(end - 1),
        TrimEdge::Right => at.min(end.saturating_add(room)).max(start + 1),
    };
    let raw = clamp(home.saturating_add(delta));
    let (snapped, guide) = if view.snapping_disabled {
        (raw, None)
    } else {
        let mut candidates = snap_candidates(&bounds, &document.markers, id, view.playhead);
        candidates.push(home);
        nearest_snap(raw, &candidates, view.pixels_per_frame)
    };
    let to = clamp(snapped);
    let delta = to.saturating_sub(home);
    let operations = if clip.time_remap.is_some() {
        linked_trims_by(document, id, None, delta, edge).ok()?
    } else {
        let new_source = trimmed_source(document, clip, edge, delta)?;
        if new_source == clip.source_range {
            Vec::new()
        } else {
            linked_trim_operations(document, id, new_source, edge).ok()?
        }
    };
    Some(Plan {
        operations,
        guide: guide.filter(|guide| *guide == to),
        ..Plan::default()
    })
}

/// The source range of a clip at one speed whose `edge` moves by `delta` frames.
fn trimmed_source(
    document: &Document,
    clip: &Clip,
    edge: TrimEdge,
    delta: i64,
) -> Option<std::ops::Range<TimeCode>> {
    let (source_fps, source_end) = match &clip.content {
        ClipContent::Media => {
            let asset = document.asset(clip.asset)?;
            (constant_rate(asset.fps, clip).ok()?, asset.duration.0)
        }
        // A shot can be shown past its end, where it is empty.
        ClipContent::Composite(shot) => (shot_rate(document, clip, *shot).ok()?, i64::MAX),
        _ => (document.fps, i64::MAX),
    };
    let source_delta = project_delta_to_source(delta, document.fps, source_fps);
    let (from, until) = (clip.source_range.start.0, clip.source_range.end.0);
    Some(match edge {
        TrimEdge::Left => {
            TimeCode(from.saturating_add(source_delta).clamp(0, until - 1))..clip.source_range.end
        }
        TrimEdge::Right => {
            clip.source_range.start
                ..TimeCode(
                    until
                        .saturating_add(source_delta)
                        .clamp(from + 1, source_end),
                )
        }
    })
}

/// How far `edge` of `id` and its linked clips can be pulled outward before
/// one of them meets a neighbour or the start of the timeline.
fn trim_room(document: &Document, id: ClipId, bounds: &[ClipBounds], edge: TrimEdge) -> i64 {
    let span = |clip: &Clip| bounds.iter().find(|bounds| bounds.id == clip.id).copied();
    linked_members(document, id)
        .iter()
        .filter_map(|(track, member)| {
            let member_span = span(member)?;
            let neighbours = document
                .tracks
                .iter()
                .find(|candidate| candidate.id == *track)?
                .clips
                .iter()
                .filter(|clip| clip.id != member.id)
                .filter_map(span);
            Some(match edge {
                TrimEdge::Left => {
                    let previous = neighbours
                        .map(|other| other.end)
                        .filter(|other| *other <= member_span.start)
                        .max()
                        .unwrap_or(0);
                    member_span.start.saturating_sub(previous)
                }
                TrimEdge::Right => neighbours
                    .map(|other| other.start)
                    .filter(|other| *other >= member_span.end)
                    .min()
                    .map_or(i64::MAX, |next| next.saturating_sub(member_span.end)),
            })
        })
        .min()
        .unwrap_or(0)
}

fn plan_marker(document: &Document, id: MarkerId, delta: i64, view: &DragView) -> Option<Plan> {
    let home = document.marker(id)?.position.0;
    let raw = home.saturating_add(delta).max(0);
    let (to, guide) = if view.snapping_disabled {
        (raw, None)
    } else {
        let bounds = collect_clip_bounds(document);
        let mut candidates = marker_snap_candidates(&bounds, &document.markers, id, view.playhead);
        candidates.push(home);
        nearest_snap(raw, &candidates, view.pixels_per_frame)
    };
    let to = to.max(0);
    let operations = if to == home {
        Vec::new()
    } else {
        vec![Operation::MoveMarker {
            marker: id,
            to: TimeCode(to),
        }]
    };
    Some(Plan {
        operations,
        guide,
        ..Plan::default()
    })
}

fn find(document: &Document, id: ClipId) -> Option<((TrackId, TrackKind), &Clip)> {
    document.tracks.iter().find_map(|track| {
        let clip = track.clips.iter().find(|clip| clip.id == id)?;
        Some(((track.id, track.kind), clip))
    })
}

impl KinewrightApp {
    /// Send what a released drag planned, or say why it could not land.
    pub(super) fn finish_timeline_drag(&mut self, drag: DragFrame) {
        if let Some(operations) = drag.commit {
            self.send_planned_operations(operations);
        } else if let Some(notice) = drag.notice {
            self.status = notice;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use kinewright_core::{
        AssetId, LinkId, Marker, MediaAsset, MediaKind, Rational, Track, TrackKind,
    };

    use super::*;
    use crate::app::in1_tests::{in1_harness, in1_shutdown, in1_silence_media_events};
    use crate::selection::Selection;

    mod parents;
    mod speed_ramps;

    const V1: TrackId = TrackId(1);
    const A1: TrackId = TrackId(2);
    const V2: TrackId = TrackId(3);

    fn clip(id: u64, source: std::ops::Range<i64>, at: i64, link: Option<u64>) -> Clip {
        Clip {
            enabled: true,
            enabled_curve: None,
            id: ClipId(id),
            asset: AssetId(1),
            source_range: TimeCode(source.start)..TimeCode(source.end),
            content: ClipContent::Media,
            timeline_start: TimeCode(at),
            effects: Vec::new(),
            transition_in: None,
            link: link.map(LinkId),
            picture_only: false,
            audio_gain_tenth_db: 0,
            audio_fade_in_frames: TimeCode::ZERO,
            audio_fade_out_frames: TimeCode::ZERO,
            speed_percent: 100,
            audio_gain_curve: None,
            blend_mode: kinewright_core::BlendMode::Normal,
            track_matte: None,
            parent: None,
            time_remap: None,
        }
    }

    /// One 60-frame shot at frame 60 with linked sound, an empty track above
    /// it, and a 60-frame title-free neighbour at frame 180.
    fn shot() -> Document {
        let fps = Rational::new(30, 1).unwrap();
        let track = |id, kind, clips| Track {
            id,
            kind,
            name: None,
            sync_lock: true,
            clips,
        };
        let document = Document {
            tracks: vec![
                track(
                    V1,
                    TrackKind::Video,
                    vec![clip(1, 100..160, 60, Some(1)), clip(3, 0..60, 180, None)],
                ),
                track(A1, TrackKind::Audio, vec![clip(2, 100..160, 60, Some(1))]),
                track(V2, TrackKind::Video, Vec::new()),
            ],
            media_pool: vec![MediaAsset {
                remote_locator: None,
                id: AssetId(1),
                path: "shot.mp4".into(),
                name: "shot.mp4".to_owned(),
                duration: TimeCode(400),
                fps,
                kind: MediaKind::AudioVideo,
                resolution: Some((1_920, 1_080)),
                source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
                color_description: kinewright_core::ColorDescription::default(),
                hdr_source_metadata: Vec::new(),
                assumed_from: None,
            }],
            markers: vec![Marker {
                id: MarkerId(1),
                position: TimeCode(20),
                label: "Marker 1".to_owned(),
                color_token: 0,
            }],
            fps,
            resolution: (1_920, 1_080),
            duration: TimeCode(240),
            ..Document::default()
        };
        document.validate().expect("the fixture is a legal project");
        document
    }

    /// The real timeline in a headless window, driven by pointer events.
    struct Bench {
        app: KinewrightApp,
        ctx: egui::Context,
        time: f64,
        modifiers: egui::Modifiers,
        rects: Vec<(String, egui::Rect)>,
        _engine: Arc<kinewright_media::FfmpegMediaEngine>,
    }

    impl Bench {
        fn new(document: Document) -> Self {
            let (mut app, engine) = in1_harness(document);
            in1_silence_media_events(&mut app);
            let ctx = egui::Context::default();
            crate::theme::install(&ctx);
            let mut bench = Self {
                app,
                ctx,
                time: 0.0,
                // Alt turns snapping off, so distances are exact.
                modifiers: egui::Modifiers::ALT,
                rects: Vec::new(),
                _engine: engine,
            };
            bench.frame(Vec::new());
            bench.frame(Vec::new());
            bench
        }

        fn frame(&mut self, events: Vec<egui::Event>) {
            self.time += 0.02;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1_800.0, 420.0),
                )),
                time: Some(self.time),
                modifiers: self.modifiers,
                events,
                ..Default::default()
            };
            let _ = crate::mixer_ui::take_strip_rects();
            let app = &mut self.app;
            let _ = self.ctx.run_ui(input, |ui| app.timeline(ui));
            self.rects = crate::mixer_ui::take_strip_rects();
            self.app.poll_background(&self.ctx);
        }

        fn rect(&self, name: &str) -> egui::Rect {
            self.rects
                .iter()
                .rev()
                .find(|(candidate, _)| candidate == name)
                .unwrap_or_else(|| panic!("the timeline draws {name}: {:?}", self.rects))
                .1
        }

        fn clip_rect(&self, id: u64) -> egui::Rect {
            self.rect(&format!("timeline_clip:{id}"))
        }

        fn marker_flag(&self) -> egui::Pos2 {
            let canvas_left = self.clip_rect(1).left() - self.frames(60);
            let y = self.rect("timeline_track:3").top() - 12.0;
            egui::pos2(canvas_left + self.frames(20) + 3.0, y)
        }

        fn button(&self, pos: egui::Pos2, pressed: bool) -> egui::Event {
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: self.modifiers,
            }
        }

        fn press(&mut self, at: egui::Pos2) {
            self.frame(vec![egui::Event::PointerMoved(at)]);
            self.frame(vec![self.button(at, true)]);
        }

        fn glide(&mut self, from: egui::Pos2, to: egui::Pos2) {
            for step in 1_u8..=8 {
                self.frame(vec![egui::Event::PointerMoved(
                    from.lerp(to, f32::from(step) / 8.0),
                )]);
            }
        }

        /// Release in a frame of its own, with no movement, as a hand does.
        fn release(&mut self, at: egui::Pos2) {
            self.frame(vec![self.button(at, false)]);
            self.settle();
        }

        fn drag(&mut self, from: egui::Pos2, by: egui::Vec2) {
            self.press(from);
            self.glide(from, from + by);
            self.release(from + by);
        }

        fn click(&mut self, at: egui::Pos2) {
            self.press(at);
            self.release(at);
        }

        /// Press a shortcut the way the main window hears it.
        fn key(&mut self, key: egui::Key, modifiers: egui::Modifiers) {
            self.dispatch_key(key, modifiers);
            self.settle();
        }

        fn dispatch_key(&mut self, key: egui::Key, modifiers: egui::Modifiers) {
            self.time += 0.02;
            let input = egui::RawInput {
                time: Some(self.time),
                modifiers,
                events: vec![egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers,
                }],
                ..Default::default()
            };
            let app = &mut self.app;
            let _ = self
                .ctx
                .run_ui(input, |ui| app.keyboard_shortcuts(ui.ctx()));
        }

        /// Draw until the core has been quiet for a while.
        fn settle(&mut self) {
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut quiet = 0;
            while quiet < 8 {
                let before = self.app.focused().revision;
                std::thread::sleep(Duration::from_millis(10));
                self.frame(Vec::new());
                quiet = if self.app.focused().revision == before {
                    quiet + 1
                } else {
                    0
                };
                assert!(Instant::now() < deadline, "the core never settled");
            }
        }

        fn frames(&self, frames: i64) -> f32 {
            #[allow(clippy::cast_precision_loss)]
            let frames = frames as f32;
            frames * self.app.focused().pixels_per_frame
        }

        /// `(track, clip, timeline start, source start, source end)` in order.
        fn layout(&self) -> Vec<(u64, u64, i64, i64, i64)> {
            layout(&self.app.focused().document)
        }

        fn revision(&self) -> u64 {
            self.app.focused().revision.0
        }
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            in1_shutdown(&mut self.app);
        }
    }

    fn layout(document: &Document) -> Vec<(u64, u64, i64, i64, i64)> {
        document
            .tracks
            .iter()
            .flat_map(|track| {
                track.clips.iter().map(|clip| {
                    (
                        track.id.0,
                        clip.id.0,
                        clip.timeline_start.0,
                        clip.source_range.start.0,
                        clip.source_range.end.0,
                    )
                })
            })
            .collect()
    }

    #[test]
    fn dragging_a_clip_moves_it_with_its_linked_sound_as_one_undo_step() {
        let mut bench = Bench::new(shot());
        let before = bench.layout();
        let from = bench.clip_rect(1).center();
        let by = egui::vec2(bench.frames(25), 0.0);
        bench.drag(from, by);
        assert_eq!(
            bench.layout(),
            [
                (1, 1, 85, 100, 160),
                (1, 3, 180, 0, 60),
                (2, 2, 85, 100, 160)
            ]
        );
        assert_eq!(bench.app.focused().selection.main(), Some(ClipId(1)));
        bench.app.undo();
        bench.settle();
        assert_eq!(bench.layout(), before, "one undo puts both clips back");
    }

    #[test]
    fn dragging_a_trim_handle_trims_the_clip_and_its_linked_sound() {
        let mut bench = Bench::new(shot());
        let right = bench.clip_rect(1).right_center() - egui::vec2(2.0, 0.0);
        let to = right - egui::vec2(bench.frames(15), 0.0);
        bench.press(right);
        bench.glide(right, to);
        for id in [1, 2] {
            assert!(
                (bench.clip_rect(id).width() - bench.frames(45)).abs() < 0.5,
                "clip {id} shows the trim before release"
            );
        }
        bench.release(to);
        assert_eq!(
            bench.layout(),
            [
                (1, 1, 60, 100, 145),
                (1, 3, 180, 0, 60),
                (2, 2, 60, 100, 145)
            ]
        );
        let left = bench.clip_rect(1).left_center() + egui::vec2(2.0, 0.0);
        bench.drag(left, egui::vec2(bench.frames(10), 0.0));
        assert_eq!(
            bench.layout(),
            [
                (1, 1, 70, 110, 145),
                (1, 3, 180, 0, 60),
                (2, 2, 70, 110, 145)
            ]
        );
    }

    #[test]
    fn a_trim_stops_at_the_next_clip_instead_of_being_refused() {
        let mut bench = Bench::new(shot());
        let right = bench.clip_rect(1).right_center() - egui::vec2(2.0, 0.0);
        bench.drag(right, egui::vec2(bench.frames(100), 0.0));
        assert_eq!(bench.layout()[0], (1, 1, 60, 100, 220), "it meets clip 3");
    }

    #[test]
    fn the_lanes_show_the_edit_while_the_pointer_is_still_down() {
        let mut bench = Bench::new(shot());
        let (video, sound) = (bench.clip_rect(1), bench.clip_rect(2));
        let by = egui::vec2(bench.frames(25), 0.0);
        bench.press(video.center());
        bench.glide(video.center(), video.center() + by);
        for (id, was) in [(1, video), (2, sound)] {
            let moved = bench.clip_rect(id).left() - was.left();
            assert!(
                (moved - by.x).abs() < 0.5,
                "clip {id} previews {moved} px of {}",
                by.x
            );
        }
        assert_eq!(bench.revision(), 0, "nothing is written before release");
        bench.release(video.center() + by);
        assert_eq!(bench.revision(), 1, "and one edit is written on release");
    }

    #[test]
    fn escape_abandons_a_drag() {
        let mut bench = Bench::new(shot());
        let from = bench.clip_rect(1).center();
        let to = from + egui::vec2(bench.frames(25), 0.0);
        bench.press(from);
        bench.glide(from, to);
        bench.frame(vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        bench.release(to);
        assert_eq!(bench.layout(), layout(&shot()));
        assert_eq!(bench.revision(), 0);
    }

    #[test]
    fn dragging_to_another_video_lane_changes_track_and_never_an_audio_lane() {
        let mut bench = Bench::new(shot());
        let from = bench.clip_rect(1).center();
        let above = bench.rect("timeline_track:3").center().y - from.y;
        assert!(above < 0.0, "a later video track is drawn above");
        bench.drag(from, egui::vec2(0.0, above));
        assert_eq!(
            bench.layout(),
            [
                (1, 3, 180, 0, 60),
                (2, 2, 60, 100, 160),
                (3, 1, 60, 100, 160)
            ]
        );
        let from = bench.clip_rect(1).center();
        let sound = bench.rect("timeline_track:2").center().y - from.y;
        bench.drag(from, egui::vec2(bench.frames(5), sound));
        assert_eq!(
            bench.layout()[2],
            (3, 1, 65, 100, 160),
            "it only moves in time"
        );
    }

    #[test]
    fn overwriting_the_tail_preserves_track_bus_and_master_keys() {
        use kinewright_core::{
            AudioBus, AudioBusId, AutomationCurve, Keyframe, KeyframeInterpolation, TrackMix,
        };
        let mut document = shot();
        let curve = Some(AutomationCurve {
            motion: None,
            keyframes: vec![Keyframe {
                at: TimeCode(238),
                value: -42,
                tangent_in: 0,
                tangent_out: 0,
                interpolation: KeyframeInterpolation::Linear,
            }],
        });
        let mut mix = TrackMix::neutral(A1);
        mix.gain_curve.clone_from(&curve);
        document.audio_mix.tracks.push(mix);
        document.audio_mix.buses.push(AudioBus {
            id: AudioBusId(1),
            name: "Music".into(),
            tracks: vec![A1],
            gain_curve: curve.clone(),
            gain_tenth_db: 0,
            effects: vec![],
            ducking_sidechain_tracks: vec![],
        });
        document.audio_mix.master.gain_curve = curve;
        let mut bench = Bench::new(document.clone());
        let from = bench.clip_rect(1).center();
        bench.drag(from, egui::vec2(bench.frames(120), 0.0));
        assert_eq!(bench.layout()[0].2, 180);
        assert_eq!(bench.app.focused().document.audio_mix, document.audio_mix);
        bench.app.undo();
        bench.settle();
        assert_eq!(bench.app.focused().document.as_ref(), &document);
    }

    #[test]
    fn overwriting_the_picture_alone_does_not_link_both_ends_to_whole_audio() {
        let mut document = shot();
        document.tracks[0].clips[0].link = None;
        document.tracks[0].clips[1] = clip(3, 0..200, 180, Some(2));
        document.tracks[1].clips.push(clip(4, 0..200, 180, Some(2)));
        document.duration = TimeCode(380);
        let mut bench = Bench::new(document);
        let from = bench.clip_rect(1).center();
        bench.drag(from, egui::vec2(bench.frames(190), 0.0));
        let after = &bench.app.focused().document;
        assert_eq!(after.tracks[0].clips.len(), 3);
        assert_eq!(
            after.clip(ClipId(4)).unwrap().source_range,
            TimeCode(0)..TimeCode(200)
        );
        for id in [3, 4, 5] {
            assert_eq!(linked_members(after, ClipId(id)).len(), 1);
        }
    }

    #[test]
    fn overwriting_a_transition_removes_only_the_covered_head() {
        let mut document = shot();
        document.tracks[0].clips[1].transition_in = Some(kinewright_core::Transition {
            name: "crossfade".into(),
            duration: TimeCode(30),
        });
        let mut bench = Bench::new(document);
        let from = bench.clip_rect(1).center();
        bench.drag(from, egui::vec2(bench.frames(80), 0.0));
        assert_eq!(bench.layout()[1], (1, 4, 200, 20, 60));
        assert!(
            bench.app.focused().document.tracks[0].clips[1]
                .transition_in
                .is_none()
        );
    }

    #[test]
    fn a_drop_on_part_of_another_clip_overwrites_that_part() {
        let mut bench = Bench::new(shot());
        let from = bench.clip_rect(1).center();
        bench.drag(from, egui::vec2(bench.frames(100), 0.0));
        assert_eq!(
            bench.layout(),
            [
                (1, 1, 160, 100, 160),
                (1, 4, 220, 40, 60),
                (2, 2, 160, 100, 160)
            ],
            "clip 3 keeps the third that is not covered"
        );
        bench.app.undo();
        bench.settle();
        assert_eq!(bench.layout(), layout(&shot()), "one undo brings it back");
    }

    #[test]
    fn a_drop_inside_another_clip_leaves_both_ends_of_it() {
        let mut document = shot();
        document.tracks[0].clips[1] = clip(3, 0..200, 180, None);
        document.duration = TimeCode(380);
        document.validate().unwrap();
        let mut bench = Bench::new(document);
        let from = bench.clip_rect(1).center();
        bench.drag(from, egui::vec2(bench.frames(190), 0.0));
        assert_eq!(
            bench.layout()[..3],
            [
                (1, 3, 180, 0, 70),
                (1, 1, 250, 100, 160),
                (1, 4, 310, 130, 200)
            ]
        );
    }

    #[test]
    fn a_drop_that_covers_a_clip_removes_it_on_both_of_its_tracks() {
        let mut document = shot();
        document.tracks[0].clips[1] = clip(3, 0..40, 180, Some(2));
        document.tracks[1].clips.push(clip(4, 0..40, 180, Some(2)));
        document.duration = TimeCode(220);
        document.validate().unwrap();
        let mut bench = Bench::new(document);
        let from = bench.clip_rect(1).center();
        bench.drag(from, egui::vec2(bench.frames(110), 0.0));
        assert_eq!(
            bench.layout(),
            [(1, 1, 170, 100, 160), (2, 2, 170, 100, 160)]
        );
    }

    /// The clip passes over its neighbour on the way. Only where it is let go
    /// is overwritten.
    #[test]
    fn a_clip_dragged_across_another_leaves_it_whole() {
        let mut bench = Bench::new(shot());
        let from = bench.clip_rect(1).center();
        bench.drag(from, egui::vec2(bench.frames(200), 0.0));
        assert_eq!(
            bench.layout()[..2],
            [(1, 3, 180, 0, 60), (1, 1, 260, 100, 160)]
        );
    }

    #[test]
    fn a_selection_overwrites_what_every_clip_in_it_lands_on() {
        let mut document = shot();
        document.tracks[0].clips = vec![
            clip(1, 100..160, 60, Some(1)),
            clip(5, 0..30, 120, None),
            clip(3, 0..60, 180, None),
        ];
        document.validate().unwrap();
        let mut bench = Bench::new(document);
        bench.app.focused_mut().selection = Selection::of([ClipId(1), ClipId(5)]);
        let from = bench.clip_rect(1).center();
        bench.drag(from, egui::vec2(bench.frames(40), 0.0));
        assert_eq!(
            bench.layout()[..3],
            [
                (1, 1, 100, 100, 160),
                (1, 5, 160, 0, 30),
                (1, 6, 190, 10, 60)
            ],
            "the selected neighbours keep out of each other's way"
        );
    }

    #[test]
    fn dragging_a_marker_moves_it() {
        let mut bench = Bench::new(shot());
        bench.drag(bench.marker_flag(), egui::vec2(bench.frames(13), 0.0));
        assert_eq!(
            bench.app.focused().document.markers[0].position,
            TimeCode(33)
        );
        bench.key(egui::Key::Delete, egui::Modifiers::NONE);
        assert!(bench.app.focused().document.markers.is_empty());
        assert_eq!(bench.layout(), layout(&shot()));
    }

    #[test]
    fn a_drag_follows_the_pointer_when_the_view_scrolls_under_it() {
        let mut bench = Bench::new(shot());
        let from = bench.clip_rect(1).center();
        let to = from + egui::vec2(bench.frames(10), 0.0);
        bench.press(from);
        bench.glide(from, to);
        // The view scrolls 5 frames while the pointer stays still.
        bench.app.focused_mut().timeline_scroll_target += bench.frames(5);
        for _ in 0..20 {
            bench.frame(Vec::new());
        }
        bench.release(to);
        assert_eq!(bench.layout()[0].2, 75, "10 frames by hand and 5 by scroll");
    }

    #[test]
    fn snapping_settles_a_drag_on_the_next_clip() {
        let mut bench = Bench::new(shot());
        bench.modifiers = egui::Modifiers::NONE;
        let from = bench.clip_rect(1).center();
        bench.drag(from, egui::vec2(bench.frames(59), 0.0));
        assert_eq!(bench.layout()[0].2, 120, "its end meets clip 3 at 180");
    }

    #[test]
    fn a_clip_can_be_let_go_on_any_frame_with_snapping_on() {
        for frames in [31, 32, 33, 34, 35] {
            let mut bench = Bench::new(shot());
            bench.modifiers = egui::Modifiers::NONE;
            let from = bench.clip_rect(1).center();
            bench.drag(from, egui::vec2(bench.frames(frames), 0.0));
            assert_eq!(bench.layout()[0].2, 60 + frames);
        }
    }

    #[test]
    fn splitting_a_linked_shot_cuts_its_sound_and_deleting_a_half_keeps_the_other() {
        let mut bench = Bench::new(shot());
        bench.app.focused_mut().select_clip(ClipId(1));
        bench.app.focused_mut().position = TimeCode(80);
        bench.app.split_at_playhead();
        bench.settle();
        assert_eq!(
            bench.layout(),
            [
                (1, 1, 60, 100, 120),
                (1, 4, 80, 120, 160),
                (1, 3, 180, 0, 60),
                (2, 2, 60, 100, 120),
                (2, 5, 80, 120, 160)
            ]
        );
        let document = Arc::clone(&bench.app.focused().document);
        let link = |id| document.clip(ClipId(id)).unwrap().link;
        assert_eq!(link(1), link(2));
        assert_eq!(link(4), link(5));
        assert!(link(4).is_some() && link(4) != link(1));

        bench.app.focused_mut().select_clip(ClipId(4));
        bench.app.delete_selected();
        bench.settle();
        assert_eq!(
            bench.layout(),
            [
                (1, 1, 60, 100, 120),
                (1, 3, 180, 0, 60),
                (2, 2, 60, 100, 120)
            ],
            "only the second half of the shot goes"
        );
        bench.app.undo();
        bench.settle();
        bench.app.undo();
        bench.settle();
        assert_eq!(bench.layout(), layout(&shot()), "the cut is one undo step");
    }

    #[test]
    fn a_second_cut_lands_under_the_playhead_without_reselecting() {
        let mut bench = Bench::new(shot());
        bench.app.focused_mut().select_clip(ClipId(1));
        for at in [80, 100] {
            bench.app.focused_mut().position = TimeCode(at);
            bench.app.split_at_playhead();
            bench.settle();
        }
        let starts = |track: u64| {
            bench
                .layout()
                .into_iter()
                .filter(|(on, ..)| *on == track)
                .map(|(_, _, start, ..)| start)
                .collect::<Vec<_>>()
        };
        assert_eq!(starts(1), [60, 80, 100, 180]);
        assert_eq!(starts(2), [60, 80, 100]);
    }

    /// Projects cut by the old blade, or by an agent, still hold every piece
    /// under one link id.
    #[test]
    fn pieces_that_share_one_link_edit_separately() {
        let mut document = shot();
        document.tracks[0].clips = vec![
            clip(1, 100..120, 60, Some(1)),
            clip(4, 120..160, 80, Some(1)),
        ];
        document.tracks[1].clips = vec![
            clip(2, 100..120, 60, Some(1)),
            clip(5, 120..160, 80, Some(1)),
        ];
        document.duration = TimeCode(120);
        let ids = |document: &Document, id| {
            linked_members(document, ClipId(id))
                .iter()
                .map(|(_, clip)| clip.id.0)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&document, 1), [1, 2]);
        assert_eq!(ids(&document, 4), [4, 5]);
        assert_eq!(ids(&document, 5), [4, 5]);
        for audio_cut in [80, 85] {
            Operation::RollEdit {
                left_clip: ClipId(2),
                right_clip: ClipId(5),
                to: TimeCode(audio_cut),
            }
            .apply(&mut document)
            .unwrap();
            let mut bench = Bench::new(document.clone());
            bench.tool(egui::Key::Y);
            bench.drag(
                bench.clip_rect(1).center(),
                egui::vec2(bench.frames(5), 0.0),
            );
            let mut expected = layout(&document);
            expected[0] = (1, 1, 60, 95, 115);
            expected[2] = (2, 2, 60, 95, 115 + (audio_cut - 80));
            assert_eq!(bench.layout(), expected);
        }
        // The sound was never cut: it belongs to neither picture piece alone.
        document.tracks[1].clips = vec![clip(2, 100..160, 60, Some(1))];
        assert_eq!(ids(&document, 1), [1]);
        assert_eq!(ids(&document, 4), [4]);
        assert_eq!(ids(&document, 2), [1, 4, 2]);
    }

    #[test]
    fn in_and_out_keys_cut_a_sped_up_clip_at_the_playhead() {
        let mut document = shot();
        // Sixty source frames at double speed: 30 project frames from 180.
        document.tracks[0].clips[1].speed_percent = 200;
        document.duration = TimeCode(210);
        document.validate().expect("a legal sped-up clip");
        let mut bench = Bench::new(document);
        bench.app.focused_mut().select_clip(ClipId(3));
        bench.app.focused_mut().position = TimeCode(200);
        bench.key(egui::Key::O, egui::Modifiers::NONE);
        assert_eq!(bench.layout()[1], (1, 3, 180, 0, 40), "out at frame 200");
        bench.app.focused_mut().position = TimeCode(190);
        bench.key(egui::Key::I, egui::Modifiers::NONE);
        let (_, _, start, source_start, source_end) = bench.layout()[1];
        assert_eq!((source_start, source_end), (20, 40), "in at frame 190");
        assert_eq!(start, 190, "the picture under the playhead stays put");
    }

    #[test]
    fn up_and_down_walk_the_edit_points_of_every_track() {
        let mut bench = Bench::new(shot());
        bench.app.focused_mut().position = TimeCode::ZERO;
        let mut stops = Vec::new();
        for _ in 0..5 {
            bench.key(egui::Key::ArrowDown, egui::Modifiers::NONE);
            stops.push(bench.app.focused().position.0);
        }
        // Frame 240 is one past the last picture; the playhead stops on 239.
        assert_eq!(stops[..3], [60, 120, 180]);
        assert!(stops[3] >= 239 && stops[4] == stops[3], "{stops:?}");
        bench.key(egui::Key::ArrowUp, egui::Modifiers::NONE);
        bench.key(egui::Key::ArrowUp, egui::Modifiers::NONE);
        assert_eq!(bench.app.focused().position.0, 120);
    }

    fn gain_band_center(bench: &Bench) -> egui::Pos2 {
        let clip = bench.clip_rect(2);
        let waveform_top = clip.top() + crate::timeline_ui::MEDIA_LABEL_HEIGHT;
        egui::pos2(clip.center().x, waveform_top.midpoint(clip.bottom()))
    }

    fn hovered_envelope() -> Bench {
        use crate::inspector_ui::upsert_keyframe;

        let mut document = shot();
        let first = upsert_keyframe(None, TimeCode(0), 0);
        let middle = upsert_keyframe(Some(&first), TimeCode(30), -140);
        let curve = upsert_keyframe(Some(&middle), TimeCode(59), -60);
        document.tracks[1].clips[0].audio_gain_curve = Some(Box::new(curve));
        let mut bench = Bench::new(document);
        bench.click(bench.clip_rect(3).center());
        bench.frame(vec![egui::Event::PointerMoved(gain_band_center(&bench))]);
        bench.frame(Vec::new());
        assert_eq!(bench.selected(), [3]);
        bench
    }

    #[test]
    fn delete_and_backspace_remove_only_the_hovered_envelope_key() {
        for key in [egui::Key::Delete, egui::Key::Backspace] {
            let mut bench = hovered_envelope();
            let before = Arc::clone(&bench.app.focused().document);
            let mut after = (*before).clone();
            let curve = after.tracks[1].clips[0].audio_gain_curve.as_mut().unwrap();
            curve.keyframes.remove(1);

            bench.key(key, egui::Modifiers::NONE);
            assert_eq!(bench.app.focused().document.as_ref(), &after, "{key:?}");
            assert_eq!(bench.selected(), [3]);
            bench.key(egui::Key::Z, egui::Modifiers::CTRL);
            assert_eq!(bench.app.focused().document, before);
        }
    }

    #[test]
    fn a_focused_text_field_protects_the_hovered_envelope_and_selection() {
        let mut bench = hovered_envelope();
        let before = Arc::clone(&bench.app.focused().document);
        let _ = bench.ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.text_edit_singleline(&mut String::new()).request_focus();
        });
        assert!(bench.ctx.text_edit_focused());
        bench.key(egui::Key::Delete, egui::Modifiers::NONE);
        assert_eq!(bench.app.focused().document, before);
        assert_eq!(bench.selected(), [3]);
    }

    #[test]
    fn envelope_hover_expires_after_one_frame_without_the_timeline() {
        let mut bench = hovered_envelope();
        let before = Arc::clone(&bench.app.focused().document);
        let _ = bench.ctx.run_ui(egui::RawInput::default(), |ui| {
            bench.app.keyboard_shortcuts(ui.ctx());
        });
        bench.key(egui::Key::Delete, egui::Modifiers::NONE);
        let document = &bench.app.focused().document;
        assert!(document.clip(ClipId(3)).is_none());
        assert_eq!(document.clip(ClipId(2)), before.clip(ClipId(2)));
    }

    #[test]
    fn dragging_the_unkeyed_gain_line_moves_the_clip_and_clicking_adds_a_key() {
        let mut document = shot();
        document.tracks[1].clips[0].audio_gain_tenth_db = -140;
        let mut bench = Bench::new(document);
        bench.drag(gain_band_center(&bench), egui::vec2(bench.frames(10), 0.0));
        let clip = bench.app.focused().document.clip(ClipId(2)).unwrap();
        assert_eq!(clip.timeline_start, TimeCode(70));
        assert!(clip.audio_gain_curve.is_none());

        bench.click(gain_band_center(&bench));
        let before = Arc::clone(&bench.app.focused().document);
        let curve = before.tracks[1].clips[0].audio_gain_curve.as_ref().unwrap();
        assert_eq!(curve.keyframes.len(), 1);
        let key = curve.keyframes[0];
        assert_eq!((key.at, key.value), (TimeCode(30), -140));
        let pending = bench.app.pending_observations.len();
        bench.dispatch_key(egui::Key::Delete, egui::Modifiers::NONE);
        let [note] = &bench.app.pending_observations[pending..] else {
            panic!("expected one last-key refusal");
        };
        assert_eq!(note.observed, crate::timeline_ui::ENVELOPE_LAST_KEY_NOTE);
        bench.settle();
        assert_eq!(bench.app.focused().document, before, "the last key stays");
    }

    #[test]
    fn backspace_deletes_and_ctrl_shift_z_redoes() {
        let mut bench = Bench::new(shot());
        bench.app.focused_mut().select_clip(ClipId(3));
        bench.key(egui::Key::Backspace, egui::Modifiers::NONE);
        assert_eq!(bench.layout().len(), 2, "the clip is gone");
        bench.key(egui::Key::Z, egui::Modifiers::CTRL);
        assert_eq!(bench.layout().len(), 3, "undo brings it back");
        bench.key(egui::Key::Z, egui::Modifiers::CTRL | egui::Modifiers::SHIFT);
        assert_eq!(bench.layout().len(), 2, "redo removes it again");
    }

    #[test]
    fn clicking_empty_lane_space_clears_the_selection_and_the_ruler_does_not() {
        let mut bench = Bench::new(shot());
        let lane = bench.rect("timeline_track:3");
        let x = bench.clip_rect(1).center().x;
        bench.app.focused_mut().select_clip(ClipId(3));
        bench.click(egui::pos2(x, lane.top() - 12.0));
        assert_eq!(bench.app.focused().selection.main(), Some(ClipId(3)));
        assert_eq!(bench.app.focused().position, TimeCode(90));
        bench.click(egui::pos2(x, lane.center().y));
        assert_eq!(bench.app.focused().selection.main(), None);
    }

    #[test]
    fn the_track_menu_adds_a_video_track_on_top() {
        let mut bench = Bench::new(shot());
        bench.modifiers = egui::Modifiers::NONE;
        bench.click(bench.rect("timeline_add_track").center());
        bench.click(bench.rect("Add video track").center());
        let tracks = &bench.app.focused().document.tracks;
        assert_eq!(
            tracks.iter().map(|track| track.id.0).collect::<Vec<_>>(),
            [1, 2, 3, 4]
        );
        assert_eq!(tracks[3].kind, TrackKind::Video);
        assert!(bench.rect("timeline_track:4").top() < bench.rect("timeline_track:3").top());
    }

    /// Three separate clips on one track, and an empty track above.
    fn three_clips() -> Document {
        let mut document = shot();
        document.tracks[0].clips = vec![
            clip(1, 100..160, 60, Some(1)),
            clip(3, 0..60, 180, None),
            clip(4, 0..15, 260, None),
        ];
        document.duration = TimeCode(275);
        document.validate().expect("the fixture is a legal project");
        document
    }

    impl Bench {
        fn selected(&self) -> Vec<u64> {
            let clips = self.app.focused().selected_clips();
            clips.iter().map(|clip| clip.0).collect()
        }

        fn click_with(&mut self, at: egui::Pos2, modifiers: egui::Modifiers) {
            self.modifiers = modifiers;
            self.click(at);
            // Long enough that the next click is not a double click.
            self.time += 1.0;
            self.modifiers = egui::Modifiers::ALT;
        }
    }

    #[test]
    fn select_all_after_a_marker_click_deletes_only_the_clips() {
        let mut bench = Bench::new(shot());
        let before = Arc::clone(&bench.app.focused().document);
        bench.click_with(bench.marker_flag(), egui::Modifiers::NONE);
        assert_eq!(
            bench.app.focused().selection,
            Selection::Marker(MarkerId(1))
        );
        bench.key(egui::Key::A, egui::Modifiers::CTRL);
        assert_eq!(bench.selected(), [1, 2, 3]);
        assert_eq!(bench.revision(), 0);

        bench.key(egui::Key::Delete, egui::Modifiers::NONE);
        assert_eq!(bench.revision(), 1);
        assert_eq!(
            bench.app.focused().document.markers,
            before.markers,
            "clips left after Delete: {:?}",
            bench.layout()
        );
        assert!(bench.layout().is_empty());
        assert!(bench.selected().is_empty());

        bench.key(egui::Key::Z, egui::Modifiers::CTRL);
        assert_eq!(bench.revision(), 2);
        assert_eq!(bench.app.focused().document, before);
        assert_eq!(bench.app.focused().selection, Selection::Empty);
    }

    #[test]
    fn a_marker_click_after_select_all_deletes_only_the_marker() {
        let mut bench = Bench::new(shot());
        let before = Arc::clone(&bench.app.focused().document);
        bench.key(egui::Key::A, egui::Modifiers::CTRL);
        assert_eq!(bench.selected(), [1, 2, 3]);
        bench.click_with(bench.marker_flag(), egui::Modifiers::NONE);
        assert!(bench.selected().is_empty());

        bench.key(egui::Key::Delete, egui::Modifiers::NONE);
        assert_eq!(bench.revision(), 1);
        assert!(bench.app.focused().document.markers.is_empty());
        assert_eq!(bench.app.focused().document.tracks, before.tracks);

        bench.key(egui::Key::Z, egui::Modifiers::CTRL);
        assert_eq!(bench.revision(), 2);
        assert_eq!(bench.app.focused().document, before);
        assert_eq!(bench.app.focused().selection, Selection::Empty);
    }

    #[test]
    fn clicks_with_ctrl_and_shift_build_a_selection_and_delete_takes_all_of_it() {
        let mut bench = Bench::new(three_clips());
        let before = bench.layout();
        let at = |bench: &Bench, id| bench.clip_rect(id).center();
        bench.click_with(at(&bench, 1), egui::Modifiers::NONE);
        assert_eq!(bench.selected(), [1, 2], "picture and sound together");
        bench.click_with(at(&bench, 4), egui::Modifiers::COMMAND);
        assert_eq!(bench.selected(), [1, 2, 4]);
        assert_eq!(bench.app.focused().selection.main(), Some(ClipId(4)));
        bench.click_with(at(&bench, 4), egui::Modifiers::COMMAND);
        assert_eq!(bench.selected(), [1, 2]);
        bench.click_with(at(&bench, 4), egui::Modifiers::SHIFT);
        assert_eq!(bench.selected(), [1, 2, 3, 4]);
        bench.click_with(at(&bench, 3), egui::Modifiers::NONE);
        assert_eq!(bench.selected(), [3]);
        bench.key(egui::Key::A, egui::Modifiers::CTRL);
        assert_eq!(bench.selected(), [1, 2, 3, 4]);

        bench.key(egui::Key::Delete, egui::Modifiers::NONE);
        assert!(bench.layout().is_empty());
        assert!(bench.selected().is_empty());
        bench.app.undo();
        bench.settle();
        assert_eq!(bench.layout(), before, "one undo brings all of them back");
    }

    #[test]
    fn a_box_drawn_over_empty_lanes_selects_what_it_touches() {
        let mut bench = Bench::new(three_clips());
        // From the empty track above, between clips 1 and 3, to past clip 4.
        let from = egui::pos2(
            bench.clip_rect(3).left() - bench.frames(20),
            bench.clip_rect(3).top() - 20.0,
        );
        let to = egui::pos2(
            bench.clip_rect(4).left() + bench.frames(5),
            bench.clip_rect(4).center().y,
        );
        bench.modifiers = egui::Modifiers::NONE;
        bench.drag(from, to - from);
        assert_eq!(bench.selected(), [3, 4]);
        // Escape while drawing keeps the selection as it was.
        bench.press(from);
        bench.glide(from, bench.clip_rect(1).center());
        bench.frame(vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        bench.release(bench.clip_rect(1).center());
        assert_eq!(bench.selected(), [3, 4]);
        assert_eq!(bench.revision(), 0, "drawing a box edits nothing");
    }

    #[test]
    fn dragging_one_selected_clip_moves_them_all_as_one_undo_step() {
        let mut bench = Bench::new(three_clips());
        let before = bench.layout();
        bench.click_with(bench.clip_rect(1).center(), egui::Modifiers::NONE);
        bench.key(egui::Key::A, egui::Modifiers::CTRL);
        // Clip 1 lands on what clip 3 covered. They move together, so it is free.
        let by = egui::vec2(bench.frames(80), 0.0);
        bench.drag(bench.clip_rect(1).center(), by);
        assert_eq!(
            bench.layout(),
            [
                (1, 1, 140, 100, 160),
                (1, 3, 260, 0, 60),
                (1, 4, 340, 0, 15),
                (2, 2, 140, 100, 160)
            ]
        );
        assert_eq!(bench.selected(), [1, 2, 3, 4], "still selected");
        bench.app.undo();
        bench.settle();
        assert_eq!(bench.layout(), before);
        // The earliest one stops at the start and the others keep their distance.
        let by = egui::vec2(-bench.frames(100), 0.0);
        bench.drag(bench.clip_rect(3).center(), by);
        assert_eq!(bench.layout()[0].2, 0);
        assert_eq!(bench.layout()[1].2, 120);
    }

    #[test]
    fn a_shot_clip_opens_with_a_double_click_and_trims_like_any_other() {
        let mut bench = Bench::new(shot());
        bench.click_with(bench.clip_rect(1).center(), egui::Modifiers::NONE);
        bench.key(egui::Key::G, egui::Modifiers::CTRL);
        let shown = bench.app.focused().selection.main().unwrap();
        let shot = bench
            .app
            .focused()
            .document
            .clip(shown)
            .unwrap()
            .content
            .composite()
            .expect("the shot is selected");
        let right = bench.clip_rect(shown.0).right_center() - egui::vec2(2.0, 0.0);
        bench.drag(right, egui::vec2(-bench.frames(20), 0.0));
        let trimmed = bench.app.focused().document.clip(shown).unwrap();
        assert_eq!(trimmed.source_range, TimeCode(0)..TimeCode(40));

        bench.modifiers = egui::Modifiers::NONE;
        let at = bench.clip_rect(shown.0).center();
        for _ in 0..2 {
            bench.frame(vec![egui::Event::PointerMoved(at), bench.button(at, true)]);
            bench.frame(vec![bench.button(at, false)]);
        }
        bench.app.take_timeline_step(&bench.ctx);
        assert_eq!(bench.app.focused().open_timeline(), shot);
        bench.settle();
        // The picture clip kept its id and is drawn on the shot's timeline.
        bench.clip_rect(1);
        bench.key(egui::Key::ArrowUp, egui::Modifiers::CTRL);
        bench.app.take_timeline_step(&bench.ctx);
        assert_eq!(
            bench.app.focused().open_timeline(),
            kinewright_core::MAIN_TIMELINE
        );
    }

    struct PaintedReadout {
        text: String,
        refusal: String,
        rect: egui::Rect,
    }

    fn cuts() -> Document {
        let mut document = shot();
        document.tracks[0].clips = vec![
            clip(1, 100..160, 0, Some(1)),
            clip(3, 200..260, 60, Some(2)),
            clip(5, 300..360, 120, Some(3)),
        ];
        document.tracks[1].clips = vec![
            clip(2, 100..160, 0, Some(1)),
            clip(4, 200..260, 60, Some(2)),
            clip(6, 300..360, 120, Some(3)),
        ];
        document.duration = TimeCode(180);
        document.validate().expect("the fixture is a legal project");
        document
    }

    impl Bench {
        fn tool(&mut self, key: egui::Key) {
            self.key(key, egui::Modifiers::NONE);
        }

        fn left_edge(&self, id: u64) -> egui::Pos2 {
            self.clip_rect(id).left_center() + egui::vec2(2.0, 0.0)
        }

        fn right_edge(&self, id: u64) -> egui::Pos2 {
            self.clip_rect(id).right_center() - egui::vec2(2.0, 0.0)
        }

        fn readout(&self) -> Option<PaintedReadout> {
            self.rects.iter().rev().find_map(|(name, rect)| {
                let shown = name
                    .strip_prefix("timeline_trim_readout:")?
                    .strip_suffix(":0")?;
                let (text, refusal) = shown.split_once('\n')?;
                Some(PaintedReadout {
                    text: text.to_owned(),
                    refusal: refusal.to_owned(),
                    rect: *rect,
                })
            })
        }
    }

    #[test]
    fn the_roll_tool_moves_a_cut_on_every_linked_track_from_either_side() {
        let mut bench = Bench::new(cuts());
        bench.tool(egui::Key::N);
        bench.drag(bench.right_edge(1), egui::vec2(bench.frames(10), 0.0));
        assert_eq!(
            bench.layout(),
            [
                (1, 1, 0, 100, 170),
                (1, 3, 70, 210, 260),
                (1, 5, 120, 300, 360),
                (2, 2, 0, 100, 170),
                (2, 4, 70, 210, 260),
                (2, 6, 120, 300, 360)
            ],
            "picture and sound cut later, and the outer ends stay"
        );
        assert_eq!(bench.revision(), 1, "as one edit");
        bench.app.undo();
        bench.settle();
        assert_eq!(bench.layout(), layout(&cuts()), "which one undo takes back");

        bench.drag(bench.left_edge(3), egui::vec2(-bench.frames(10), 0.0));
        assert_eq!(
            bench.layout(),
            [
                (1, 1, 0, 100, 150),
                (1, 3, 50, 190, 260),
                (1, 5, 120, 300, 360),
                (2, 2, 0, 100, 150),
                (2, 4, 50, 190, 260),
                (2, 6, 120, 300, 360)
            ],
            "the incoming clip's edge rolls the same cut"
        );
    }

    #[test]
    fn shift_rolls_one_track_into_a_split_edit_that_a_linked_roll_keeps() {
        let mut bench = Bench::new(cuts());
        bench.tool(egui::Key::N);
        bench.modifiers = egui::Modifiers::ALT | egui::Modifiers::SHIFT;
        bench.drag(bench.right_edge(1), egui::vec2(bench.frames(10), 0.0));
        bench.modifiers = egui::Modifiers::ALT;
        let layout = bench.layout();
        assert_eq!(layout[..2], [(1, 1, 0, 100, 170), (1, 3, 70, 210, 260)]);
        assert_eq!(
            layout[3..5],
            [(2, 2, 0, 100, 160), (2, 4, 60, 200, 260)],
            "the sound cut stays where it was"
        );
        let document = Arc::clone(&bench.app.focused().document);
        assert_eq!(
            linked_members(&document, ClipId(1)).len(),
            2,
            "still linked"
        );

        bench.drag(bench.right_edge(1), egui::vec2(bench.frames(5), 0.0));
        let layout = bench.layout();
        assert_eq!(layout[..2], [(1, 1, 0, 100, 175), (1, 3, 75, 215, 260)]);
        assert_eq!(
            layout[3..5],
            [(2, 2, 0, 100, 165), (2, 4, 65, 205, 260)],
            "the sound follows ten frames behind, as it did"
        );
    }

    #[test]
    fn the_slip_tool_plays_earlier_source_in_the_same_place_and_says_which() {
        let mut bench = Bench::new(cuts());
        bench.tool(egui::Key::Y);
        let from = bench.clip_rect(3).center();
        let to = from + egui::vec2(bench.frames(12), 0.0);
        bench.press(from);
        bench.glide(from, to);
        let PaintedReadout {
            text,
            refusal,
            rect: at,
        } = bench.readout().expect("the slip is described");
        assert_eq!(
            text,
            "Slip −12f · 2 clips · In 00:00:06:08 · Out 00:00:08:08"
        );
        assert_eq!(refusal, "");
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1_800.0, 420.0));
        assert!(screen.contains_rect(at), "{at:?} is in view");
        assert_eq!(bench.revision(), 0);
        bench.release(to);
        let mut slipped = layout(&cuts());
        slipped[1] = (1, 3, 60, 188, 248);
        slipped[4] = (2, 4, 60, 188, 248);
        assert_eq!(bench.layout(), slipped, "its sound slips with it");
        bench.app.undo();
        bench.settle();
        assert_eq!(bench.layout(), layout(&cuts()));
    }

    #[test]
    fn mixed_rate_slips_show_the_shot_out_that_keeps_duration_and_refuse_media_drift() {
        let mut document = shot();
        let composite = kinewright_core::CompositeId(1);
        Operation::AddComposite {
            composite,
            name: "30 fps shot".into(),
        }
        .apply(&mut document)
        .unwrap();
        document.fps = Rational::new(24, 1).unwrap();
        document.tracks[0].clips = vec![clip(1, 0..92, 0, None)];
        document.tracks[1].clips.clear();
        document.duration = TimeCode(74);
        Operation::AddCompositeClip {
            track: V1,
            composite,
            at: TimeCode(74),
            source: TimeCode(0)..TimeCode(92),
        }
        .apply(&mut document)
        .unwrap();
        let nested = document.tracks[0].clips[1].id;
        let mut bench = Bench::new(document.clone());
        bench.tool(egui::Key::Y);
        let by = egui::vec2(-bench.frames(5), 0.0);
        bench.drag(bench.clip_rect(1).center(), by);
        assert_eq!(bench.layout(), layout(&document));
        assert_eq!(bench.revision(), 0);

        let from = bench.clip_rect(nested.0).center();
        bench.press(from);
        bench.glide(from, from + by);
        assert_eq!(
            bench.readout().unwrap().text,
            "Slip +6f · In 00:00:00:06 · Out 00:00:03:09"
        );
        bench.release(from + by);
        let edited = &bench.app.focused().document;
        assert_eq!(
            edited.clip(nested).unwrap().source_range,
            TimeCode(6)..TimeCode(99)
        );
        assert_eq!(edited.duration, TimeCode(148));
    }

    #[test]
    fn the_slide_tool_moves_a_clip_between_its_neighbours_and_keeps_both_ends() {
        let mut bench = Bench::new(cuts());
        bench.tool(egui::Key::U);
        bench.drag(
            bench.clip_rect(3).center(),
            egui::vec2(bench.frames(10), 0.0),
        );
        assert_eq!(
            bench.layout(),
            [
                (1, 1, 0, 100, 170),
                (1, 3, 70, 200, 260),
                (1, 5, 130, 310, 360),
                (2, 2, 0, 100, 170),
                (2, 4, 70, 200, 260),
                (2, 6, 130, 310, 360)
            ]
        );
        assert_eq!(bench.revision(), 1);
    }

    fn overwrite_picture(document: &mut Document, at: i64) {
        Operation::PatchedThreePointEdit {
            asset: AssetId(1),
            source_in: Some(TimeCode(300)),
            source_out: Some(TimeCode(360)),
            timeline_in: Some(TimeCode(at)),
            timeline_out: None,
            mode: kinewright_core::ThreePointMode::Overwrite,
            video_track: Some(V1),
            audio_track: None,
        }
        .apply(document)
        .unwrap();
    }

    #[test]
    fn a_cutaway_slides_over_continuous_sound_and_the_interview_slips_as_one() {
        for (at, sound_in, sound_out) in [(60, 0, 180), (100, 0, 180), (60, 20, 180), (60, 0, 160)]
        {
            let mut document = cuts();
            document.tracks[0].clips = vec![clip(1, 100..280, 0, Some(1))];
            document.tracks[1].clips =
                vec![clip(2, 100 + sound_in..100 + sound_out, sound_in, Some(1))];
            overwrite_picture(&mut document, at);
            let cutaway = document.tracks[0].clips[1].id.0;
            let returning = document.tracks[0].clips[2].id.0;
            let mut bench = Bench::new(document.clone());
            bench.tool(egui::Key::Y);
            bench.drag(
                bench.clip_rect(1).center(),
                egui::vec2(bench.frames(5), 0.0),
            );
            assert_eq!(
                bench.layout(),
                [
                    (1, 1, 0, 95, 95 + at),
                    (1, cutaway, at, 300, 360),
                    (1, returning, at + 60, 155 + at, 275),
                    (2, 2, sound_in, 95 + sound_in, 95 + sound_out),
                ]
            );
            bench.key(egui::Key::Z, egui::Modifiers::CTRL);
            assert_eq!(bench.layout(), layout(&document));
            bench.tool(egui::Key::U);
            for id in [1, 2, returning] {
                bench.drag(
                    bench.clip_rect(id).center(),
                    egui::vec2(bench.frames(6), 0.0),
                );
                assert!(bench.app.status.contains("shares picture or sound"));
                assert_eq!(bench.layout(), layout(&document));
            }
            bench.drag(
                bench.clip_rect(cutaway).center(),
                egui::vec2(bench.frames(6), 0.0),
            );
            assert_eq!(
                bench.layout(),
                [
                    (1, 1, 0, 100, 106 + at),
                    (1, cutaway, at + 6, 300, 360),
                    (1, returning, at + 66, 166 + at, 280),
                    (2, 2, sound_in, 100 + sound_in, 100 + sound_out),
                ]
            );
        }
    }

    #[test]
    fn slipping_dialogue_after_a_one_frame_slide_leaves_the_returning_shot_alone() {
        let mut document = cuts();
        document.tracks[0].clips = vec![clip(1, 100..280, 0, Some(1))];
        document.tracks[1].clips = vec![
            clip(2, 100..160, 0, Some(1)),
            clip(4, 160..220, 60, Some(1)),
            clip(6, 220..280, 120, Some(1)),
        ];
        overwrite_picture(&mut document, 60);
        Operation::SlideClip {
            clip: ClipId(4),
            to: TimeCode(61),
        }
        .apply(&mut document)
        .unwrap();
        let mut expected = layout(&document);
        expected[4] = (2, 4, 61, 155, 215);
        let mut bench = Bench::new(document);
        bench.tool(egui::Key::Y);
        bench.drag(
            bench.clip_rect(4).center(),
            egui::vec2(bench.frames(5), 0.0),
        );
        assert_eq!(bench.layout(), expected);
    }

    #[test]
    fn separately_cut_dialogue_under_a_cutaway_stays_independent() {
        let mut document = cuts();
        for clip in document
            .tracks
            .iter_mut()
            .flat_map(|track| &mut track.clips)
        {
            clip.link = Some(LinkId(1));
        }
        overwrite_picture(&mut document, 60);
        let mut bench = Bench::new(document.clone());
        bench.tool(egui::Key::Y);
        bench.drag(
            bench.clip_rect(1).center(),
            egui::vec2(bench.frames(5), 0.0),
        );
        let mut expected = layout(&document);
        expected[0] = (1, 1, 0, 95, 155);
        expected[3] = (2, 2, 0, 95, 155);
        assert_eq!(bench.layout(), expected);

        bench.drag(
            bench.clip_rect(4).center(),
            egui::vec2(bench.frames(5), 0.0),
        );
        expected[4] = (2, 4, 60, 195, 255);
        assert_eq!(bench.layout(), expected);

        bench.tool(egui::Key::U);
        bench.drag(
            bench.clip_rect(4).center(),
            egui::vec2(bench.frames(6), 0.0),
        );
        expected[3] = (2, 2, 0, 95, 161);
        expected[4] = (2, 4, 66, 195, 255);
        expected[5] = (2, 6, 126, 306, 360);
        assert_eq!(bench.layout(), expected);

        bench.tool(egui::Key::Y);
        bench.drag(
            bench.clip_rect(4).center(),
            egui::vec2(bench.frames(5), 0.0),
        );
        expected[4] = (2, 4, 66, 190, 250);
        assert_eq!(bench.layout(), expected);
    }

    #[test]
    fn a_trim_tool_never_moves_a_clip_and_escape_or_coming_home_changes_nothing() {
        let mut bench = Bench::new(cuts());
        bench.tool(egui::Key::N);
        let from = bench.clip_rect(3).center();
        let to = from + egui::vec2(bench.frames(20), 0.0);
        bench.press(from);
        bench.glide(from, to);
        let PaintedReadout { refusal, .. } = bench.readout().expect("the roll says why it cannot");
        assert!(refusal.contains("Drag the edge"), "{refusal}");
        bench.release(to);
        assert_eq!(bench.layout(), layout(&cuts()), "a body is not a cut");
        assert!(
            bench.app.status.contains("Drag the edge"),
            "{}",
            bench.app.status
        );

        let edge = bench.right_edge(1);
        bench.press(edge);
        bench.glide(edge, edge + egui::vec2(bench.frames(10), 0.0));
        bench.glide(edge + egui::vec2(bench.frames(10), 0.0), edge);
        assert!(bench.readout().unwrap().text.starts_with("Roll 0f"));
        bench.release(edge);

        bench.tool(egui::Key::Y);
        bench.press(from);
        bench.glide(from, to);
        bench.frame(vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        bench.release(to);
        assert_eq!(bench.layout(), layout(&cuts()));
        assert_eq!(bench.revision(), 0, "nothing was written");

        bench.tool(egui::Key::V);
        bench.drag(
            bench.clip_rect(5).center(),
            egui::vec2(bench.frames(10), 0.0),
        );
        assert_eq!(
            bench.layout()[2].2,
            130,
            "the select tool moves clips again"
        );
    }

    #[test]
    fn a_roll_is_refused_across_a_gap_or_where_a_linked_track_has_no_cut() {
        let mut bench = Bench::new(shot());
        bench.tool(egui::Key::N);
        bench.drag(bench.right_edge(1), egui::vec2(bench.frames(10), 0.0));
        assert_eq!(bench.layout(), layout(&shot()));
        assert!(
            bench.app.status.contains("no clip right after it"),
            "{}",
            bench.app.status
        );

        let mut document = cuts();
        document.tracks[1].clips.remove(1);
        let mut bench = Bench::new(document.clone());
        bench.tool(egui::Key::N);
        bench.drag(bench.right_edge(1), egui::vec2(bench.frames(10), 0.0));
        assert_eq!(bench.layout(), layout(&document), "no track is left behind");
        assert_eq!(
            bench.app.status,
            "Clip 3 has no linked clip on A2 to meet clip 2. Shift-drag to roll this track alone."
        );
        bench.modifiers = egui::Modifiers::ALT | egui::Modifiers::SHIFT;
        bench.drag(bench.right_edge(1), egui::vec2(bench.frames(10), 0.0));
        let layout = bench.layout();
        assert_eq!(
            [layout[0], layout[1], layout[3]],
            [
                (1, 1, 0, 100, 170),
                (1, 3, 70, 210, 260),
                (2, 2, 0, 100, 160)
            ],
            "Shift rolls the picture alone"
        );
    }

    #[test]
    fn a_trim_past_the_media_of_any_linked_clip_is_refused() {
        let mut document = cuts();
        document.tracks.retain(|track| track.id != V2);
        document.tracks[1].clips[1] = clip(4, 5..65, 60, Some(2));
        let mut bench = Bench::new(document.clone());
        bench.tool(egui::Key::N);
        let from = bench.left_edge(3);
        let to = from - egui::vec2(bench.frames(10), 0.0);
        bench.press(from);
        bench.glide(from, to);
        let PaintedReadout {
            text,
            refusal,
            rect,
        } = bench.readout().expect("the roll is described");
        let ruler_top = bench.rect("timeline_track:1").top() - crate::theme::size::RULER_HEIGHT;
        assert!(rect.top() >= ruler_top, "The full refusal must be visible");
        assert_eq!(text, "Roll −10f · cut 00:00:01:20 · 2 tracks");
        assert_eq!(
            refusal,
            "Clip 4 has only 5 frames of media before its in point."
        );
        bench.release(to);
        assert_eq!(bench.layout(), layout(&document));

        bench.tool(egui::Key::Y);
        bench.drag(
            bench.clip_rect(3).center(),
            egui::vec2(bench.frames(10), 0.0),
        );
        assert_eq!(bench.layout(), layout(&document));
        assert_eq!(
            bench.app.status,
            "Clip 4 has only 5 frames of source before its in point."
        );
        assert_eq!(bench.revision(), 0);
    }

    #[test]
    fn an_edit_landing_mid_trim_lets_go_of_it() {
        let mut bench = Bench::new(cuts());
        bench.tool(egui::Key::N);
        let from = bench.right_edge(1);
        let to = from + egui::vec2(bench.frames(10), 0.0);
        bench.press(from);
        bench.glide(from, to);
        bench.app.add_marker_at_playhead();
        bench.settle();
        bench.release(to);
        assert_eq!(bench.layout(), layout(&cuts()), "the roll did not land");
        assert_eq!(bench.revision(), 1, "only the marker did");
        assert!(
            bench.app.status.contains("changed during the drag"),
            "{}",
            bench.app.status
        );
    }

    #[test]
    fn the_toolbar_and_shortcuts_select_the_timeline_tool() {
        let mut bench = Bench::new(cuts());
        for (key, tool) in [
            (egui::Key::N, TimelineTool::Roll),
            (egui::Key::Y, TimelineTool::Slip),
            (egui::Key::U, TimelineTool::Slide),
            (egui::Key::V, TimelineTool::Select),
        ] {
            bench.tool(key);
            assert_eq!(bench.app.timeline_tool, tool);
        }
        bench.modifiers = egui::Modifiers::NONE;
        bench.click(bench.rect("timeline_tool").center());
        bench.click(bench.rect("timeline_tool:1").center());
        assert_eq!(bench.app.timeline_tool, TimelineTool::Roll);
    }
}
