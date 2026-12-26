//! MO4: the speed line drawn over a clip, and what dragging it does.
//!
//! The line is the clip's speed at each of its frames. A stretch dragged up or
//! down plays faster or slower, a point can be dragged both ways, and one side
//! of a jump pulled away from the other draws a ramp.

use eframe::egui;
use kinewright_core::{
    Analysis, Clip, ClipContent, ClipId, Document, FrameSampling, IncidentSubject, LabelIncident,
    MILLI_FRAMES, MediaAsset, MediaKind, Operation, PointSide, REAL_TIME, SceneStatus,
    SilenceStatus, SpeedLine, SpeedPoint, TimeCode, TimeRemap, TimelineRevision, Track, TrackKind,
};

use super::drag::{self, DragTarget, DragView, Plan, Readout};
use super::{
    TrimEdge, edge_handle_width, linked_members, linked_trims_by, nearest_snap, nominal_fps,
};
use crate::app::KinewrightApp;
use crate::theme::{color, radius, space, type_size};

/// How near the pointer takes hold of the line, in points.
const REACH: f32 = 5.0;
const POINT_RADIUS: f32 = 4.0;
/// A drag shorter than this one way only moves the other way.
const SLACK: f32 = 3.0;
/// The height of a clip's name.
const NAME_STRIP: f32 = 19.0;
/// The narrowest clip a line is offered on.
const MINIMUM_WIDTH: f32 = 24.0;
/// The speed the scale is spread around, and the top of it.
const SCALE_KNEE: f32 = 2_500.0;
const SCALE_TOP: f32 = 100_000.0;

/// Where a speed is drawn on a clip. Low speeds get more room than high ones,
/// and a clip that plays backwards somewhere gets a line for a standstill
/// across its middle.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct Scale {
    /// Where a held frame is drawn.
    zero: f32,
    /// The distance from there to the fastest speed.
    height: f32,
}

impl Scale {
    pub(super) fn new(rect: egui::Rect, line: &SpeedLine) -> Self {
        let band = rect.shrink2(egui::vec2(0.0, POINT_RADIUS + 1.0));
        if line.speed_range().0 < 0 {
            Self {
                zero: band.center().y,
                height: band.height() / 2.0,
            }
        } else {
            Self {
                zero: band.bottom(),
                height: band.height(),
            }
        }
    }

    // Faster than the scale reaches is drawn at its end.
    #[allow(clippy::cast_precision_loss)]
    pub(super) fn y(self, speed: i64) -> f32 {
        let size = (speed.unsigned_abs() as f32 / SCALE_KNEE).ln_1p();
        let part = (size / (SCALE_TOP / SCALE_KNEE).ln_1p()).min(1.0);
        let up = if speed < 0 { -part } else { part };
        self.zero - up * self.height
    }

    #[allow(clippy::cast_possible_truncation)]
    fn speed(self, y: f32) -> i64 {
        let up = ((self.zero - y) / self.height.max(1.0)).clamp(-1.0, 1.0);
        let size = (up.abs() * (SCALE_TOP / SCALE_KNEE).ln_1p()).exp_m1() * SCALE_KNEE;
        let speed = size.round() as i64;
        if up < 0.0 { -speed } else { speed }
    }

