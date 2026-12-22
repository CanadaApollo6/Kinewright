//! What dragging a clip, a trim handle or a marker edits.
//!
//! The edit comes from where the pointer is now and where it took hold, both
//! in timeline frames. It is never a sum of per-frame deltas, so it survives a
//! scroll or a zoom in the middle of the gesture, and egui's `drag_delta`,
//! which is zero on the frame that releases, has no part in it.
//!
//! While the pointer is down the timeline draws the document the release would
//! produce, so linked clips, trims and track changes preview exactly.

use std::collections::BTreeSet;

use super::{
    Arc, Clip, ClipBounds, ClipContent, ClipId, ClipMove, Document, KinewrightApp, MarkerId,
    Operation, TimeCode, TrackId, TrackKind, TrimEdge, collect_clip_bounds, egui, linked_members,
    linked_minimum_primary_start, linked_moves, linked_trim_operations, marker_snap_candidates,
    nearest_snap, project_delta_to_source, shot_rate, snap_candidates, snap_move,
};
use kinewright_core::{BatchError, OpError, TimelineRevision, apply_batch};

const MEMORY_ID: &str = "timeline-drag";
/// How long a released drag keeps its preview while the core answers. Without
/// it the clip would flash back to its old place for a frame or two.
const SETTLE_SECONDS: f64 = 0.5;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum DragTarget {
    Clip(ClipId),
    ClipStart(ClipId),
    ClipEnd(ClipId),
    Marker(MarkerId),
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
    operations: Vec<Operation>,
    outcome: Result<Arc<Document>, String>,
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
struct Plan {
    operations: Vec<Operation>,
    guide: Option<i64>,
    ghost: Option<Ghost>,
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
}

impl DragFrame {
    pub(super) fn holds_clip(&self, id: ClipId) -> bool {
        matches!(
            self.held,
            Some(DragTarget::Clip(held) | DragTarget::ClipStart(held) | DragTarget::ClipEnd(held))
                if held == id
        )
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
    let cancelled =
        ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    let plan = view
        .filter(|_| !cancelled)
        .and_then(|view| plan(document, &held, &view));
    let Some(plan) = plan else {
        // Escape, or an agent removed the clip from under the pointer.
        forget();
        return out;
    };
    out.held = Some(held.target);
    out.guide = plan.guide;
    let released = !ui.input(|input| input.pointer.primary_down());
    if plan.operations.is_empty() {
        if released {
            forget();
        }
        return out;
    }
    let preview = cached
        .filter(|cached| cached.revision == revision && cached.operations == plan.operations)
        .unwrap_or_else(|| preview(document, revision, plan.operations));
    match &preview.outcome {
        Ok(shown) => out.shown = Arc::clone(shown),
        Err(reason) => {
            out.refused = plan.ghost;
            if released {
                out.notice = Some(reason.clone());
            }
        }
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

fn preview(document: &Document, revision: TimelineRevision, operations: Vec<Operation>) -> Preview {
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
        Err(BatchError::OperationFailed { error, .. }) => Err(error.to_string()),
        Err(error) => Err(error.to_string()),
    };
    Preview {
        revision,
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
    match held.target {
        DragTarget::Clip(id) if moves_others(document, id, &held.along) => {
            plan_move_all(document, id, &held.along, delta, view)
        }
        DragTarget::Clip(id) => plan_move(document, id, delta, view),
        DragTarget::ClipStart(id) => plan_trim(document, id, delta, TrimEdge::Left, view),
        DragTarget::ClipEnd(id) => plan_trim(document, id, delta, TrimEdge::Right, view),
        DragTarget::Marker(id) => plan_marker(document, id, delta, view),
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
    let (source_fps, source_end) = match &clip.content {
        ClipContent::Media => {
            let asset = document.asset(clip.asset)?;
            (
                kinewright_core::clip_effective_fps(asset.fps, clip).ok()?,
                asset.duration.0,
            )
        }
        // A shot can be shown past its end, where it is empty.
        ClipContent::Composite(shot) => (shot_rate(document, clip, *shot).ok()?, i64::MAX),
        _ => (document.fps, i64::MAX),
    };
    let home = match edge {
        TrimEdge::Left => start,
        TrimEdge::Right => end,
    };
    let bounds = collect_clip_bounds(document);
    // A trim stops at its neighbour. Every linked clip moves the same edge, so
    // the nearest neighbour of any of them is the limit.
    let room = trim_room(document, id, &bounds, edge);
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
    let source_delta = project_delta_to_source(to.saturating_sub(home), document.fps, source_fps);
    let (from, until) = (clip.source_range.start.0, clip.source_range.end.0);
    let new_source = match edge {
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
    };
    let operations = if new_source == clip.source_range {
        Vec::new()
    } else {
        linked_trim_operations(document, id, new_source, edge).ok()?
    };
    Some(Plan {
        operations,
        guide: guide.filter(|guide| *guide == to),
        ghost: None,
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
        ghost: None,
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
            self.send_operations(operations);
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
    use crate::app::in1_tests::{in1_drain_core, in1_harness, in1_shutdown};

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
            let (app, engine) = in1_harness(document);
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
            in1_drain_core(&mut self.app, 0);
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
            self.settle();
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
        assert_eq!(bench.app.focused().selected_clip, Some(ClipId(1)));
        bench.app.undo();
        bench.settle();
        assert_eq!(bench.layout(), before, "one undo puts both clips back");
    }

    #[test]
    fn dragging_a_trim_handle_trims_the_clip_and_its_linked_sound() {
        let mut bench = Bench::new(shot());
        let right = bench.clip_rect(1).right_center() - egui::vec2(2.0, 0.0);
        bench.drag(right, egui::vec2(-bench.frames(15), 0.0));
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
        let selection = crate::selection::Selection {
            main: Some(ClipId(1)),
            others: BTreeSet::from([ClipId(5)]),
        };
        bench.app.focused_mut().set_selection(selection);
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
        let canvas_left = bench.clip_rect(1).left() - bench.frames(60);
        let y = bench.rect("timeline_track:3").top() - 12.0;
        let at = egui::pos2(canvas_left + bench.frames(20) + 3.0, y);
        bench.drag(at, egui::vec2(bench.frames(13), 0.0));
        assert_eq!(
            bench.app.focused().document.markers[0].position,
            TimeCode(33)
        );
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
        bench.app.focused_mut().selected_clip = Some(ClipId(1));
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

        bench.app.focused_mut().selected_clip = Some(ClipId(4));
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
        bench.app.focused_mut().selected_clip = Some(ClipId(1));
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
        let ids = |document: &Document, id| {
            linked_members(document, ClipId(id))
                .iter()
                .map(|(_, clip)| clip.id.0)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(&document, 1), [1, 2]);
        assert_eq!(ids(&document, 4), [4, 5]);
        assert_eq!(ids(&document, 5), [4, 5]);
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
        bench.app.focused_mut().selected_clip = Some(ClipId(3));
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

    #[test]
    fn backspace_deletes_and_ctrl_shift_z_redoes() {
        let mut bench = Bench::new(shot());
        bench.app.focused_mut().selected_clip = Some(ClipId(3));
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
        bench.app.focused_mut().selected_clip = Some(ClipId(3));
        bench.click(egui::pos2(x, lane.top() - 12.0));
        assert_eq!(bench.app.focused().selected_clip, Some(ClipId(3)));
        assert_eq!(bench.app.focused().position, TimeCode(90));
        bench.click(egui::pos2(x, lane.center().y));
        assert_eq!(bench.app.focused().selected_clip, None);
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
    fn clicks_with_ctrl_and_shift_build_a_selection_and_delete_takes_all_of_it() {
        let mut bench = Bench::new(three_clips());
        let before = bench.layout();
        let at = |bench: &Bench, id| bench.clip_rect(id).center();
        bench.click_with(at(&bench, 1), egui::Modifiers::NONE);
        assert_eq!(bench.selected(), [1, 2], "picture and sound together");
        bench.click_with(at(&bench, 4), egui::Modifiers::COMMAND);
        assert_eq!(bench.selected(), [1, 2, 4]);
        assert_eq!(bench.app.focused().selected_clip, Some(ClipId(4)));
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
        let shown = bench.app.focused().selected_clip.unwrap();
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
}
