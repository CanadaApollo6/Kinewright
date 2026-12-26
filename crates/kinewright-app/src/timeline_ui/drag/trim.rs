use std::collections::{BTreeMap, BTreeSet};

use eframe::egui;
use kinewright_core::{
    Clip, ClipContent, ClipId, Document, Operation, Rational, TimeCode, TimelineRevision, Track,
    TrackId, map_frames, map_source_range_to_project,
};

use super::super::{
    ClipBounds, TrimEdge, collect_clip_bounds, constant_rate, format_timecode, is_internal_marker,
    lane_caption, linked_members, nearest_snap, project_delta_to_source, snap_move, speed_ramps,
};
use super::{DragTarget, DragView, Ghost, Plan, Readout};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub(crate) enum TimelineTool {
    #[default]
    Select,
    Roll,
    Slip,
    Slide,
}

impl TimelineTool {
    pub(crate) const ALL: [Self; 4] = [Self::Select, Self::Roll, Self::Slip, Self::Slide];

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Select => "Select",
            Self::Roll => "Roll",
            Self::Slip => "Slip",
            Self::Slide => "Slide",
        }
    }

    pub(crate) const fn hint(self) -> &'static str {
        match self {
            Self::Select => "Drag a clip to move it or drag an edge to trim it.",
            Self::Roll => {
                "Drag a cut to trim both sides. Shift-drag the audio cut for a J-cut or L-cut. Hold Alt to bypass snapping."
            }
            Self::Slip => {
                "Drag right for earlier source frames or left for later ones. The clip stays in place."
            }
            Self::Slide => {
                "Drag a clip to move it and trim its neighbors. Hold Alt to bypass snapping."
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RollScope {
    Linked,
    ThisTrack,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Cut {
    track: TrackId,
    left: ClipBounds,
    right: ClipBounds,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Slide {
    track: TrackId,
    left: ClipBounds,
    clip: ClipBounds,
    right: ClipBounds,
}

#[derive(Clone, PartialEq, Eq, Debug)]
enum Edit {
    Roll { cuts: Vec<Cut>, scope: RollScope },
    Slip(Vec<ClipId>),
    Slide(Vec<Slide>),
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub(in crate::timeline_ui) struct Gesture {
    tool: TimelineTool,
    held: ClipBounds,
    track: TrackId,
    revision: TimelineRevision,
    edit: Result<Edit, String>,
}

impl Gesture {
    pub(super) fn show_slip_points(&self, preview: &Document, readout: &mut Readout) {
        if self.tool == TimelineTool::Slip
            && let Some(clip) = preview.clip(self.held.id)
            && let Some(SourceClock { native, .. }) = source_clock(preview, clip)
        {
            readout.text = format!(
                "{} · In {} · Out {}",
                readout.text,
                format_timecode(clip.source_range.start, native),
                format_timecode(clip.source_range.end, native)
            );
        }
    }

    pub(super) fn is_stale(&self, current: TimelineRevision) -> bool {
        self.revision != current
    }

    pub(super) fn holds_clip(&self, id: ClipId) -> bool {
        self.held.id == id
            || match &self.edit {
                Ok(Edit::Roll { cuts, .. }) => cuts
                    .iter()
                    .any(|cut| cut.left.id == id || cut.right.id == id),
                Ok(Edit::Slip(clips)) => clips.contains(&id),
                Ok(Edit::Slide(slides)) => slides.iter().any(|slide| slide.clip.id == id),
                Err(_) => false,
            }
    }
}

pub(in crate::timeline_ui) fn grip(
    document: &Document,
    revision: TimelineRevision,
    tool: TimelineTool,
    target: DragTarget,
    modifiers: egui::Modifiers,
) -> Option<DragTarget> {
    let id = match target {
        DragTarget::Clip(id) | DragTarget::ClipStart(id) | DragTarget::ClipEnd(id) => id,
        DragTarget::Marker(_) | DragTarget::Trim(_) | DragTarget::Speed(_) => return Some(target),
    };
    let (track, held) = document.tracks.iter().find_map(|track| {
        let clip = track.clips.iter().find(|clip| clip.id == id)?;
        Some((track, ClipBounds::of(document, clip)?))
    })?;
    let edit = match tool {
        TimelineTool::Select => return Some(target),
        TimelineTool::Roll => {
            let scope = if modifiers.shift {
                RollScope::ThisTrack
            } else {
                RollScope::Linked
            };
            match target {
                DragTarget::ClipStart(_) => roll(document, track, held, TrimEdge::Left, scope),
                DragTarget::ClipEnd(_) => roll(document, track, held, TrimEdge::Right, scope),
                _ => Err("Roll moves a cut. Drag the edge where two clips meet.".to_owned()),
            }
        }
        TimelineTool::Slip => slip(document, id),
        TimelineTool::Slide => slide(document, id),
    };
    Some(DragTarget::Trim(Gesture {
        tool,
        held,
        track: track.id,
        revision,
        edit,
    }))
}

fn beside(
    document: &Document,
    track: &Track,
    of: ClipBounds,
    edge: TrimEdge,
) -> Option<ClipBounds> {
    track
        .clips
        .iter()
        .filter_map(|clip| ClipBounds::of(document, clip))
        .find(|other| {
            other.id != of.id
                && match edge {
                    TrimEdge::Left => other.end == of.start,
                    TrimEdge::Right => other.start == of.end,
                }
        })
}

fn roll(
    document: &Document,
    track: &Track,
    held: ClipBounds,
    edge: TrimEdge,
    scope: RollScope,
) -> Result<Edit, String> {
    let other = beside(document, track, held, edge).ok_or_else(|| {
        let side = match edge {
            TrimEdge::Left => "before",
            TrimEdge::Right => "after",
        };
        format!(
            "Clip {} has no clip right {side} it to roll against.",
            held.id
        )
    })?;
    let (left, right) = match edge {
        TrimEdge::Left => (other, held),
        TrimEdge::Right => (held, other),
    };
    if scope == RollScope::ThisTrack {
        let cuts = vec![Cut {
            track: track.id,
            left,
            right,
        }];
        return Ok(Edit::Roll { cuts, scope });
    }
    let spans = |id| {
        linked_members(document, id)
            .into_iter()
            .filter_map(|(track, clip)| Some((track, ClipBounds::of(document, &clip)?)))
            .collect::<Vec<_>>()
    };
    let (lefts, rights) = (spans(left.id), spans(right.id));
    let tracks = lefts
        .iter()
        .chain(&rights)
        .map(|(track, _)| *track)
        .collect::<BTreeSet<_>>();
    let cuts = tracks
        .into_iter()
        .map(|on| {
            let here = |side: &[(TrackId, ClipBounds)]| {
                side.iter()
                    .filter(|(track, _)| *track == on)
                    .map(|(_, span)| *span)
                    .collect::<Vec<_>>()
            };
            let (outgoing, incoming) = (here(&lefts), here(&rights));
            outgoing
                .iter()
                .find_map(|left| {
                    let right = incoming.iter().find(|right| right.start == left.end)?;
                    Some(Cut {
                        track: on,
                        left: *left,
                        right: *right,
                    })
                })
                .ok_or_else(|| {
                    let caption = document
                        .tracks
                        .iter()
                        .enumerate()
                        .find(|(_, track)| track.id == on)
                        .map_or_else(
                            || format!("track {on}"),
                            |(index, track)| lane_caption(track, index).0,
                        );
                    let alone = "Shift-drag to roll this track alone.";
                    match (outgoing.first(), incoming.first()) {
                        (Some(outgoing), None) => format!(
                            "Clip {} has no linked clip on {caption} to meet clip {}. {alone}",
                            right.id, outgoing.id
                        ),
                        (None, Some(incoming)) => format!(
                            "Clip {} has no linked clip on {caption} to meet clip {}. {alone}",
                            left.id, incoming.id
                        ),
                        (Some(outgoing), Some(incoming)) => format!(
                            "On {caption}, clips {} and {} do not meet at a cut. {alone}",
                            outgoing.id, incoming.id
                        ),
                        (None, None) => format!("Nothing on {caption} meets this cut. {alone}"),
                    }
                })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Edit::Roll { cuts, scope })
}

fn covers_three_quarters_of_shorter(a: ClipBounds, b: ClipBounds) -> bool {
    let shared = a.end.min(b.end) - a.start.max(b.start);
    let shorter = (a.end - a.start).min(b.end - b.start);
    shared >= shorter - shorter / 4
}

fn shares_source_time(document: &Document, a: &Clip, b: &Clip) -> bool {
    if a.time_remap.is_some() && b.time_remap.is_some() {
        return speed_ramps::in_step(document, a, b);
    }
    if a.asset != b.asset
        || a.content != b.content
        || a.speed_percent != b.speed_percent
        || a.time_remap.is_some()
        || b.time_remap.is_some()
        || a.source_range.end <= b.source_range.start
        || b.source_range.end <= a.source_range.start
    {
        return false;
    }
    let Some(clock) = source_clock(document, a) else {
        return false;
    };
    let origin = |clip: &Clip| {
        let source_in = map_frames(clip.source_range.start, clock.playback, document.fps).ok()?;
        Some(clip.timeline_start.0 - source_in.0)
    };
    let rounding = u64::from(clock.playback != document.fps);
    matches!((origin(a), origin(b)), (Some(x), Some(y)) if x.abs_diff(y) <= rounding)
}

fn sync_group(document: &Document, id: ClipId) -> BTreeSet<ClipId> {
    let mut group = BTreeSet::from([id]);
    let Some(link) = document.clip(id).and_then(|clip| clip.link) else {
        return group;
    };
    let tracks = document
        .tracks
        .iter()
        .map(|track| {
            track
                .clips
                .iter()
                .filter(|clip| clip.link == Some(link))
                .filter_map(|clip| Some((clip, ClipBounds::of(document, clip)?)))
                .collect::<Vec<_>>()
        })
        .filter(|pieces| !pieces.is_empty())
        .collect::<Vec<_>>();
    let mut linked = BTreeMap::<ClipId, Vec<ClipId>>::new();
    let mut join = |a, b| {
        linked.entry(a).or_default().push(b);
        linked.entry(b).or_default().push(a);
    };
    for (i, pieces) in tracks.iter().enumerate() {
        for others in &tracks[i + 1..] {
            let single_pair = pieces.len() == 1 && others.len() == 1;
            let mut matched = BTreeSet::new();
            let mut aligned = Vec::new();
            for &(a, piece) in pieces {
                for &(b, other) in others {
                    if single_pair || covers_three_quarters_of_shorter(piece, other) {
                        join(piece.id, other.id);
                        matched.extend([piece.id, other.id]);
                    } else if piece.start < other.end
                        && other.start < piece.end
                        && shares_source_time(document, a, b)
                    {
                        aligned.push((piece.id, other.id));
                    }
                }
            }
            for (a, b) in aligned {
                if !matched.contains(&a) || !matched.contains(&b) {
                    join(a, b);
                }
            }
        }
    }
    let mut pending = vec![id];
    while let Some(clip) = pending.pop() {
        if let Some(neighbors) = linked.get(&clip) {
            pending.extend(neighbors.iter().copied().filter(|next| group.insert(*next)));
        }
    }
    group
}

fn slip(document: &Document, id: ClipId) -> Result<Edit, String> {
    let members = sync_group(document, id);
    if let Some(clip) = members
        .iter()
        .filter_map(|id| document.clip(*id))
        .find(|clip| clip.content.is_span())
    {
        return Err(format!(
            "Clip {} is a title or generated clip, with no source to slip.",
            clip.id
        ));
    }
    Ok(Edit::Slip(members.into_iter().collect()))
}

fn slide(document: &Document, id: ClipId) -> Result<Edit, String> {
    let group = sync_group(document, id);
    let mut members = linked_members(document, id);
    members.retain(|(_, clip)| group.contains(&clip.id));
    let tracks = members
        .iter()
        .map(|(track, _)| *track)
        .collect::<BTreeSet<_>>();
    if tracks.len() != members.len() || members.len() != group.len() {
        return Err(
            "This clip shares picture or sound across a cut. Slide the cutaway instead.".to_owned(),
        );
    }
    let slides = members
        .into_iter()
        .map(|(on, clip)| {
            let track = document.tracks.iter().find(|track| track.id == on);
            let (Some(track), Some(clip)) = (track, ClipBounds::of(document, &clip)) else {
                return Err(format!("Clip {} is no longer on the timeline.", clip.id));
            };
            let neighbour = |edge| {
                beside(document, track, clip, edge).ok_or_else(|| {
                    let side = match edge {
                        TrimEdge::Left => "before",
                        TrimEdge::Right => "after",
                    };
                    format!("Clip {} has no clip right {side} it to trim.", clip.id)
                })
            };
            Ok(Slide {
                track: on,
                left: neighbour(TrimEdge::Left)?,
                clip,
                right: neighbour(TrimEdge::Right)?,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Edit::Slide(slides))
}

pub(super) fn plan(document: &Document, gesture: &Gesture, delta: i64, view: &DragView) -> Plan {
    match &gesture.edit {
        Ok(Edit::Roll { cuts, scope }) => plan_roll(document, gesture, cuts, *scope, delta, view),
        Ok(Edit::Slip(clips)) => plan_slip(document, gesture, clips, delta),
        Ok(Edit::Slide(slides)) => plan_slide(document, gesture, slides, delta, view),
        Err(reason) => Plan {
            ghost: Some(Ghost {
                track: gesture.track,
                start: gesture.held.start,
                duration: gesture.held.end - gesture.held.start,
            }),
            refusal: Some(reason.clone()),
            readout: Some(Readout {
                text: gesture.tool.name().to_owned(),
                frame: gesture.held.start,
                track: gesture.track,
                refusal: None,
            }),
            ..Plan::default()
        },
    }
}

fn trim_limits(neighbors: impl Iterator<Item = (ClipBounds, ClipBounds)>) -> impl Fn(i64) -> i64 {
    const MIN_CLIP_FRAMES: i64 = 1;
    let (earliest, latest) = neighbors.fold((i64::MIN, i64::MAX), |(low, high), (left, right)| {
        (
            low.max(MIN_CLIP_FRAMES - (left.end - left.start)),
            high.min(right.end - right.start - MIN_CLIP_FRAMES),
        )
    });
    move |delta| delta.clamp(earliest, latest)
}

fn plan_roll(
    document: &Document,
    gesture: &Gesture,
    cuts: &[Cut],
    scope: RollScope,
    delta: i64,
    view: &DragView,
) -> Plan {
    let Some(held) = cuts.iter().find(|cut| cut.track == gesture.track) else {
        return Plan::default();
    };
    let at = held.left.end;
    let clamp = trim_limits(cuts.iter().map(|cut| (cut.left, cut.right)));
    let raw = at + clamp(delta);
    let (to, guide) = if view.snapping_disabled {
        (raw, None)
    } else {
        let mut points = fixed_points(document, view, |id, edge| {
            cuts.iter().any(|cut| match edge {
                TrimEdge::Left => cut.right.id == id,
                TrimEdge::Right => cut.left.id == id,
            })
        });
        points.push(at);
        nearest_snap(raw, &points, view.pixels_per_frame)
    };
    let delta = clamp(to - at);
    let to = at + delta;
    let refusal = cuts
        .iter()
        .find_map(|cut| insufficient_media(document, cut.left.id, cut.right.id, delta));
    let operations = if delta == 0 || refusal.is_some() {
        Vec::new()
    } else {
        cuts.iter()
            .map(|cut| Operation::RollEdit {
                left_clip: cut.left.id,
                right_clip: cut.right.id,
                to: TimeCode(cut.left.end + delta),
            })
            .collect()
    };
    let scope = if scope == RollScope::ThisTrack {
        " · this track only".to_owned()
    } else if cuts.len() > 1 {
        format!(" · {} tracks", cuts.len())
    } else {
        String::new()
    };
    Plan {
        operations,
        guide: guide.filter(|guide| *guide == to),
        ghost: Some(Ghost {
            track: held.track,
            start: held.left.start,
            duration: held.right.end - held.left.start,
        }),
        refusal,
        readout: Some(Readout {
            text: format!(
                "Roll {} · cut {}{scope}",
                signed_frames(delta),
                format_timecode(TimeCode(to), document.fps)
            ),
            frame: to,
            track: held.track,
            refusal: None,
        }),
    }
}

fn plan_slip(document: &Document, gesture: &Gesture, clips: &[ClipId], delta: i64) -> Plan {
    let mut plan = Plan {
        ghost: Some(Ghost {
            track: gesture.track,
            start: gesture.held.start,
            duration: gesture.held.end - gesture.held.start,
        }),
        ..Plan::default()
    };
    for id in clips {
        let Some((clip, clock)) = document
            .clip(*id)
            .and_then(|clip| Some((clip, source_clock(document, clip)?)))
        else {
            plan.refusal
                .get_or_insert_with(|| format!("Clip {id}'s source can no longer be read."));
            continue;
        };
        let shift = clock.slip_delta(delta, document.fps);
        let (from, until) = (clip.source_range.start.0, clip.source_range.end.0);
        let source = TimeCode(from.saturating_add(shift))..TimeCode(until.saturating_add(shift));
        if *id == gesture.held.id {
            let count = if clips.len() > 1 {
                format!(" · {} clips", clips.len())
            } else {
                String::new()
            };
            plan.readout = Some(Readout {
                text: format!("Slip {}{count}", signed_frames(shift)),
                frame: gesture.held.start,
                track: gesture.track,
                refusal: None,
            });
        }
        let refusal = if let Some(remap) = &clip.time_remap {
            let room = speed_ramps::slip_room(remap, clock.media_end.map(TimeCode), shift);
            (room < shift.saturating_abs()).then(|| {
                let side = if shift < 0 {
                    "before its in point"
                } else {
                    "after its out point"
                };
                format!("Clip {id} has only {room} frames of source {side}.")
            })
        } else if source.start.0 < 0 {
            Some(format!(
                "Clip {id} has only {from} frames of source before its in point."
            ))
        } else if let Some(end) = clock.media_end.filter(|end| source.end.0 > *end) {
            Some(format!(
                "Clip {id} has only {} frames of source after its out point.",
                end - until
            ))
        } else if clip.content.is_media() && slip_changes_duration(document, clip, &source) {
            Some(format!(
                "At this frame clip {id} would play a frame longer or shorter. Slip one more frame."
            ))
        } else {
            None
        };
        if plan.refusal.is_none() {
            plan.refusal = refusal;
        }
        if shift != 0 {
            plan.operations.push(Operation::SlipClip {
                clip: *id,
                new_source_in: source.start,
            });
        }
    }
    if plan.refusal.is_some() {
        plan.operations.clear();
    }
    plan
}

fn plan_slide(
    document: &Document,
    gesture: &Gesture,
    slides: &[Slide],
    delta: i64,
    view: &DragView,
) -> Plan {
    let Some(held) = slides.iter().find(|slide| slide.clip.id == gesture.held.id) else {
        return Plan::default();
    };
    let (start, end) = (held.clip.start, held.clip.end);
    let clamp = trim_limits(slides.iter().map(|slide| (slide.left, slide.right)));
    let raw = start + clamp(delta);
    let (to, guide) = if view.snapping_disabled {
        (raw, None)
    } else {
        let mut points = fixed_points(document, view, |id, edge| {
            slides.iter().any(|slide| {
                slide.clip.id == id
                    || match edge {
                        TrimEdge::Left => slide.right.id == id,
                        TrimEdge::Right => slide.left.id == id,
                    }
            })
        });
        points.extend([start, end]);
        snap_move(raw, end - start, &points, view.pixels_per_frame)
    };
    let delta = clamp(to - start);
    let (to, until) = (start + delta, end + delta);
    let refusal = slides
        .iter()
        .find_map(|slide| insufficient_media(document, slide.left.id, slide.right.id, delta));
    let operations = if delta == 0 || refusal.is_some() {
        Vec::new()
    } else {
        slides
            .iter()
            .map(|slide| Operation::SlideClip {
                clip: slide.clip.id,
                to: TimeCode(slide.clip.start + delta),
            })
            .collect()
    };
    let scope = if slides.len() > 1 {
        format!(" · {} tracks", slides.len())
    } else {
        String::new()
    };
    Plan {
        operations,
        guide: guide.filter(|guide| *guide == to || *guide == until),
        ghost: Some(Ghost {
            track: held.track,
            start: to,
            duration: end - start,
        }),
        refusal,
        readout: Some(Readout {
            text: format!(
                "Slide {} · {}–{}{scope}",
                signed_frames(delta),
                format_timecode(TimeCode(to), document.fps),
                format_timecode(TimeCode(until), document.fps)
            ),
            frame: to,
            track: held.track,
            refusal: None,
        }),
    }
}

fn fixed_points(
    document: &Document,
    view: &DragView,
    moves: impl Fn(ClipId, TrimEdge) -> bool,
) -> Vec<i64> {
    let mut points = vec![view.playhead];
    points.extend(
        document
            .markers
            .iter()
            .filter(|marker| !is_internal_marker(marker))
            .map(|marker| marker.position.0),
    );
    for bounds in collect_clip_bounds(document) {
        if !moves(bounds.id, TrimEdge::Left) {
            points.push(bounds.start);
        }
        if !moves(bounds.id, TrimEdge::Right) {
            points.push(bounds.end);
        }
    }
    points
}

struct SourceClock {
    playback: Rational,
    native: Rational,
    media_end: Option<i64>,
}
impl SourceClock {
    fn slip_delta(&self, pointer_delta: i64, project_fps: Rational) -> i64 {
        project_delta_to_source(pointer_delta.saturating_neg(), project_fps, self.playback)
    }
}
fn source_clock(document: &Document, clip: &Clip) -> Option<SourceClock> {
    let (native, end) = match &clip.content {
        ClipContent::Media => {
            let asset = document.asset(clip.asset)?;
            (asset.fps, Some(asset.duration.0))
        }
        ClipContent::Composite(shot) => (document.composite_fps(*shot)?, None),
        _ => return None,
    };
    Some(SourceClock {
        // A clip that changes speed slips by its source's own frames.
        playback: constant_rate(native, clip).unwrap_or(native),
        native,
        media_end: end,
    })
}

fn insufficient_media(
    document: &Document,
    left: ClipId,
    right: ClipId,
    delta: i64,
) -> Option<String> {
    let (id, edge) = match delta.signum() {
        1 => (left, TrimEdge::Right),
        -1 => (right, TrimEdge::Left),
        _ => return None,
    };
    let clip = document.clip(id)?;
    let clock = source_clock(document, clip)?;
    let wanted = delta.saturating_abs();
    if clip.time_remap.is_some() {
        let room = speed_ramps::spare(document, clip, edge, wanted);
        return (room < wanted).then(|| missing_media(id, edge, room));
    }
    let unused = match edge {
        TrimEdge::Right => clip.source_range.end..TimeCode(clock.media_end?),
        TrimEdge::Left => TimeCode::ZERO..clip.source_range.start,
    };
    let room = if unused.end > unused.start {
        map_source_range_to_project(unused, clock.playback, document.fps)
            .ok()?
            .0
    } else {
        0
    };
    (room < wanted).then(|| missing_media(id, edge, room))
}

fn missing_media(id: ClipId, edge: TrimEdge, room: i64) -> String {
    let side = match edge {
        TrimEdge::Right => "after its out point",
        TrimEdge::Left => "before its in point",
    };
    if room == 0 {
        format!("Clip {id} has no media {side}.")
    } else {
        format!("Clip {id} has only {room} frames of media {side}.")
    }
}

fn slip_changes_duration(
    document: &Document,
    clip: &Clip,
    source: &std::ops::Range<TimeCode>,
) -> bool {
    let mut slipped = clip.clone();
    slipped.source_range = source.clone();
    document.clip_duration(&slipped).ok() != document.clip_duration(clip).ok()
}

fn signed_frames(count: i64) -> String {
    match count.signum() {
        1 => format!("+{count}f"),
        -1 => format!("−{}f", count.unsigned_abs()),
        _ => "0f".to_owned(),
    }
}