    /// A whole percent near `y`, held to real time and a standstill.
    fn settled(self, y: f32, free: bool) -> i64 {
        let speed = self.speed(y);
        if !free {
            for home in [REAL_TIME, 0, -REAL_TIME] {
                if (self.y(home) - y).abs() <= SLACK {
                    return home;
                }
            }
        }
        // Slower than this would run far past the end of the timeline.
        if speed.abs() < 100 {
            return 0;
        }
        let step = if speed.abs() > 2 * REAL_TIME {
            1_000
        } else {
            100
        };
        (speed + speed.signum() * step / 2) / step * step
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Hold {
    /// The line itself, at one of the clip's frames.
    Line(TimeCode),
    Point(SpeedPoint, PointSide),
}

/// The part of a speed line a drag holds.
#[derive(Clone, PartialEq, Debug)]
pub(super) struct Grip {
    clip: ClipId,
    revision: TimelineRevision,
    hold: Hold,
    scale: Scale,
    /// The height the pointer pressed at.
    pressed: f32,
}

impl Grip {
    pub(super) fn is_stale(&self, current: TimelineRevision) -> bool {
        self.revision != current
    }
}

pub(super) fn percent(speed: i64) -> String {
    // Whole percents, as the inspector's slider sets.
    let rounded = (speed + speed.signum() * 50) / 100;
    if rounded < 0 {
        format!("\u{2212}{}%", rounded.unsigned_abs())
    } else {
        format!("{rounded}%")
    }
}

/// Which part of its source a clip shows across its width.
#[derive(Clone, Copy)]
pub(super) struct Shown<'a> {
    pub(super) source_range: &'a std::ops::Range<TimeCode>,
    remap: Option<&'a TimeRemap>,
}

impl<'a> Shown<'a> {
    pub(super) fn of(clip: &'a Clip) -> Self {
        Self {
            source_range: &clip.source_range,
            remap: clip.time_remap.as_deref(),
        }
    }

    pub(super) const fn is_ramped(self) -> bool {
        self.remap.is_some()
    }

    fn span(self) -> i64 {
        (self.source_range.end.0).saturating_sub(self.source_range.start.0)
    }

    /// The source position `ratio` of the way along the clip.
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        reason = "a place on the screen"
    )]
    pub(super) fn place(self, ratio: f64) -> f64 {
        match self.remap {
            Some(remap) => {
                let at = (remap.duration.0 as f64 * ratio) as i64;
                remap.position(TimeCode(at.min(remap.duration.0 - 1))) as f64 / MILLI_FRAMES as f64
            }
            None => self.source_range.start.0 as f64 + self.span().max(1) as f64 * ratio,
        }
    }

    /// The source frame there.
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        reason = "a place on the screen"
    )]
    pub(super) fn frame(self, ratio: f64) -> TimeCode {
        let std::ops::Range { start, end } = *self.source_range;
        let last = end.0.saturating_sub(1);
        TimeCode(if self.remap.is_some() {
            (self.place(ratio) as i64).min(last).max(start.0)
        } else {
            let offset = (self.span() as f64 * ratio).round() as i64;
            start.0.saturating_add(offset).min(last)
        })
    }
}

/// The silences and scene changes of a ramped clip, a column at a time: one
/// moment of the source can be on screen twice, or the other way round.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(super) fn paint_derived_markers(
    painter: &egui::Painter,
    visible: egui::Rect,
    media: &dyn Analysis,
    asset: &MediaAsset,
    shown: Shown<'_>,
    rect: egui::Rect,
) {
    let ratio = |x: f32| f64::from(((x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0));
    let columns = (0..visible.width().ceil().max(1.0) as u16)
        .map(|column| visible.left() + f32::from(column))
        .map(|x| (x, shown.frame(ratio(x)), shown.frame(ratio(x + 1.0))));
    let silences = match media.silence_status(asset) {
        SilenceStatus::Ready(silences) => Some(silences),
        _ => None,
    };
    let scenes = match media.scene_status(asset) {
        SceneStatus::Ready(scenes) => Some(scenes),
        _ => None,
    };
    for (x, from, to) in columns {
        let quiet = silences.as_ref().is_some_and(|silences| {
            let after = (silences.spans).partition_point(|span| span.source_start <= from);
            (after.checked_sub(1).map(|index| &silences.spans[index])).is_some_and(|span| {
                from < span.source_end && span.source_end.0 - span.source_start.0 >= 6
            })
        });
        if quiet {
            painter.rect_filled(
                egui::Rect::from_min_max(
                    egui::pos2(x, rect.bottom() - 3.0),
                    egui::pos2((x + 1.0).min(visible.right()), rect.bottom() - 1.0),
                ),
                radius::NONE,
                color::TEXT_MUTED,
            );
        }
        let cut = scenes.as_ref().is_some_and(|scenes| {
            let passed = from.min(to).0 + 1..=from.max(to).0;
            let first =
                (scenes.changes).partition_point(|change| change.source_frame.0 < *passed.start());
            scenes.changes[first..]
                .iter()
                .take_while(|change| passed.contains(&change.source_frame.0))
                .any(|change| change.confidence_basis_points >= 1_000)
        });
        if cut {
            painter.line_segment(
                [
                    egui::pos2(x, rect.top() + 19.0),
                    egui::pos2(x, rect.bottom() - 3.0),
                ],
                egui::Stroke::new(1.0, color::TEXT_SECONDARY),
            );
        }
    }
}

/// The slowest and the fastest a clip plays, for its badge.
pub(super) fn span(line: &SpeedLine) -> String {
    let (low, high) = line.speed_range();
    if percent(low) == percent(high) {
        percent(low)
    } else {
        format!("{} to {}", percent(low), percent(high))
    }
}

fn members(document: &Document, clip: ClipId) -> Vec<ClipId> {
    linked_members(document, clip)
        .into_iter()
        .map(|(_, clip)| clip.id)
        .collect()
}

fn has_speed(clip: &Clip) -> bool {
    matches!(clip.content, ClipContent::Media | ClipContent::Composite(_))
}

/// The edits that make a clip play `line`.
fn operations(
    document: &Document,
    clip: ClipId,
    line: &SpeedLine,
) -> Result<Vec<Operation>, String> {
    line.operations(document, clip, &members(document, clip))
        .map_err(|error| error.to_string())
}

/// The edits a held part of the line makes where the pointer is now.
pub(super) fn plan(document: &Document, grip: &Grip, delta: i64, view: &DragView) -> Option<Plan> {
    let clip = document.clip(grip.clip)?;
    let track = document
        .tracks
        .iter()
        .find(|track| track.clips.iter().any(|other| other.id == clip.id))?
        .id;
    let mut line = SpeedLine::of(document, clip).ok()?;
    let moved = view.pointer_y - grip.pressed;
    let speed = |home: i64| {
        if moved.abs() <= SLACK {
            home
        } else {
            grip.scale
                .settled(grip.scale.y(home) + moved, view.snapping_disabled)
        }
    };
    let (changed, speed) = match grip.hold {
        Hold::Line(at) => {
            let home = line.speed_at(at);
            let speed = speed(home);
            (speed != home && line.set_speed(at, speed), speed)
        }
        Hold::Point(point, side) => {
            let home = if side == PointSide::Before {
                point.before
            } else {
                point.after
            };
            let speed = speed(home);
            let frames = point_frames(clip, point, delta, view);
            let changed =
                (frames != 0 || speed != home) && line.move_point(point.index, side, frames, speed);
            (changed, speed)
        }
    };
    let readout = Some(Readout {
        text: percent(speed),
        refusal: None,
        frame: rounded(view.pointer_frame),
        track,
    });
    let (operations, refusal) = if changed {
        match operations(document, clip.id, &line) {
            Ok(operations) => (operations, None),
            Err(error) => (Vec::new(), Some(error)),
        }
    } else {
        (Vec::new(), None)
    };
    Some(Plan {
        operations,
        refusal,
        readout,
        ..Plan::default()
    })
}

/// How far a held point goes, stopping at the playhead when it is near.
#[allow(
    clippy::cast_precision_loss,
    reason = "a drag is a few thousand frames"
)]
fn point_frames(clip: &Clip, point: SpeedPoint, delta: i64, view: &DragView) -> i64 {
    if (delta as f32 * view.pixels_per_frame).abs() <= SLACK {
        return 0;
    }
    if view.snapping_disabled {
        return delta;
    }
    let home = clip.timeline_start.0 + point.at.0;
    let (to, _) = nearest_snap(home + delta, &[view.playhead, home], view.pixels_per_frame);
    to - home
}

#[allow(clippy::cast_possible_truncation, reason = "a frame on the screen")]
fn rounded(frame: f64) -> i64 {
    frame.round() as i64
}

/// What the timeline knows where a clip is drawn.
pub(super) struct Lane<'a> {
    pub(super) document: &'a Document,
    pub(super) revision: TimelineRevision,
    pub(super) rect: egui::Rect,
    pub(super) pixels_per_frame: f32,
    /// Whether something is being dragged already.
    pub(super) busy: bool,
}

impl Lane<'_> {
    #[allow(clippy::cast_precision_loss, reason = "a frame on the screen")]
    fn x(&self, at: i64) -> f32 {
        self.rect.left() + at as f32 * self.pixels_per_frame
    }

    fn frame(&self, x: f32) -> i64 {
        rounded(f64::from(
            (x - self.rect.left()) / self.pixels_per_frame.max(f32::EPSILON),
        ))
    }
}

/// Draw a clip's speed line and take hold of it. Returns the edits of a click.
pub(super) fn show(
    ui: &egui::Ui,
    painter: &egui::Painter,
    row: &Lane<'_>,
    clip: &Clip,
    selected: bool,
    frame_at: impl Fn(f32) -> f64,
) -> Option<Result<Vec<Operation>, String>> {
    if !has_speed(clip) || row.rect.width() < MINIMUM_WIDTH {
        return None;
    }
    let mut line = SpeedLine::of(row.document, clip).ok()?;
    let scale = Scale::new(row.rect, &line);
    paint(painter, row, &line, scale, selected);
    if row.busy {
        return None;
    }
    let points = dots(row, &line, scale);
    for (dot, point, side) in &points {
        let area = egui::Rect::from_center_size(*dot, egui::Vec2::splat(REACH * 2.0));
        let id = (
            "speed-point",
            clip.id.0,
            point.index,
            *side == PointSide::After,
        );
        let handle = ui
            .interact(
                area,
                ui.make_persistent_id(id),
                egui::Sense::click_and_drag(),
            )
            .on_hover_cursor(egui::CursorIcon::Move);
        crate::mixer_ui::record_keyed_rect("speed_point", point.index as u64, area);
        if handle.secondary_clicked() {
            return line
                .remove_point(point.index)
                .then(|| operations(row.document, clip.id, &line));
        }
        if handle.drag_started_by(egui::PointerButton::Primary) {
            take_hold(ui, row, clip, scale, Hold::Point(*point, *side), &frame_at);
            return None;
        }
    }
    // A press can leave the line before egui calls it a drag.
    let cursor = ui.input(|input| {
        if input.pointer.primary_down() {
            input.pointer.press_origin()
        } else {
            input.pointer.interact_pos()
        }
    })?;
    // The clip's edges are for trimming it.
    let middle = (row.rect).shrink2(egui::vec2(edge_handle_width(row.rect.width()), 0.0));
    if !middle.contains(cursor) || !ui.clip_rect().contains(cursor) {
        return None;
    }
    let at = TimeCode(row.frame(cursor.x).clamp(0, line.duration().0 - 1));
    if (scale.y(line.speed_at(at)) - cursor.y).abs() > REACH
        || points.iter().any(|(dot, ..)| dot.distance(cursor) <= REACH)
    {
        return None;
    }
    let area = egui::Rect::from_center_size(cursor, egui::Vec2::splat(REACH * 2.0));
    let band = ui
        .interact(
            area.intersect(row.rect),
            ui.make_persistent_id(("speed-line", clip.id.0)),
            egui::Sense::click_and_drag(),
        )
        .on_hover_cursor(egui::CursorIcon::ResizeVertical);
    if band.drag_started_by(egui::PointerButton::Primary) {
        take_hold(ui, row, clip, scale, Hold::Line(at), &frame_at);
        return None;
    }
    if band.clicked() {
        line.add_point(at)?;
        return Some(operations(row.document, clip.id, &line));
    }
    None
}

fn take_hold(
    ui: &egui::Ui,
    row: &Lane<'_>,
    clip: &Clip,
    scale: Scale,
    hold: Hold,
    frame_at: &impl Fn(f32) -> f64,
) {
    let pressed = ui.input(|input| input.pointer.press_origin());
    let grip = Grip {
        clip: clip.id,
        revision: row.revision,
        hold,
        scale,
        pressed: pressed.map_or(row.rect.center().y, |origin| origin.y),
    };
    drag::start(
        ui,
        DragTarget::Speed(grip),
        std::collections::BTreeSet::new(),
        frame_at,
    );
}

/// The dots on screen: one for a point, two where the speed jumps.
fn dots(
    row: &Lane<'_>,
    line: &SpeedLine,
    scale: Scale,
) -> Vec<(egui::Pos2, SpeedPoint, PointSide)> {
    let mut dots = Vec::new();
    for point in line.points() {
        let at = |speed| egui::pos2(row.x(point.at.0), scale.y(speed));
        if point.before == point.after || point.at == TimeCode::ZERO {
            dots.push((at(point.after), point, PointSide::Both));
        } else {
            dots.push((at(point.before), point, PointSide::Before));
            dots.push((at(point.after), point, PointSide::After));
        }
    }
    dots
}

fn paint(painter: &egui::Painter, row: &Lane<'_>, line: &SpeedLine, scale: Scale, selected: bool) {
    let view = painter.clip_rect().intersect(row.rect);
    if !view.is_positive() {
        return;
    }
    let painter = painter.with_clip_rect(view);
    let ink = if selected {
        color::TEXT_PRIMARY
    } else {
        color::TEXT_SECONDARY
    };
    let mut labels = Vec::new();
    let mut path: Vec<egui::Pos2> = Vec::new();
    for part in parts(line) {
        let (left, right) = (row.x(part.from), row.x(part.to));
        if right < view.left() || left > view.right() {
            continue;
        }
        path.push(egui::pos2(left, scale.y(part.opens)));
        if !part.level {
            // A straight change of speed is a curve on this scale, and an
            // eased one has a shape of its own.
            let step = ((right - left) / 8.0).clamp(1.0, 4.0);
            let mut x = left.max(view.left()) + step;
            while x < right.min(view.right()) {
                let at = row.frame(x).clamp(part.from, part.to - 1);
                path.push(egui::pos2(x, scale.y(line.speed_at(TimeCode(at)))));
                x += step;
            }
        }
        path.push(egui::pos2(right, scale.y(part.closes)));
        let shown = (left.max(view.left()), right.min(view.right()));
        if part.level && shown.1 - shown.0 > 40.0 {
            labels.push((shown, part.opens));
        }
    }
    painter.line(path, egui::Stroke::new(1.5, ink));
    for (shown, speed) in labels {
        label(&painter, row, scale, shown, speed);
    }
    for (dot, ..) in dots(row, line, scale) {
        painter.circle(
            dot,
            POINT_RADIUS,
            color::SURFACE_RAISED,
            egui::Stroke::new(1.5, ink),
        );
    }
}

/// The line between two points, or a point and an end of the clip.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct Part {
    from: i64,
    to: i64,
    opens: i64,
    closes: i64,
    /// Whether it is one speed all the way.
    pub(super) level: bool,
}

pub(super) fn parts(line: &SpeedLine) -> Vec<Part> {
    let last = line.duration().0;
    let mut ends = vec![(0, 0)];
    ends.extend(line.points().map(|point| (point.at.0, point.before)));
    ends.push((last, line.speed_at(TimeCode(last - 1))));
    (ends.windows(2))
        .filter(|pair| pair[0].0 < pair[1].0)
        .map(|pair| {
            let (from, to) = (pair[0].0, pair[1].0);
            let level = line.is_level_at(TimeCode(from));
            let opens = line.speed_at(TimeCode(from));
            Part {
                from,
                to,
                opens,
                closes: if level { opens } else { pair[1].1 },
                level,
            }
        })
        .collect()
}

/// Where the speed of a level stretch is written: just above its line, or
/// below both the line and the clip's name where they are too near.
pub(super) fn label_top(rect: egui::Rect, y: f32, height: f32) -> f32 {
    let free = rect.top() + NAME_STRIP;
    let above = y - height - space::HALF;
    if above >= free {
        above
    } else {
        ((y + space::HALF).max(free)).min(rect.bottom() - height)
    }
}

fn label(
    painter: &egui::Painter,
    row: &Lane<'_>,
    scale: Scale,
    (left, right): (f32, f32),
    speed: i64,
) {
    let text = painter.layout_no_wrap(
        percent(speed),
        egui::FontId::new(type_size::MICRO, egui::FontFamily::Monospace),
        color::TEXT_PRIMARY,
    );
    let top = label_top(row.rect, scale.y(speed), text.size().y);
    let min = egui::pos2(left + POINT_RADIUS + space::ONE, top);
    let area = egui::Rect::from_min_size(min, text.size());
    if area.right() > right {
        return;
    }
    let back = area.expand2(egui::vec2(2.0, 0.0));
    painter.rect_filled(back, radius::SM, color::SURFACE_RAISED.gamma_multiply(0.8));
    painter.galley(min, text, color::TEXT_PRIMARY);
}

/// Whether two ramped clips that play at the same time show the same moment of
/// one source.
pub(super) fn in_step(document: &Document, a: &Clip, b: &Clip) -> bool {
    let at = a.timeline_start.max(b.timeline_start);
    let shown = |clip: &Clip| {
        let line = SpeedLine::of(document, clip).ok()?;
        Some(line.frame_at(TimeCode(at.0 - clip.timeline_start.0)))
    };
    a.asset == b.asset
        && a.content == b.content
        && matches!((shown(a), shown(b)), (Some(x), Some(y)) if x.0.abs_diff(y.0) <= 1)
}

/// How far the source under a ramped clip can be slipped, up to `by` frames.
pub(super) fn slip_room(remap: &TimeRemap, end: Option<TimeCode>, by: i64) -> i64 {
    let plays = |frames: i64| {
        let moved = frames.saturating_mul(by.signum() * MILLI_FRAMES);
        let mut slipped = remap.clone();
        for key in &mut slipped.curve.keyframes {
            key.value = key.value.saturating_add(moved);
        }
        slipped.source_range(end).is_ok()
    };
    let (mut room, mut most) = (0, by.saturating_abs());
    while room < most {
        let middle = most - (most - room) / 2;
        if plays(middle) {
            room = middle;
        } else {
            most = middle - 1;
        }
    }
    room
}

/// How many frames an edge of a ramped clip can be pulled out, up to `most`.
pub(super) fn spare(document: &Document, clip: &Clip, edge: TrimEdge, most: i64) -> i64 {
    let end = match clip.content {
        ClipContent::Media => document.asset(clip.asset).map(|asset| asset.duration),
        _ => None,
    };
    clip.time_remap.as_ref().map_or(0, |remap| {
        remap.spare(end, matches!(edge, TrimEdge::Left), most)
    })
}

/// Move one edge of a ramped clip by `delta` frames, as far as its source goes.
pub(super) fn trim(
    document: &Document,
    clip: &Clip,
    delta: i64,
    edge: TrimEdge,
) -> Option<Operation> {
    let duration = clip.time_remap.as_ref()?.duration.0;
    let spare = |frames: i64| spare(document, clip, edge, frames.max(0));
    let (start, end) = match edge {
        TrimEdge::Left => ((-spare(-delta)).max(delta).min(duration - 1), duration),
        TrimEdge::Right => (0, duration + spare(delta).min(delta).max(1 - duration)),
    };
    ((start, end) != (0, duration)).then_some(Operation::TrimRemappedClip {
        clip: clip.id,
        start: TimeCode(start),
        end: TimeCode(end),
    })
}

/// What the buttons beside a clip's speed do.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SpeedEdit {
    /// Hold the picture at this frame of the clip for a second.
    Freeze(TimeCode),
    Reverse,
    Blend(bool),
}

pub(crate) fn speed_edit(
    document: &Document,
    clip: ClipId,
    edit: SpeedEdit,
) -> Result<Vec<Operation>, String> {
    let found = document
        .clip(clip)
        .ok_or_else(|| format!("Clip {clip} no longer exists"))?;
    let mut line = SpeedLine::of(document, found).map_err(|error| error.to_string())?;
    match edit {
        SpeedEdit::Freeze(at) => {
            if !line.freeze(at, i64::from(nominal_fps(document.fps))) {
                return Err(format!("Clip {clip} is not under the playhead"));
            }
        }
        SpeedEdit::Reverse => line
            .reverse()
            .map_err(|reason| format!("Clip {clip} cannot play backwards: {reason}"))?,
        SpeedEdit::Blend(blend) => line.set_sampling(if blend {
            FrameSampling::Blend
        } else {
            FrameSampling::Nearest
        }),
    }
    operations(document, clip, &line)
}

/// Whether a clip can mix neighbouring frames: a recording's picture.
pub(crate) fn can_blend(document: &Document, clip: &Clip) -> bool {
    clip.content == ClipContent::Media
        && document
            .asset(clip.asset)
            .is_some_and(|asset| asset.kind != MediaKind::Image)
        && document.tracks.iter().any(|track| {
            track.kind == TrackKind::Video && track.clips.iter().any(|other| other.id == clip.id)
        })
}

/// Whether a clip has sound that its speed keeps from playing.
pub(crate) fn is_muted_by_speed(document: &Document, clip: &Clip) -> bool {
    let holds = |track: &&Track| track.clips.iter().any(|other| other.id == clip.id);
    let mut plain = clip.clone();
    plain.speed_percent = 100;
    plain.time_remap = None;
    !clip.plays_in_real_time()
        && (document.tracks.iter().find(holds))
            .is_some_and(|track| document.clip_has_sound(&plain, track.kind, true))
}

/// The slowest and fastest speed of a clip that changes it.
pub(crate) fn speed_span(document: &Document, clip: &Clip) -> Option<String> {
    clip.time_remap.as_ref()?;
    SpeedLine::of(document, clip).ok().map(|line| span(&line))
}

impl KinewrightApp {
    /// Set the in or out point of a ramped clip at the playhead.
    pub(crate) fn trim_ramp_to_playhead(&mut self, clip: &Clip, set_in: bool) {
        let refuse = |app: &mut Self, reason: String| {
            app.note_label(
                LabelIncident::Operations,
                IncidentSubject::Clip(clip.id),
                reason,
            );
        };
        let at = self.program_position().0 - clip.timeline_start.0;
        let duration = clip.time_remap.as_ref().map_or(0, |remap| remap.duration.0);
        let reason = if !(0..=duration).contains(&at) {
            Some("Move the playhead onto the selected clip first")
        } else if set_in && at == duration {
            Some("The in point must be before the clip out point")
        } else if !set_in && at == 0 {
            Some("The out point must be after the clip in point")
        } else {
            None
        };
        if let Some(reason) = reason {
            refuse(self, reason.to_owned());
            return;
        }
        let (delta, edge) = if set_in {
            (at, TrimEdge::Left)
        } else {
            (at - duration, TrimEdge::Right)
        };
        match linked_trims_by(self.focused().view(), clip.id, None, delta, edge) {
            Ok(operations) => self.send_operations(operations),
            Err(error) => refuse(self, error),
        }
    }
}
