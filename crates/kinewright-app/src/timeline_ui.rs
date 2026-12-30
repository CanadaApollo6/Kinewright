mod drag;
pub(crate) mod speed_ramps;

use std::{collections::BTreeSet, sync::Arc};

use eframe::egui;
use kinewright_core::{
    AUDIO_EDIT_RATE, Analysis, AutomationCurve, Clip, ClipContent, ClipId, ClipMove, ClipTimeMap,
    Document, ENVELOPE_DISPLAY_MIN_TENTH_DB, EffectId, FrameRounding, IncidentCode,
    IncidentSubject, Keyframe, KeyframeInterpolation, LabelIncident, MARKER_COLOR_TOKEN_COUNT,
    Marker, MarkerId, MediaAsset, MediaKind, Operation, ParamValue, Rational, SceneStatus,
    SilenceStatus, TRACK_MIX_GAIN_MAX, TRACK_MIX_GAIN_MIN, TimeCode, Title, TrackId, TrackKind,
    Transition, WaveformPeak, envelope_coalesce_key, frame_to_samples, map_frames_with_rounding,
    map_source_range_to_project,
};
use kinewright_media::{RoomToneStore, timeline_source_at};

use drag::DragTarget;
pub(crate) use drag::trim::TimelineTool;

use crate::{
    app::KinewrightApp,
    icons::{self, Icon},
    inspector_ui::{InspectorEdits, is_live_drag},
    mixer_ui::{MixToggle, paint_mix_toggle, track_caption_and_icon, track_mix_toggle_operation},
    selection::{Pick, Selection},
    studio::po0,
    theme::{self, color, radius, size, space, type_size},
    visual_cache::VisualCache,
};

/// Width of the timeline's track-label column.
///
/// AU1 §5.2 grew it from 76 to 96 to seat the mute and solo toggles between
/// the caption column and the sync-lock button.
const TRACK_LABEL_WIDTH: f32 = 96.0;
const EDGE_HANDLE_WIDTH: f32 = 6.0;
/// The thinnest a clip is drawn, so a short clip stays visible when a long
/// project is zoomed to fit.
const MINIMUM_CLIP_WIDTH: f32 = 3.0;
const MAXIMUM_ZOOM: f32 = 20.0;
/// The zoom-out limit of a project that already fits at this scale.
const MINIMUM_ZOOM: f32 = 0.25;
const SNAP_TOLERANCE: f32 = 8.0;
const FILMSTRIP_TILE_WIDTH: f32 = 96.0;
const THUMBNAIL_WIDTH: u32 = 128;
const INTERNAL_MARKER_LABEL_PREFIX: &str = "__kinewright_reframe_subject_v1:";

/// AU4 §5.1 rule 97: the clip width under which no envelope band is painted
/// and no envelope hit-testing runs. The same 24 the clip-width floor uses
/// (`clip_width = (duration * pixels_per_frame).max(24.0)`), so the coarse
/// gesture is never offered where it cannot land.
const ENVELOPE_MINIMUM_CLIP_WIDTH: f32 = 24.0;
/// AU4 §5.1 rule 99: how near the polyline or a key the pointer has to be
/// before the band takes an interact. `curve_editor_widget::HIT_RADIUS`
/// reused, not re-invented.
const ENVELOPE_HIT_RADIUS: f32 = 9.0;
/// AU4 §5.1 rule 102: `curve_editor_widget::POINT_RADIUS`, reused.
const ENVELOPE_POINT_RADIUS: f32 = 3.5;
/// AU4 §5.1 rule 102: `curve_editor_widget::CURVE_STROKE`, reused.
const ENVELOPE_STROKE: f32 = 1.6;
/// AU4 §5.1 rule 95: the top of the band's value axis, in tenth-dB.
///
/// The bottom is [`ENVELOPE_DISPLAY_MIN_TENTH_DB`] (−40 dB); together they are
/// a 520 tenth-dB span with unity at `(120 − 0) / 520` = 23.1 % from the top.
const ENVELOPE_DISPLAY_MAX_TENTH_DB: i32 = TRACK_MIX_GAIN_MAX;
/// AU4 §5.1 rule 95: the span of the band's value axis, in tenth-dB.
const ENVELOPE_DISPLAY_SPAN_TENTH_DB: i32 =
    ENVELOPE_DISPLAY_MAX_TENTH_DB - ENVELOPE_DISPLAY_MIN_TENTH_DB;

/// Tracker provenance markers are document sidecars, not editorial markers.
/// Keep them out of the timeline's visible, selectable, and snapping surfaces.
pub(crate) fn is_internal_marker(marker: &Marker) -> bool {
    marker.label.starts_with(INTERNAL_MARKER_LABEL_PREFIX)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ClipBounds {
    id: ClipId,
    start: i64,
    end: i64,
}

#[derive(Clone, Copy)]
enum TrimEdge {
    Left,
    Right,
}

/// The envelope key one pointer is dragging, remembered across frames.
///
/// Frame-local like `CurveEditorMemory`: it lives in `ui.data` temp storage
/// and is never serialised, because it is a pointer state and not a document
/// or session fact.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct EnvelopeDrag {
    clip: ClipId,
    index: usize,
}

/// MO1 R24: the in-flight opacity-band drag — the `EnvelopeDrag` shape.
/// Frame-local temp storage, never serialised.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct OpacityDrag {
    clip: ClipId,
    index: usize,
}

/// Where the in-flight opacity drag is remembered between frames.
const OPACITY_DRAG_MEMORY_ID: &str = "timeline-opacity-drag";

/// N5 K4: where a lane diamond click remembers its `(clip, frame)` so the
/// inspector's keyframe list can scroll to and highlight that row.
pub(crate) const KEYFRAME_FOCUS_MEMORY_ID: &str = "timeline-keyframe-focus";

/// AU4 §5.1 rule 95a: the envelope's paint, hit and interact rect.
fn envelope_band_rect(clip_rect: egui::Rect, kind: MediaKind) -> Option<egui::Rect> {
    match kind {
        MediaKind::Audio => Some(inset_audio_band(audio_body(clip_rect))),
        MediaKind::AudioVideo => Some(inset_audio_band(sound_over_picture(clip_rect))),
        _ => None,
    }
}

/// What a media clip has a sound band for: nothing when it is there for the
/// picture alone.
fn band_kind(track: TrackKind, clip: &Clip, asset: &MediaAsset) -> MediaKind {
    if clip.picture_only {
        MediaKind::Video
    } else if track == TrackKind::Audio && asset.kind == MediaKind::AudioVideo {
        MediaKind::Audio
    } else {
        asset.kind
    }
}

fn audio_body(mut rect: egui::Rect) -> egui::Rect {
    rect.min.y += MEDIA_LABEL_HEIGHT;
    rect
}

fn sound_over_picture(mut rect: egui::Rect) -> egui::Rect {
    rect.min.y = rect.bottom() - rect.height() * 0.42;
    rect
}

fn inset_audio_band(band: egui::Rect) -> egui::Rect {
    band.shrink2(egui::vec2(space::HALF, space::ONE))
}

/// AU4 §5.1 rule 98: the rect the envelope's `ui.interact` takes.
///
/// Rule 95a's band, intersected with `body_rect` horizontally. egui 0.35.0
/// resolves overlapping interactive rects by *last registered wins*
/// (`hit_test.rs:429-433`, the cargo-registry copy Cargo.lock:1116-1118 pins:
/// the comment sits at :429 and the code at :430, "In case of a tie, take the
/// last one = the one on top"), so this interact has to be allocated **after**
/// `body`, `left` and `right` or it loses every tie — and without the x
/// restriction it would steal both `EDGE_HANDLE_WIDTH` trim handles, which
/// live outside `body_rect`. Do not "fix" the order.
fn envelope_interact_rect(band: egui::Rect, body_rect: egui::Rect) -> egui::Rect {
    egui::Rect::from_min_max(
        egui::pos2(band.left().max(body_rect.left()), band.top()),
        egui::pos2(band.right().min(body_rect.right()), band.bottom()),
    )
}

/// Half away from zero, the house rounding for a pointer coordinate.
fn envelope_round_half_away_from_zero(value: f64) -> f64 {
    if value < 0.0 {
        -(-value + 0.5).floor()
    } else {
        (value + 0.5).floor()
    }
}

/// AU4 §5.1 rule 96: pointer x to a clip-local frame, through the same rect
/// ratio the waveform uses. Pure; no window, no session state.
///
/// Not through `pixels_per_frame`: `clip_width` has a 24 px floor, so at any
/// zoom where `duration × pixels_per_frame < 24` the painted rect is wider
/// than the clip's true span and adjacent clips overlap in x. `paint_waveform`
/// survives that by mapping columns through a clip-local ratio of
/// `rect.width()`; the envelope does the same.
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn envelope_x_to_local_frame(rect: egui::Rect, duration: TimeCode, x: f32) -> TimeCode {
    let ratio = f64::from(x - rect.left()) / f64::from(rect.width().max(1.0));
    let frame = envelope_round_half_away_from_zero(ratio * duration.0 as f64) as i64;
    TimeCode(frame.clamp(0, duration.0.saturating_sub(1).max(0)))
}

/// AU4 §5.1 rule 96: a clip-local frame back to x, through the same ratio.
#[allow(clippy::cast_precision_loss)]
fn envelope_local_frame_to_x(rect: egui::Rect, duration: TimeCode, at: TimeCode) -> f32 {
    let span = duration.0.max(1) as f32;
    rect.left() + rect.width() * (at.0 as f32 / span)
}

/// AU4 §5.1 rule 95: a tenth-dB value to y, linear over −400 … +120.
///
/// A value outside the range clamps to the edge rather than being hidden.
#[allow(clippy::cast_precision_loss)]
fn envelope_value_to_y(rect: egui::Rect, value: i32) -> f32 {
    let clamped = value.clamp(ENVELOPE_DISPLAY_MIN_TENTH_DB, ENVELOPE_DISPLAY_MAX_TENTH_DB);
    let fraction =
        (ENVELOPE_DISPLAY_MAX_TENTH_DB - clamped) as f32 / ENVELOPE_DISPLAY_SPAN_TENTH_DB as f32;
    rect.top() + rect.height() * fraction
}

/// AU4 §5.1 rule 95: y back to a tenth-dB value, linear over −400 … +120.
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn envelope_y_to_value(rect: egui::Rect, y: f32) -> i32 {
    let fraction = (f64::from(y - rect.top()) / f64::from(rect.height().max(1.0))).clamp(0.0, 1.0);
    let value = f64::from(ENVELOPE_DISPLAY_MAX_TENTH_DB)
        - fraction * f64::from(ENVELOPE_DISPLAY_SPAN_TENTH_DB);
    (envelope_round_half_away_from_zero(value) as i32)
        .clamp(ENVELOPE_DISPLAY_MIN_TENTH_DB, ENVELOPE_DISPLAY_MAX_TENTH_DB)
}

/// AU4 §5.1 rules 95 and 101: the value one band grab writes.
///
/// Rule 95 fixes the *display* axis at −400 … +120 while rule 101 clamps a
/// dragged key to −600 … +120, so a key the inspector parked at −500 paints on
/// the band's floor and [`envelope_y_to_value`] would read −400 back out of
/// it — a purely horizontal drag would silently raise the key by 10 dB. A key
/// already below the display floor therefore keeps its stored value for as
/// long as the pointer stays on the floor; the first frame the pointer leaves
/// the floor, the drag means it.
fn envelope_grab_value(band: egui::Rect, pointer_y: f32, stored: i64) -> i32 {
    let pointed = envelope_y_to_value(band, pointer_y);
    if stored < i64::from(ENVELOPE_DISPLAY_MIN_TENTH_DB) && pointed == ENVELOPE_DISPLAY_MIN_TENTH_DB
    {
        let held = stored.clamp(i64::from(TRACK_MIX_GAIN_MIN), i64::from(TRACK_MIX_GAIN_MAX));
        return i32::try_from(held).unwrap_or(ENVELOPE_DISPLAY_MIN_TENTH_DB);
    }
    pointed
}

/// Every key of one clip envelope as a pixel position inside the band.
///
/// Index `i` is keyframe `i`, which is what makes [`envelope_hit`]'s return
/// addressable by the gesture rules.
#[allow(clippy::cast_possible_truncation)]
fn envelope_points(rect: egui::Rect, duration: TimeCode, keys: &[Keyframe]) -> Vec<egui::Pos2> {
    keys.iter()
        .map(|key| {
            egui::pos2(
                envelope_local_frame_to_x(rect, duration, key.at),
                envelope_value_to_y(rect, key.value as i32),
            )
        })
        .collect()
}

/// N5 K4: the opacity band's drawn polyline, clipped to the clip bounds.
/// `points` and `keys` stay parallel (the hit contract); interior keys draw
/// at their mapped points, and the edge segments start/end at the evaluated
/// value at frames 0 and `duration - 1` — never at an outside key's value.
/// Pure.
fn opacity_polyline(
    band: egui::Rect,
    points: &[egui::Pos2],
    keys: &[Keyframe],
    duration: TimeCode,
) -> Vec<egui::Pos2> {
    if points.is_empty() {
        return Vec::new();
    }
    let end = duration.0.saturating_sub(1).max(0);
    let edge = |frame: i64| {
        opacity_value_to_y(
            band,
            kinewright_core::value_at_keys(keys, frame).unwrap_or(0),
        )
    };
    let kept: Vec<(&Keyframe, &egui::Pos2)> = keys
        .iter()
        .zip(points)
        .filter(|(key, _)| key.at.0 >= 0 && key.at.0 < duration.0)
        .collect();
    let mut drawn = vec![egui::pos2(band.left(), edge(0))];
    // N5.1 L6: the segment entering the first inside key is governed by its
    // predecessor — a Hold before the clip draws the edge flat, then steps.
    let mut previous_hold = kept.first().is_some_and(|(first, _)| {
        keys.iter()
            .rfind(|key| key.at.0 < first.at.0)
            .is_some_and(|key| key.interpolation == KeyframeInterpolation::Hold)
    });
    for (key, point) in &kept {
        if previous_hold {
            drawn.push(egui::pos2(
                point.x,
                drawn.last().map_or(point.y, |last| last.y),
            ));
        }
        drawn.push(**point);
        previous_hold = key.interpolation == KeyframeInterpolation::Hold;
    }
    drawn.push(egui::pos2(band.right(), edge(end)));
    drawn
}

/// N5 K4: the dots the band paints — interior keys only.
fn opacity_dots(band: egui::Rect, points: &[egui::Pos2]) -> Vec<egui::Pos2> {
    points
        .iter()
        .copied()
        .filter(|point| point.x >= band.left() && point.x <= band.right())
        .collect()
}

/// The drawn line through those keys, with a `Hold` segment drawn as a step.
///
/// A `Hold` segment is flat until the next key's first sample (AU4 §3.1 rule
/// 3), so drawing it as a ramp would make the band lie about what is heard.
/// The line runs the whole width of the band because `value_at` clamps outside
/// the keyed interval: a one-key curve really is a constant over the clip, and
/// drawing it as a single dot would hide the thing there is to grab.
fn envelope_polyline(
    rect: egui::Rect,
    points: &[egui::Pos2],
    keys: &[Keyframe],
) -> Vec<egui::Pos2> {
    let Some(first) = points.first() else {
        return Vec::new();
    };
    let mut line = Vec::with_capacity(points.len() * 2 + 2);
    line.push(egui::pos2(rect.left(), first.y));
    for (index, point) in points.iter().enumerate() {
        if index > 0
            && keys.get(index - 1).is_some_and(|key| {
                key.interpolation == kinewright_core::KeyframeInterpolation::Hold
            })
        {
            line.push(egui::pos2(point.x, points[index - 1].y));
        }
        line.push(*point);
    }
    if let Some(last) = points.last() {
        line.push(egui::pos2(rect.right(), last.y));
    }
    line
}

/// AU4 §0 E53: the line a clip with no curve shows — flat, at the clip's
/// parked `audio_gain_tenth_db`.
///
/// Without it rule 101's "a click on the line inserts a key" is unreachable
/// for the *first* key and nothing on an untouched audio clip says it has a
/// band at all. Two points, so [`envelope_near_curve`]'s segment probe answers
/// it exactly as it answers a real curve.
fn envelope_parked_polyline(band: egui::Rect, parked: i32) -> Vec<egui::Pos2> {
    let y = envelope_value_to_y(band, parked);
    vec![egui::pos2(band.left(), y), egui::pos2(band.right(), y)]
}

/// AU4 §5.1 rule 102: the rubber band over one clip's gain envelope.
///
/// Points at [`ENVELOPE_POINT_RADIUS`], the line at [`ENVELOPE_STROKE`], in
/// `ACCENT` when the clip is selected and `TEXT_PRIMARY_64` otherwise — accent
/// stays reserved for selection and direct manipulation (DESIGN.md).
///
/// AU4 §0 E53: a clip with no curve paints one flat line at `parked`, its
/// `audio_gain_tenth_db`, in `TEXT_MUTED` and with no key dots — the band is
/// an offer, not an envelope, until the first click lands a key on it.
#[allow(clippy::cast_possible_truncation)]
fn paint_clip_envelope(
    painter: &egui::Painter,
    band: egui::Rect,
    duration: TimeCode,
    keys: &[Keyframe],
    parked: i32,
    selected: bool,
) {
    if keys.is_empty() {
        painter.add(egui::Shape::line(
            envelope_parked_polyline(band, parked),
            egui::Stroke::new(ENVELOPE_STROKE, color::TEXT_MUTED),
        ));
        return;
    }
    let tint = if selected {
        color::ACCENT
    } else {
        color::TEXT_PRIMARY_64
    };
    let points = envelope_points(band, duration, keys);
    let line = envelope_polyline(band, &points, keys);
    if line.len() >= 2 {
        painter.add(egui::Shape::line(
            line,
            egui::Stroke::new(ENVELOPE_STROKE, tint),
        ));
    }
    for (point, key) in points.iter().zip(keys) {
        painter.circle_filled(*point, ENVELOPE_POINT_RADIUS, tint);
        let value = key.value as i32;
        if !(ENVELOPE_DISPLAY_MIN_TENTH_DB..=ENVELOPE_DISPLAY_MAX_TENTH_DB).contains(&value) {
            painter.line_segment(
                [
                    egui::pos2(point.x - ENVELOPE_POINT_RADIUS, point.y),
                    egui::pos2(point.x + ENVELOPE_POINT_RADIUS, point.y),
                ],
                egui::Stroke::new(2.0, tint),
            );
        }
    }
}

/// AU4 §5.1 rule 99: the key under the pointer, if one is within
/// [`ENVELOPE_HIT_RADIUS`].
///
/// Mirrors `curve_editor_widget::nearest_point` and the matte overlay's
/// `matte_hit_test`: O(n) over the key list, nearest wins, no spatial index.
/// A pointer further than the radius outside the band cannot hit anything, so
/// the rect is the first rejection.
fn envelope_hit(points: &[egui::Pos2], rect: egui::Rect, pointer: egui::Pos2) -> Option<usize> {
    if !rect.expand(ENVELOPE_HIT_RADIUS).contains(pointer) {
        return None;
    }
    points
        .iter()
        .enumerate()
        .map(|(index, point)| (index, point.distance(pointer)))
        .filter(|(_, distance)| *distance <= ENVELOPE_HIT_RADIUS)
        .min_by(|left, right| left.1.total_cmp(&right.1))
        .map(|(index, _)| index)
}

/// MO1 R23: the lane's diamonds — the distinct clip-local frames carrying
/// any effect or title word key, unioned over owners (param curves and `enabled` siblings
/// alike) and sorted. N5 K4: clipped to `0..duration` at both ends —
/// kept-outside keys reappear on trim-out; the clip's own enable curve is
/// not an effect key and stays out. Pure.
fn key_lane_diamonds(clip: &Clip, duration: TimeCode) -> Vec<i64> {
    let mut frames: Vec<i64> = clip
        .effects
        .iter()
        .flat_map(|effect| {
            effect
                .keyframes
                .values()
                .chain(effect.enabled_curve.iter())
                .flat_map(|curve| curve.keyframes.iter().map(|key| key.at.0))
        })
        .chain(title_curves(clip).flat_map(|curve| curve.keyframes.iter().map(|key| key.at.0)))
        .filter(|frame| *frame >= 0 && *frame < duration.0)
        .collect();
    frames.sort_unstable();
    frames.dedup();
    frames
}

/// The keys of a title's words and letter spacing, if the clip has any.
fn title_curves(clip: &Clip) -> impl Iterator<Item = &AutomationCurve> {
    clip.content.title().into_iter().flat_map(|title| {
        let spacing = title.lettering.as_ref();
        let spacing = spacing.and_then(|lettering| lettering.spacing_curve.as_ref());
        title
            .words_revealed_curve
            .as_deref()
            .into_iter()
            .chain(spacing)
    })
}

/// MO1 R23: the lane strip — below the 19 px label strip, clear of the
/// filmstrip's top row. The interact intersects it with the body so the
/// trim handles keep their edges (the envelope's rule 95a).
fn key_lane_strip(clip_rect: egui::Rect) -> egui::Rect {
    egui::Rect::from_min_max(
        egui::pos2(clip_rect.left(), clip_rect.top() + 19.0),
        egui::pos2(clip_rect.right(), clip_rect.top() + 29.0),
    )
}

/// MO1 R23: one diamond centre per frame. Pure.
// Clip-local frames are small and intentionally projected into egui's f32
// coordinate space, the `paint_track_labels` precedent.
#[allow(clippy::cast_precision_loss)]
fn key_lane_points(
    strip: egui::Rect,
    clip_left: f32,
    frames: &[i64],
    pixels_per_frame: f32,
) -> Vec<egui::Pos2> {
    frames
        .iter()
        .map(|frame| {
            egui::pos2(
                clip_left + *frame as f32 * pixels_per_frame,
                strip.center().y,
            )
        })
        .collect()
}

/// MO1 R23: the diamond under the pointer, if one is within the AU4 9 px
/// radius. The `envelope_hit` shape exactly.
fn key_lane_hit(strip: egui::Rect, points: &[egui::Pos2], pointer: egui::Pos2) -> Option<usize> {
    if !strip.expand(ENVELOPE_HIT_RADIUS).contains(pointer) {
        return None;
    }
    points
        .iter()
        .enumerate()
        .map(|(index, point)| (index, point.distance(pointer)))
        .filter(|(_, distance)| *distance <= ENVELOPE_HIT_RADIUS)
        .min_by(|left, right| left.1.total_cmp(&right.1))
        .map(|(index, _)| index)
}

/// MO1 R23: the dim wash for a disabled clip — `None` when enabled. Pure,
/// so the dim state is pinned without a paint harness.
fn disabled_clip_wash(enabled: bool) -> Option<egui::Color32> {
    (!enabled).then_some(color::MEDIA_VEIL_24)
}

/// MO1 R23: paint the lane's diamonds — accent on the selected clip, the
/// envelope's muted tint otherwise.
fn paint_key_lane(
    painter: &egui::Painter,
    points: &[egui::Pos2],
    selected: bool,
    focused: Option<usize>,
) {
    let tint = if selected {
        color::ACCENT
    } else {
        color::TEXT_PRIMARY_64
    };
    for (index, point) in points.iter().enumerate() {
        // N5 K4: the clicked diamond keeps a light ring, so the selected key
        // reads even on a selected (all-accent) clip.
        let stroke = if focused == Some(index) {
            egui::Stroke::new(1.5, color::TEXT_PRIMARY)
        } else {
            egui::Stroke::NONE
        };
        painter.add(egui::Shape::convex_polygon(
            crate::theme::diamond(*point, ENVELOPE_POINT_RADIUS),
            tint,
            stroke,
        ));
    }
}

/// The distance from `pointer` to the segment `start..end`.
fn distance_to_segment(start: egui::Pos2, end: egui::Pos2, pointer: egui::Pos2) -> f32 {
    let span = end - start;
    let length_squared = span.length_sq();
    if length_squared <= f32::EPSILON {
        return start.distance(pointer);
    }
    let t = ((pointer - start).dot(span) / length_squared).clamp(0.0, 1.0);
    (start + span * t).distance(pointer)
}

/// AU4 §5.1 rule 99: whether the pointer is within [`ENVELOPE_HIT_RADIUS`] of
/// the drawn line or one of its keys.
///
/// This is the allocation predicate: body drags and the two 6 px trim handles
/// are untouched everywhere except within 9 px of the line.
fn envelope_near_curve(polyline: &[egui::Pos2], rect: egui::Rect, pointer: egui::Pos2) -> bool {
    if !rect.expand(ENVELOPE_HIT_RADIUS).contains(pointer) {
        return false;
    }
    match polyline {
        [] => false,
        [only] => only.distance(pointer) <= ENVELOPE_HIT_RADIUS,
        _ => polyline
            .windows(2)
            .any(|pair| distance_to_segment(pair[0], pair[1], pointer) <= ENVELOPE_HIT_RADIUS),
    }
}

/// AU4 §5.1 rule 101: insert one key at a snapped clip-local frame, taking the
/// curve's current value there. Pure; returns the whole key list.
///
/// A frame that already carries a key is left alone — the pointer would have
/// grabbed that key rather than the line.
fn envelope_insert_key(curve: &AutomationCurve, at: TimeCode) -> Vec<Keyframe> {
    let mut keys = curve.keyframes.clone();
    let index = keys.partition_point(|key| key.at.0 < at.0);
    if keys.get(index).is_some_and(|key| key.at == at) {
        return keys;
    }
    let value = curve.value_at(at).unwrap_or(0);
    let interpolation = index
        .checked_sub(1)
        .and_then(|previous| keys.get(previous))
        .map_or(kinewright_core::KeyframeInterpolation::Linear, |key| {
            key.interpolation
        });
    keys.insert(
        index,
        Keyframe {
            at,
            value,
            interpolation,
            tangent_in: 0,
            tangent_out: 0,
        },
    );
    keys
}

/// AU4 §5.1 rule 101: move one key, x kept strictly between its neighbours and
/// inside `0..=duration − 1`, y clamped to `-600..=120`. Pure; returns the
/// whole key list.
fn envelope_move_key(
    keys: &[Keyframe],
    index: usize,
    at: TimeCode,
    value: i32,
    duration: TimeCode,
) -> Vec<Keyframe> {
    let last = duration.0.saturating_sub(1).max(0);
    let low = index
        .checked_sub(1)
        .and_then(|previous| keys.get(previous))
        .map_or(0, |key| key.at.0.saturating_add(1));
    let high = keys
        .get(index + 1)
        .map_or(last, |key| key.at.0.saturating_sub(1));
    let mut moved = keys.to_vec();
    let Some(key) = moved.get_mut(index) else {
        return moved;
    };
    let low = low.clamp(0, last);
    let high = high.clamp(0, last);
    key.at = TimeCode(if low > high {
        low
    } else {
        at.0.clamp(low, high)
    });
    key.value = i64::from(value.clamp(TRACK_MIX_GAIN_MIN, TRACK_MIX_GAIN_MAX));
    moved
}

/// AU4 §5.1 rule 101: remove one key. `None` when there is nothing to remove —
/// **the last key cannot be removed**, because clearing the envelope is the
/// inspector's `Clear`, which sends `curve: None`.
fn envelope_remove_key(keys: &[Keyframe], index: usize) -> Option<Vec<Keyframe>> {
    if keys.len() <= 1 || index >= keys.len() {
        return None;
    }
    let mut remaining = keys.to_vec();
    remaining.remove(index);
    Some(remaining)
}

/// The operation one envelope gesture writes.
fn envelope_operation(clip: ClipId, keys: Vec<Keyframe>) -> Operation {
    Operation::SetClipGainEnvelope {
        clip,
        curve: Some(AutomationCurve {
            motion: None,
            keyframes: keys,
        }),
    }
}

/// AU4 §5.1 rules 97 and 100: whether this clip is offered a rubber band at
/// all. Pure; no window.
///
/// The toggle first, because it hides the overlay and with it all
/// hit-testing; then the 24 px floor, so the coarse gesture is never offered
/// where it cannot land.
fn envelope_is_offered(duration: TimeCode, pixels_per_frame: f32, show_envelopes: bool) -> bool {
    #[allow(clippy::cast_precision_loss)]
    let width = duration.0 as f32 * pixels_per_frame;
    show_envelopes && width >= ENVELOPE_MINIMUM_CLIP_WIDTH
}

/// Where the in-flight envelope drag is remembered between frames.
const ENVELOPE_DRAG_MEMORY_ID: &str = "timeline-envelope-drag";

/// AU4 §5.1 rules 96 and 103: pointer x to a snapped clip-local frame.
///
/// The snapped **project** frame comes from the existing `nearest_snap` path,
/// so envelope keys snap to the same guides everything else does and Alt
/// bypasses them through the same frame-level flag; it is then converted to a
/// clip-local frame by subtracting `timeline_start`, never by re-deriving x
/// from `pixels_per_frame`.
#[allow(clippy::too_many_arguments)]
fn envelope_snapped_local_frame(
    band: egui::Rect,
    clip_start: TimeCode,
    duration: TimeCode,
    pointer_x: f32,
    candidates: &[i64],
    pixels_per_frame: f32,
    snapping_disabled: bool,
) -> (TimeCode, Option<i64>) {
    let local = envelope_x_to_local_frame(band, duration, pointer_x);
    let raw = clip_start.0.saturating_add(local.0);
    let (snapped, guide) = if snapping_disabled {
        (raw, None)
    } else {
        nearest_snap(raw, candidates, pixels_per_frame)
    };
    let at = snapped
        .saturating_sub(clip_start.0)
        .clamp(0, duration.0.saturating_sub(1).max(0));
    (TimeCode(at), guide)
}

/// MO1 R24: one pure rect for the opacity band, shared by paint, hit, and
/// interact (AU4 R36) so the three cannot drift apart.
///
/// The audio band's lower region — the bottom 42% — clamped below the key
/// lane and refused under 24 px of clip width, where the coarse gesture
/// cannot land. On A/V clips the two bands share the region with the
/// opacity paint and interact on top (paint order is z-order).
fn opacity_band_rect(clip_rect: egui::Rect) -> Option<egui::Rect> {
    if clip_rect.width() < ENVELOPE_MINIMUM_CLIP_WIDTH {
        return None;
    }
    let top = (clip_rect.bottom() - clip_rect.height() * 0.42).max(clip_rect.top() + 31.0);
    if top >= clip_rect.bottom() {
        return None;
    }
    Some(
        egui::Rect::from_min_max(egui::pos2(clip_rect.left(), top), clip_rect.max)
            .shrink2(egui::vec2(space::HALF, space::ONE)),
    )
}

/// MO1 R24: an opacity percent to y, linear over 0 … 100.
#[allow(clippy::cast_precision_loss)]
fn opacity_value_to_y(rect: egui::Rect, value: i64) -> f32 {
    let clamped = value.clamp(0, 100);
    rect.top() + rect.height() * (100 - clamped) as f32 / 100.0
}

/// MO1 R24: y back to an opacity percent, linear over 0 … 100.
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn opacity_y_to_value(rect: egui::Rect, y: f32) -> i64 {
    let fraction = (f64::from(y - rect.top()) / f64::from(rect.height().max(1.0))).clamp(0.0, 1.0);
    (envelope_round_half_away_from_zero((1.0 - fraction) * 100.0) as i64).clamp(0, 100)
}

/// MO1 R24: the value one band grab writes — the AU4 E58 shape ported to a
/// display axis that equals the value range.
///
/// E58 keeps a below-floor stored value while the pointer stays on the
/// floor; here every value is representable, so the rule collapses to the
/// floor identity: a 0 key keeps 0 while the pointer reads the floor, and a
/// purely horizontal drag at the floor y can never lift it. Pinned so a
/// future display range reopens the question instead of regressing it.
fn opacity_grab_value(band: egui::Rect, pointer_y: f32, stored: i64) -> i64 {
    let pointed = opacity_y_to_value(band, pointer_y);
    if stored == 0 && pointed == 0 {
        return 0;
    }
    pointed
}

/// MO1 R24: every key of one opacity curve as a pixel position inside the
/// band. Index `i` is keyframe `i`, the `envelope_points` contract.
fn opacity_points(rect: egui::Rect, duration: TimeCode, keys: &[Keyframe]) -> Vec<egui::Pos2> {
    keys.iter()
        .map(|key| {
            egui::pos2(
                envelope_local_frame_to_x(rect, duration, key.at),
                opacity_value_to_y(rect, key.value),
            )
        })
        .collect()
}

/// MO1 R24: the parked line a curve-free opacity effect shows — flat, at
/// the parked static. The E53 offer: a click on it inserts the first key.
fn opacity_parked_polyline(band: egui::Rect, parked: i64) -> Vec<egui::Pos2> {
    let y = opacity_value_to_y(band, parked);
    vec![egui::pos2(band.left(), y), egui::pos2(band.right(), y)]
}

/// MO1 R24: move one opacity key, x kept strictly between its neighbours
/// and inside `0..=duration − 1`, y clamped to `0..=100`. Pure; returns the
/// whole key list. The `envelope_move_key` shape with the opacity clamps.
fn opacity_move_key(
    keys: &[Keyframe],
    index: usize,
    at: TimeCode,
    value: i64,
    duration: TimeCode,
) -> Vec<Keyframe> {
    let last = duration.0.saturating_sub(1).max(0);
    let low = index
        .checked_sub(1)
        .and_then(|previous| keys.get(previous))
        .map_or(0, |key| key.at.0.saturating_add(1));
    let high = keys
        .get(index + 1)
        .map_or(last, |key| key.at.0.saturating_sub(1));
    let mut moved = keys.to_vec();
    let Some(key) = moved.get_mut(index) else {
        return moved;
    };
    let low = low.clamp(0, last);
    let high = high.clamp(0, last);
    key.at = TimeCode(if low > high {
        low
    } else {
        at.0.clamp(low, high)
    });
    key.value = value.clamp(0, 100);
    moved
}

/// N5 K6 (M6): the key list one band-drag frame writes — the pointer's grab
/// value at `pointer_y` folded through the neighbour clamps. Pure; the drag
/// body calls this once instead of inlining the grab.
pub(crate) fn opacity_drag_keys(
    keys: &[Keyframe],
    index: usize,
    at: TimeCode,
    band: egui::Rect,
    pointer_y: f32,
    duration: TimeCode,
) -> Vec<Keyframe> {
    let stored = keys.get(index).map_or(0, |key| key.value);
    opacity_move_key(
        keys,
        index,
        at,
        opacity_grab_value(band, pointer_y, stored),
        duration,
    )
}

/// N5 K6 (M6b): the key list one band click inserts — a curved band inserts
/// the evaluated value, a curve-free band its first key at the parked value.
/// Pure; the click body calls this once instead of inlining the match.
pub(crate) fn opacity_insert_keys(
    curve: Option<&AutomationCurve>,
    at: TimeCode,
    parked: i64,
) -> Vec<Keyframe> {
    match curve {
        Some(curve) => envelope_insert_key(curve, at),
        None => vec![Keyframe {
            at,
            value: parked,
            interpolation: KeyframeInterpolation::Linear,
            tangent_in: 0,
            tangent_out: 0,
        }],
    }
}

/// MO1 R24: the operation one band drag or insert writes — the whole curve,
/// the envelope's rule.
pub(crate) fn opacity_operation(
    clip: ClipId,
    effect: EffectId,
    displayed: Option<(&AutomationCurve, TimeCode)>,
    keys: Vec<Keyframe>,
) -> Operation {
    let mut curve = AutomationCurve {
        motion: displayed.and_then(|(curve, _)| curve.motion.clone()),
        keyframes: keys,
    };
    if let Some((previous, duration)) = displayed {
        curve.reanchor_moved_keys(previous, duration);
    }
    Operation::SetEffectKeyframes {
        clip,
        effect,
        name: "percent".to_owned(),
        curve,
    }
}

/// MO1 R24: stable coalesce key for one band drag — the
/// `envelope_coalesce_key` style, so the whole drag lands in a single undo
/// entry and never merges with a slider's.
fn opacity_coalesce_key(clip: ClipId) -> String {
    format!("opacity:{}", clip.0)
}

/// MO1 R24: the band over one clip's opacity curve. The
/// `paint_clip_envelope` shape: parked line when curve-free (muted, no
/// dots — an offer, not a curve), polyline plus dots otherwise, accent on
/// selection.
fn paint_opacity_band(
    painter: &egui::Painter,
    band: egui::Rect,
    duration: TimeCode,
    keys: &[Keyframe],
    parked: i64,
    selected: bool,
) {
    if keys.is_empty() {
        painter.add(egui::Shape::line(
            opacity_parked_polyline(band, parked),
            egui::Stroke::new(ENVELOPE_STROKE, color::TEXT_MUTED),
        ));
        return;
    }
    let tint = if selected {
        color::ACCENT
    } else {
        color::TEXT_PRIMARY_64
    };
    let points = opacity_points(band, duration, keys);
    let line = opacity_polyline(band, &points, keys, duration);
    if line.len() >= 2 {
        painter.add(egui::Shape::line(
            line,
            egui::Stroke::new(ENVELOPE_STROKE, tint),
        ));
    }
    for point in opacity_dots(band, &points) {
        painter.circle_filled(point, ENVELOPE_POINT_RADIUS, tint);
    }
}

/// Where a selection box was started, in timeline frames and in points below
/// the top of the timeline, so it holds still while the view scrolls.
#[derive(Clone, Copy)]
struct SelectBox {
    frame: f64,
    y: f32,
}

const SELECT_BOX_MEMORY_ID: &str = "timeline-select-box";

/// AU4 §5.1 rule 101 (AU4 §0 E49): the timeline's report that the pointer was
/// over one envelope key, read one frame later.
///
/// `keyboard_shortcuts` runs at the top of the frame, before `panel_layout`
/// draws the timeline, so a Delete can only be arbitrated against what the
/// *previous* frame saw. This is the matte overlay's
/// `InspectorEdits::matte_expanded` → `MatteOverlayState::report_expanded`
/// pattern (inspector_ui.rs:759-761): the input policy is the last frame's
/// report, and it costs no deferral because the pointer has not moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct EnvelopeHover {
    pub(crate) clip: ClipId,
    pub(crate) index: usize,
}

/// MO1 R23: the timeline's report that the pointer was over one key-lane
/// diamond, read one frame later — the E49 pattern for effect keys.
///
/// The diamond's clip-local frame, not an index: the union is recomputed
/// every frame, so an index would go stale under any edit. Owner identity
/// is resolved at arbitration time, never stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct KeyLaneHover {
    pub(crate) clip: ClipId,
    pub(crate) frame: TimeCode,
}

/// MO1 R23: what Delete/Backspace does this frame when a lane diamond was
/// hovered. The E49 shape without `RefuseLastKey`: a last-key lane delete
/// performs R16's last-key-to-static in Core instead of refusing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KeyLaneDelete {
    /// No lane diamond was hovered, or the report went stale: Delete
    /// deletes the selected clip, exactly as it did before.
    Clip,
    /// Every effect curve holding the hovered frame loses that key — one
    /// `RemoveEffectKeyframe` per owner, one undo entry.
    RemoveKeys {
        clip: ClipId,
        frame: TimeCode,
        removes: Vec<(EffectId, String)>,
        /// The edits that take the frame's keys out of a title's own curves.
        /// Without keys a curve is cleared, so the whole title shows.
        title_writes: Vec<Operation>,
    },
}

/// MO1 R23: arbitrate one Delete/Backspace between the hovered lane diamond
/// and the selected clip. Pure; no window, no session.
///
/// The lane shows the union over owners, so the delete removes the hovered
/// frame's key from *every* owner curve holding it — the diamond is gone
/// after one Delete, and the inspector's lists stay the per-owner surface.
pub(crate) fn key_lane_delete_action(
    document: &Document,
    hover: Option<KeyLaneHover>,
) -> KeyLaneDelete {
    let Some(hover) = hover else {
        return KeyLaneDelete::Clip;
    };
    let Some(clip) = document.clip(hover.clip) else {
        return KeyLaneDelete::Clip;
    };
    let mut removes = Vec::new();
    for effect in &clip.effects {
        for (name, curve) in &effect.keyframes {
            if curve.keyframes.iter().any(|key| key.at == hover.frame) {
                removes.push((effect.id, name.clone()));
            }
        }
        if effect
            .enabled_curve
            .as_ref()
            .is_some_and(|curve| curve.keyframes.iter().any(|key| key.at == hover.frame))
        {
            removes.push((effect.id, "enabled".to_owned()));
        }
    }
    let title_writes = clip.content.title().map_or_else(Vec::new, |title| {
        crate::title_moves_ui::without_keys_at(clip.id, title, hover.frame)
    });
    if removes.is_empty() && title_writes.is_empty() {
        return KeyLaneDelete::Clip;
    }
    KeyLaneDelete::RemoveKeys {
        clip: hover.clip,
        frame: hover.frame,
        removes,
        title_writes,
    }
}

/// N5.1 L4: the operations one lane Delete writes — one single-key remove
/// per owner curve holding the frame, one undo entry; nothing for a stale
/// report. Pure; the key handler calls this instead of inline construction,
/// and the sender-proof driver calls the same seam.
pub(crate) fn key_lane_delete_operations(action: &KeyLaneDelete) -> Vec<Operation> {
    match action {
        KeyLaneDelete::Clip => Vec::new(),
        KeyLaneDelete::RemoveKeys {
            clip,
            frame,
            removes,
            title_writes,
        } => removes
            .iter()
            .map(|(effect, name)| Operation::RemoveEffectKeyframe {
                clip: *clip,
                effect: *effect,
                name: name.clone(),
                at: *frame,
            })
            .chain(title_writes.iter().cloned())
            .collect(),
    }
}

/// AU4 §5.1 rule 101 (AU4 §0 E49): what Delete/Backspace does this frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum EnvelopeDelete {
    /// No envelope key was hovered: Delete deletes the selected clip, exactly
    /// as it did before. Also the answer to a stale report, whose clip or
    /// curve has since gone.
    Clip,
    /// The hovered key goes and the clip is left alone.
    ///
    /// The remaining key list rather than the built `Operation`, which is
    /// 552 bytes and would make every `Clip` answer carry them.
    RemoveKey { clip: ClipId, keys: Vec<Keyframe> },
    /// The hovered key is the envelope's last one, which rule 101 refuses to
    /// remove: clearing an envelope is the inspector's `Clear`.
    RefuseLastKey,
}

/// AU4 §5.1 rule 101 (AU4 §0 E49): arbitrate one Delete/Backspace between the
/// hovered envelope key and the selected clip. Pure; no window, no session.
pub(crate) fn envelope_delete_action(
    document: &Document,
    hover: Option<EnvelopeHover>,
) -> EnvelopeDelete {
    let Some(hover) = hover else {
        return EnvelopeDelete::Clip;
    };
    let Some(curve) = document
        .clip(hover.clip)
        .and_then(|clip| clip.audio_gain_curve.as_deref())
    else {
        return EnvelopeDelete::Clip;
    };
    envelope_remove_key(&curve.keyframes, hover.index).map_or(
        EnvelopeDelete::RefuseLastKey,
        |keys| EnvelopeDelete::RemoveKey {
            clip: hover.clip,
            keys,
        },
    )
}

/// AU4 §5.1 rule 101: what the app says when Delete lands on an envelope's
/// last key.
pub(crate) const ENVELOPE_LAST_KEY_NOTE: &str =
    "An envelope's last key stays: use Clear in the Inspector to remove the envelope.";

impl KinewrightApp {
    /// AU4 §5.1 rule 101 (AU4 §0 E49): Delete/Backspace over an envelope key.
    ///
    /// Returns `false` when nothing was hovered, which is the caller's cue to
    /// fall through to `delete_selected`. The report is passed in rather than
    /// read from the session because the caller takes it: it is good for one
    /// frame only.
    pub(crate) fn remove_hovered_envelope_key(&mut self, hover: Option<EnvelopeHover>) -> bool {
        let document = Arc::clone(self.focused().view());
        match envelope_delete_action(&document, hover) {
            EnvelopeDelete::Clip => false,
            EnvelopeDelete::RemoveKey { clip, keys } => {
                self.send_operation(envelope_operation(clip, keys));
                true
            }
            EnvelopeDelete::RefuseLastKey => {
                // Appendix B row 116: `RefuseLastKey` carries no clip.
                self.note_label(
                    LabelIncident::Operations,
                    IncidentSubject::Project,
                    ENVELOPE_LAST_KEY_NOTE,
                );
                true
            }
        }
    }

    /// MO1 R23: Delete/Backspace over a key-lane diamond. The E49 shape:
    /// returns `false` when nothing was hovered (or the report went stale),
    /// which is the caller's cue to fall through to `delete_selected`.
    /// Removals go as one batch — one undo entry — and a last-key delete
    /// performs R16's last-key-to-static in Core.
    pub(crate) fn remove_hovered_lane_key(&mut self, hover: Option<KeyLaneHover>) -> bool {
        let document = Arc::clone(self.focused().view());
        let action = key_lane_delete_action(&document, hover);
        if matches!(action, KeyLaneDelete::Clip) {
            return false;
        }
        self.send_operations(key_lane_delete_operations(&action));
        true
    }

    pub(crate) fn add_title_at_playhead(&mut self) {
        let document = Arc::clone(self.focused().view());
        let at = self.focused().position;
        let duration = TimeCode(i64::from(nominal_fps(document.fps)).saturating_mul(3));
        let end = TimeCode(at.0.saturating_add(duration.0));
        let available_track = self
            .focused()
            .view()
            .tracks
            .iter()
            .rev()
            .filter(|track| track.kind == TrackKind::Video)
            .find(|track| {
                track.clips.iter().all(|clip| {
                    let clip_end = self.focused().view().clip_duration(clip).map_or(
                        clip.timeline_start,
                        |clip_duration| {
                            TimeCode(clip.timeline_start.0.saturating_add(clip_duration.0))
                        },
                    );
                    clip_end <= at || clip.timeline_start >= end
                })
            })
            .map(|track| track.id);
        let add_title = |track| Operation::AddTitle {
            track,
            at,
            duration,
            title: Title::default(),
        };
        if let Some(track) = available_track {
            self.send_operation(add_title(track));
            return;
        }
        let Some(next_track) = document.next_track_id().ok() else {
            // Appendix B row 117, amended by erratum `IN1b`-C-R41: an id
            // space is document-wide and no `ClipId` is in scope.
            self.note_label(
                LabelIncident::Operations,
                IncidentSubject::Project,
                "Track id space is exhausted",
            );
            return;
        };
        self.send_operations(vec![
            Operation::AddTrack {
                track: empty_track(next_track, TrackKind::Video),
            },
            add_title(next_track),
        ]);
    }

    /// MO2 R26: place a new adjustment clip or solid per the placement rule,
    /// or log the typed refusal — never inventing or creating a track.
    pub(crate) fn add_generated_clip(&mut self, adjustment: bool) {
        let session = self.focused();
        match generated_clip_placement(
            session.view(),
            adjustment,
            session.selection.main(),
            session.position,
            session.source_video_target,
        ) {
            Ok(operation) => self.send_operation(operation),
            Err(refusal) => self.note_label(
                LabelIncident::Operations,
                IncidentSubject::Project,
                refusal.to_string(),
            ),
        }
    }

    /// MO2 R26: the toolbar's "+ Layer" menu of generated clips.
    pub(crate) fn generated_layer_menu(&mut self, ui: &mut egui::Ui) {
        let menu = ui.menu_button("+ Layer", |ui| {
            for (label, adjustment) in [("New adjustment clip", true), ("New solid", false)] {
                let item = ui.button(label);
                crate::mixer_ui::record_strip_rect(label, item.rect);
                if item.clicked() {
                    self.add_generated_clip(adjustment);
                    ui.close();
                }
            }
            let item = ui.button("New controller");
            crate::mixer_ui::record_strip_rect("New controller", item.rect);
            if item.clicked() {
                self.add_controller();
                ui.close();
            }
        });
        crate::mixer_ui::record_strip_rect("timeline_add_layer", menu.response.rect);
    }

    pub(crate) fn freeze_frame_at_playhead(&mut self) {
        let position = self.focused().position;
        match freeze_frame_operations(self.focused().view(), position) {
            Ok(operations) => self.send_operations(operations),
            // Appendix B row 118, amended by erratum `IN1b`-C-R41: the plan
            // is made from the playhead and names no `ClipId`.
            Err(error) => {
                self.note_label(LabelIncident::Operations, IncidentSubject::Project, error);
            }
        }
    }

    pub(crate) fn split_at_playhead(&mut self) {
        let position = self.focused().position;
        let document = Arc::clone(self.focused().view());
        let Some(clip) = clip_to_split(&document, self.focused().selection.main(), position) else {
            // Appendix B row 119, amended by erratum `IN1b`-C-R41: the site
            // fires because there is no clip.
            self.note_label(
                LabelIncident::Operations,
                IncidentSubject::Project,
                "No clip is selected or active at the playhead",
            );
            return;
        };
        match split_operations(&document, clip, position) {
            Ok(operations) => self.send_operations(operations),
            Err(error) => {
                self.note_label(
                    LabelIncident::Operations,
                    IncidentSubject::Clip(clip),
                    error,
                );
            }
        }
    }

    pub(crate) fn delete_selected(&mut self) {
        if self.focused().transcript_selection.is_some() {
            self.cut_selected_transcript_words();
            return;
        }
        if let Selection::Marker(marker) = self.focused().selection {
            if self
                .focused()
                .view()
                .marker(marker)
                .is_some_and(is_internal_marker)
            {
                self.focused_mut().selection = Selection::Empty;
            } else {
                self.send_operation(Operation::RemoveMarker { marker });
                return;
            }
        }
        self.delete_selected_clips(self.ripple_mode);
    }

    pub(crate) fn ripple_delete_selected(&mut self) {
        self.delete_selected_clips(true);
    }

    pub(crate) fn delete_selected_clips(&mut self, ripple: bool) {
        let Some(clip) = self.focused().selection.main() else {
            // Appendix B row 120, amended by erratum `IN1b`-C-R41: the site
            // fires because nothing is selected.
            self.note_label(
                LabelIncident::Operations,
                IncidentSubject::Project,
                "Select a clip to delete",
            );
            return;
        };
        let session = self.focused();
        match crate::selection::delete_operations(
            session.view(),
            &session.selection,
            ripple,
            session.position,
        ) {
            Ok(operations) => self.send_planned_operations(operations),
            Err(error) => {
                self.note_label(
                    LabelIncident::Operations,
                    IncidentSubject::Clip(clip),
                    error,
                );
            }
        }
    }

    pub(crate) fn add_marker_at_playhead(&mut self) {
        let Some(id) = next_marker_id(self.focused().view()) else {
            // Appendix B row 121, amended by erratum `IN1b`-C-R41: an id
            // space is document-wide.
            self.note_label(
                LabelIncident::Operations,
                IncidentSubject::Project,
                "Marker id space is exhausted",
            );
            return;
        };
        let marker = Marker {
            id,
            position: self.focused().position,
            label: format!("Marker {id}"),
            color_token: u8::try_from(id.0.saturating_sub(1) % u64::from(MARKER_COLOR_TOKEN_COUNT))
                .expect("marker color token is bounded by a u8 constant"),
        };
        self.focused_mut().selection = Selection::Marker(id);
        self.send_operation(Operation::AddMarker { marker });
    }

    pub(crate) fn apply_linked_trim(
        &mut self,
        clip: ClipId,
        new_source: std::ops::Range<TimeCode>,
    ) {
        let Some(original) = self.focused().view().clip(clip) else {
            self.note_label(
                LabelIncident::Operations,
                IncidentSubject::Clip(clip),
                format!("Clip {clip} no longer exists"),
            );
            return;
        };
        let edge = if new_source.start == original.source_range.start {
            TrimEdge::Right
        } else {
            TrimEdge::Left
        };
        match linked_trim_operations(self.focused().view(), clip, new_source, edge) {
            Ok(operations) => self.send_operations(operations),
            // Appendix B row 123.
            Err(error) => {
                self.note_label(
                    LabelIncident::Operations,
                    IncidentSubject::Clip(clip),
                    error,
                );
            }
        }
    }

    fn timeline_tool_picker(&mut self, ui: &mut egui::Ui) {
        let binding = |tool| {
            crate::keys::KEYMAP
                .iter()
                .find(|binding| binding.action == crate::keys::KeyAction::Tool(tool))
        };
        let key = |tool| binding(tool).map_or("", |binding| binding.shortcut);
        let active = self.timeline_tool;
        let picker = egui::ComboBox::from_id_salt("timeline-tool")
            .selected_text(format!("{}  {}", active.name(), key(active)))
            .show_ui(ui, |ui| {
                egui::Grid::new("timeline-tool-list")
                    .num_columns(2)
                    .show(ui, |ui| {
                        for tool in TimelineTool::ALL {
                            let label =
                                binding(tool).map_or(tool.name(), |binding| binding.description);
                            let item = ui
                                .selectable_value(&mut self.timeline_tool, tool, label)
                                .on_hover_text(tool.hint());
                            crate::mixer_ui::record_keyed_rect(
                                "timeline_tool",
                                tool as u64,
                                item.rect,
                            );
                            ui.label(
                                egui::RichText::new(key(tool))
                                    .monospace()
                                    .color(color::TEXT_SECONDARY),
                            );
                            ui.end_row();
                        }
                    });
            });
        crate::mixer_ui::record_strip_rect("timeline_tool", picker.response.rect);
        picker
            .response
            .on_hover_text(format!("{} tool. {}", active.name(), active.hint()));
    }

    // Timeline interaction intentionally maps exact frames to egui's f32 pixel coordinate space.
    #[allow(
        clippy::too_many_lines,
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation
    )]
    pub(crate) fn timeline(&mut self, ui: &mut egui::Ui) {
        // A shortcut or a tab can have changed it since the frame began.
        self.end_stale_gestures(ui.ctx());
        let analysis = self.focused().analysis();
        let project_index = self.focused_project;
        let old_zoom_target = self.focused().timeline_zoom_target;
        let mut zoom_target = old_zoom_target;
        let mut scroll_target = self.focused().timeline_scroll_target;
        let project_duration = self.focused().view().duration;
        let mut show_envelopes = self.focused().show_envelopes;
        let mut show_speed = self.focused().show_speed;
        let fit_zoom = fit_zoom(ui.available_width(), project_duration);
        let minimum_zoom = fit_zoom.min(MINIMUM_ZOOM);
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), size::TIMELINE_TOOLBAR_HEIGHT),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                let spacing = egui::remap_clamp(
                    ui.available_width(),
                    1_000.0..=1_240.0,
                    space::ONE..=space::TWO,
                )
                .round();
                ui.spacing_mut().item_spacing.x = spacing;
                ui.spacing_mut().button_padding.x = spacing;
                self.timeline_tool_picker(ui);
                if ui.add(egui::Button::new("Loop Cut").selected(self.edit_loop.is_some()))
                    .on_hover_text("Loop around the nearest edit while you trim (Shift+Space). Up/Down changes cuts. Esc stops.")
                    .clicked()
                {
                    self.toggle_edit_loop();
                }
                ui.separator();
                if icons::button(ui, Icon::Split, "Split at playhead (S)").clicked() {
                    self.split_at_playhead();
                }
                if icons::button(ui, Icon::Delete, "Delete selected clips").clicked() {
                    self.delete_selected();
                }
                if ui
                    .button("Title")
                    .on_hover_text("Add a three-second title")
                    .clicked()
                {
                    self.add_title_at_playhead();
                }
                if ui
                    .button("Freeze")
                    .on_hover_text("Freeze the current frame for two seconds")
                    .clicked()
                {
                    self.freeze_frame_at_playhead();
                }
                self.generated_layer_menu(ui);
                self.shape_menu(ui);
                ui.separator();
                let ripple_label: egui::WidgetText = if self.ripple_mode {
                    theme::caps_label("RIPPLE", color::ACCENT).into()
                } else {
                    "Ripple".into()
                };
                let ripple = ui
                    .add(
                        egui::Button::new(ripple_label)
                            .selected(self.ripple_mode)
                            .min_size(egui::vec2(56.0, size::CONTROL_HEIGHT)),
                    )
                    .on_hover_text(
                        "Ripple mode: deletes close space on the edited and sync-locked tracks",
                    );
                if ripple.clicked() {
                    self.ripple_mode = !self.ripple_mode;
                }
                let envelopes = ui
                    .add(
                        egui::Button::new("Envelopes")
                            .selected(show_envelopes)
                            .min_size(egui::vec2(72.0, 22.0)),
                    )
                    .on_hover_text(
                        "Show the gain envelope on audio clips and the opacity band on video \
                         clips. A band is the coarse gesture; the inspector's keyframe list is \
                         the exact one.",
                    );
                if envelopes.clicked() {
                    show_envelopes = !show_envelopes;
                    show_speed &= !show_envelopes;
                }
                let speed = ui.add(egui::Button::new("Speed").selected(show_speed));
                crate::mixer_ui::record_strip_rect("timeline_speed", speed.rect);
                if speed.clicked() {
                    show_speed = !show_speed;
                    // One set of lines at a time, so each can be taken hold of.
                    show_envelopes &= !show_speed;
                }
                let room_tone_block = self.room_tone_block();
                let room_tone = ui
                    .add_enabled(
                        room_tone_block.is_none(),
                        egui::Button::new(ROOM_TONE_BUTTON).min_size(egui::vec2(72.0, 22.0)),
                    )
                    .on_disabled_hover_text(room_tone_block.unwrap_or_default());
                let room_tone = if room_tone_block.is_none() {
                    room_tone.on_hover_text(
                        "Fill the gap nearest the playhead on the selected clip's track with \
                         room tone, captured from that track's longest silence.",
                    )
                } else {
                    room_tone
                };
                if room_tone.clicked() {
                    self.fill_room_tone_at_selection();
                }
                ui.separator();
                if icons::button(ui, Icon::Undo, "Undo (Ctrl+Z)").clicked() {
                    self.undo();
                }
                if icons::button(ui, Icon::Redo, "Redo (Ctrl+Shift+Z)").clicked() {
                    self.redo();
                }
                ui.separator();
                let step_size = egui::Vec2::splat(size::ICON_BUTTON);
                let fit_size = egui::vec2(36.0, size::CONTROL_HEIGHT);
                let slider_room = ui.available_width() - 2.0 * step_size.x - fit_size.x - 3.0 * spacing;
                let slider_width = ui.spacing().slider_width.min(slider_room.max(64.0));
                ui.add_space((slider_room - slider_width).max(0.0));
                ui.spacing_mut().slider_width = slider_width;
                if ui
                    .add(egui::Button::new("−").min_size(step_size))
                    .on_hover_text("Zoom out")
                    .clicked()
                {
                    zoom_target = (zoom_target / 1.25).max(minimum_zoom);
                }
                ui.add(
                    egui::Slider::new(&mut zoom_target, minimum_zoom..=MAXIMUM_ZOOM)
                        .logarithmic(true)
                        .show_value(false),
                )
                .on_hover_text(format!("Timeline zoom · {zoom_target:.2} px per frame"));
                if ui
                    .add(egui::Button::new("+").min_size(step_size))
                    .on_hover_text("Zoom in")
                    .clicked()
                {
                    zoom_target = (zoom_target * 1.25).min(MAXIMUM_ZOOM);
                }
                if ui
                    .add(egui::Button::new("Fit").min_size(fit_size))
                    .on_hover_text("Fit the whole project in view")
                    .clicked()
                {
                    zoom_target = fit_zoom;
                    scroll_target = 0.0;
                }
            },
        );

        self.shot_row(ui);
        self.angle_strip(ui);

        let mut playhead_position = self.focused().position;
        if (old_zoom_target - zoom_target).abs() > f32::EPSILON {
            let playhead_before = playhead_position.0 as f32 * old_zoom_target;
            let playhead_after = playhead_position.0 as f32 * zoom_target;
            scroll_target = (scroll_target + playhead_after - playhead_before).max(0.0);
        }
        // Named by timeline, so stepping into a shot does not sweep the view.
        let on_screen = self.focused().screen_id();
        let pixels_per_frame = ui.ctx().animate_value_with_time(
            egui::Id::new(("timeline-zoom-animation", on_screen)),
            zoom_target,
            theme::motion::NAVIGATION,
        );
        let animated_scroll = ui.ctx().animate_value_with_time(
            egui::Id::new(("timeline-scroll-animation", on_screen)),
            scroll_target,
            theme::motion::NAVIGATION,
        );
        self.projects[project_index].timeline_zoom_target = zoom_target;
        self.projects[project_index].timeline_scroll_target = scroll_target;
        self.projects[project_index].pixels_per_frame = pixels_per_frame;
        self.projects[project_index].show_envelopes = show_envelopes;
        self.projects[project_index].show_speed = show_speed;

        let document = Arc::clone(self.focused().view());
        let mut selection = self.focused().selection.clone();
        let mut selected_asset = self.focused().selected_asset;
        let mut title_text_focus = self.focused().title_text_focus;
        if document.tracks.is_empty() {
            self.model_drop(ui, ui.available_rect_before_wrap(), pixels_per_frame);
            if self.focused().open_timeline() == kinewright_core::MAIN_TIMELINE {
                ui.colored_label(color::TEXT_MUTED, "No tracks in this project");
                return;
            }
            ui.colored_label(
                color::TEXT_MUTED,
                "This shot is empty. Add clips from the media bin, or start with a track.",
            );
            let chosen = ui.horizontal(|ui| add_track_items(ui, &document)).inner;
            if let Some(operations) = chosen {
                self.send_operations(operations);
            }
            return;
        }
        let track_count = document.tracks.len().max(1) as f32;
        let track_height = ((ui.available_height() - size::RULER_HEIGHT - size::CONTROL_HEIGHT)
            / track_count)
            .clamp(44.0, size::TRACK_HEIGHT);
        let total_height = size::RULER_HEIGHT + track_height * track_count;
        let marker_end = document
            .markers
            .iter()
            .filter(|marker| !is_internal_marker(marker))
            .map(|marker| marker.position.0.saturating_add(1))
            .max()
            .unwrap_or(0);
        let content_frames = document
            .duration
            .0
            .max(marker_end)
            .max(playhead_position.0.saturating_add(1))
            .max(i64::from(nominal_fps(document.fps)).saturating_mul(10));
        let viewport_width = (ui.available_width() - TRACK_LABEL_WIDTH - space::TWO).max(100.0);
        let content_width =
            ((content_frames as f32) * pixels_per_frame + space::SIX).max(viewport_width);
        let (major_tick, minor_tick) = tick_density(pixels_per_frame, document.fps);
        let bounds = TimelineBounds::for_view(ui, &document);
        let clip_bounds = &bounds.clips;
        let lanes = lane_order(&document);
        let revision = self.focused().revision;
        let mut finished_drag = None;
        let mut pending_operations = None;
        let mut refused_speed = None;
        let mut envelope_edits = InspectorEdits::default();
        let mut envelope_drag = ui
            .data_mut(|data| data.get_temp::<EnvelopeDrag>(egui::Id::new(ENVELOPE_DRAG_MEMORY_ID)));
        let mut opacity_drag =
            ui.data_mut(|data| data.get_temp::<OpacityDrag>(egui::Id::new(OPACITY_DRAG_MEMORY_ID)));
        let mut envelope_hover: Option<EnvelopeHover> = None;
        let mut key_lane_hover: Option<KeyLaneHover> = None;
        let mut seek = None;
        let mut scrub_started = false;
        let mut scrub_stopped = false;
        let mut snap_guide = None;
        let snapping_disabled = ui.input(|input| input.modifiers.alt);
        let envelope_pointer = ui.input(|input| input.pointer.hover_pos());

        ui.horizontal_top(|ui| {
            if let Some(operations) = paint_track_labels(ui, &document, total_height, track_height)
            {
                pending_operations = Some(operations);
            }
            let panel_clip = ui.clip_rect();
            let output = egui::ScrollArea::horizontal()
                .id_salt("timeline-scroll")
                .auto_shrink([false, false])
                .max_height(total_height + size::CONTROL_HEIGHT)
                .horizontal_scroll_offset(animated_scroll)
                .show(ui, |ui| {
                    let (rect, canvas_response) = ui.allocate_exact_size(
                        egui::vec2(content_width, total_height),
                        egui::Sense::click_and_drag(),
                    );
                    let painter = ui.painter_at(rect);
                    painter.rect_filled(rect, radius::NONE, color::LETTERBOX);
                    paint_ruler(
                        &painter,
                        rect,
                        ui.clip_rect(),
                        pixels_per_frame,
                        document.fps,
                        content_frames,
                        major_tick,
                        minor_tick,
                    );

                    let mut clip_pointer_interaction = false;
                    let mut marker_pointer_interaction = false;
                    let frame_at = |x: f32| {
                        f64::from(x - rect.left()) / f64::from(pixels_per_frame.max(f32::EPSILON))
                    };
                    let lane_top =
                        |lane: usize| rect.top() + size::RULER_HEIGHT + lane as f32 * track_height;
                    let drag = drag::frame(
                        ui,
                        &document,
                        revision,
                        ui.input(|input| input.pointer.interact_pos())
                            .map(|pointer| drag::DragView {
                                pointer_frame: frame_at(pointer.x),
                                pointer_y: pointer.y,
                                track: lanes
                                    .iter()
                                    .enumerate()
                                    .find(|(lane, _)| {
                                        (lane_top(*lane)..lane_top(*lane + 1)).contains(&pointer.y)
                                    })
                                    .map(|(_, track)| document.tracks[*track].id),
                                playhead: playhead_position.0,
                                pixels_per_frame,
                                snapping_disabled,
                            }),
                    );
                    snap_guide = drag.guide;
                    // Drawn before the clips, so the ones inside light up.
                    let boxing = select_box(ui, &canvas_response, rect, frame_at, |span, rows| {
                        lanes
                            .iter()
                            .enumerate()
                            .filter(|(lane, _)| {
                                let top = lane_top(*lane) - rect.top();
                                top < rows.max && top + track_height > rows.min
                            })
                            .flat_map(|(_, track)| &document.tracks[*track].clips)
                            .filter(|clip| {
                                clip_bounds.iter().any(|bounds| {
                                    bounds.id == clip.id
                                        && (bounds.start as f64) < span.end
                                        && (bounds.end as f64) > span.start
                                })
                            })
                            .map(|clip| clip.id)
                            .collect()
                    });
                    let adding = ui.input(|input| input.modifiers.shift || input.modifiers.command);
                    let boxed = boxing
                        .as_ref()
                        .map(|boxing| selection.boxed(&boxing.clips, adding));
                    let lit = boxed.as_ref().unwrap_or(&selection).with_links(&document);
                    let committed = Arc::clone(&document);
                    let tool = self.timeline_tool;
                    let edge_cursor = if tool == TimelineTool::Roll {
                        egui::CursorIcon::ResizeColumn
                    } else {
                        egui::CursorIcon::ResizeHorizontal
                    };
                    // While a drag is held, every lane shows what releasing it
                    // would produce.
                    let document = Arc::clone(&drag.shown);
                    let previewing = !Arc::ptr_eq(&document, &committed);
                    let placed = crate::parent_ui::PlacedClips::on(document.timeline());
                    for (lane_index, track_index) in lanes.iter().copied().enumerate() {
                        let Some(track) = document.tracks.get(track_index) else {
                            continue;
                        };
                        let lane_top = lane_top(lane_index);
                        let lane = egui::Rect::from_min_size(
                            egui::pos2(rect.left(), lane_top),
                            egui::vec2(rect.width(), track_height),
                        );
                        painter.rect_filled(lane, radius::NONE, color::LETTERBOX);
                        painter.line_segment(
                            [lane.left_bottom(), lane.right_bottom()],
                            egui::Stroke::new(1.0, color::BORDER_SUBTLE),
                        );

                        let track_bounds: &[ClipBounds] = if previewing {
                            &[]
                        } else {
                            &clip_bounds[bounds.tracks[track_index].clone()]
                        };
                        for (index, clip) in track.clips.iter().enumerate() {
                            let x = rect.left() + clip.timeline_start.0 as f32 * pixels_per_frame;
                            if x > ui.clip_rect().right() {
                                continue;
                            }
                            let duration = match track_bounds.get(index) {
                                Some(bound) if bound.id == clip.id => {
                                    TimeCode(bound.end - bound.start)
                                }
                                _ => {
                                    let Ok(duration) = document.clip_duration(clip) else {
                                        continue;
                                    };
                                    duration
                                }
                            };
                            let clip_width =
                                (duration.0 as f32 * pixels_per_frame).max(MINIMUM_CLIP_WIDTH);
                            let clip_rect = egui::Rect::from_min_size(
                                egui::pos2(x, lane.top() + space::ONE),
                                egui::vec2(clip_width, lane.height() - space::TWO),
                            );
                            if !clip_rect.intersects(ui.clip_rect()) {
                                continue;
                            }
                            let asset = if clip.content.references_asset() {
                                let Some(asset) = document.asset(clip.asset) else {
                                    continue;
                                };
                                Some(asset)
                            } else {
                                None
                            };
                            let handle_width = edge_handle_width(clip_width);
                            let body_rect = egui::Rect::from_min_max(
                                egui::pos2(clip_rect.left() + handle_width, clip_rect.top()),
                                egui::pos2(clip_rect.right() - handle_width, clip_rect.bottom()),
                            );
                            crate::mixer_ui::record_keyed_rect(
                                "timeline_clip",
                                clip.id.0,
                                clip_rect,
                            );
                            let body = ui.interact(
                                body_rect,
                                ui.make_persistent_id(("clip-body", clip.id.0)),
                                egui::Sense::click_and_drag(),
                            );
                            let body = if matches!(tool, TimelineTool::Slip | TimelineTool::Slide) {
                                body.on_hover_cursor(egui::CursorIcon::ResizeHorizontal)
                            } else {
                                body
                            };
                            let left = ui
                                .interact(
                                    egui::Rect::from_min_max(
                                        clip_rect.min,
                                        egui::pos2(
                                            clip_rect.left() + handle_width,
                                            clip_rect.bottom(),
                                        ),
                                    ),
                                    ui.make_persistent_id(("clip-left", clip.id.0)),
                                    egui::Sense::drag(),
                                )
                                .on_hover_cursor(edge_cursor);
                            let right = ui
                                .interact(
                                    egui::Rect::from_min_max(
                                        egui::pos2(
                                            clip_rect.right() - handle_width,
                                            clip_rect.top(),
                                        ),
                                        clip_rect.max,
                                    ),
                                    ui.make_persistent_id(("clip-right", clip.id.0)),
                                    egui::Sense::drag(),
                                )
                                .on_hover_cursor(edge_cursor);

                            let envelope_kind = match &clip.content {
                                ClipContent::Media => {
                                    asset.map(|asset| band_kind(track.kind, clip, asset))
                                }
                                ClipContent::Composite(shot)
                                    if crate::shots::has_sound(&document, *shot, track.kind) =>
                                {
                                    Some(match track.kind {
                                        TrackKind::Video => MediaKind::AudioVideo,
                                        TrackKind::Audio => MediaKind::Audio,
                                    })
                                }
                                _ => None,
                            };
                            let envelope_shown =
                                envelope_is_offered(duration, pixels_per_frame, show_envelopes);
                            let envelope_curve =
                                clip.audio_gain_curve.as_deref().filter(|_| envelope_shown);
                            if let Some(band) = envelope_kind
                                .filter(|_| envelope_shown)
                                .and_then(|kind| envelope_band_rect(clip_rect, kind))
                            {
                                let keys: &[Keyframe] =
                                    envelope_curve.map_or(&[], |curve| &curve.keyframes);
                                let points = envelope_points(band, duration, keys);
                                let drawn = if keys.is_empty() {
                                    envelope_parked_polyline(band, clip.audio_gain_tenth_db)
                                } else {
                                    envelope_polyline(band, &points, keys)
                                };
                                let interact_rect = envelope_interact_rect(band, body_rect);
                                let dragging =
                                    envelope_drag.is_some_and(|drag| drag.clip == clip.id);
                                let near = envelope_pointer.is_some_and(|pointer| {
                                    envelope_near_curve(&drawn, interact_rect, pointer)
                                });
                                if dragging || near {
                                    let sense = if keys.is_empty() {
                                        egui::Sense::click()
                                    } else {
                                        egui::Sense::click_and_drag()
                                    };
                                    let envelope = ui.interact(
                                        interact_rect,
                                        ui.make_persistent_id(("clip-envelope", clip.id.0)),
                                        sense,
                                    );
                                    clip_pointer_interaction |=
                                        envelope.hovered() || envelope.dragged();
                                    if envelope.hovered()
                                        && let Some(pointer) = envelope_pointer
                                        && let Some(index) = envelope_hit(&points, band, pointer)
                                    {
                                        envelope_hover = Some(EnvelopeHover {
                                            clip: clip.id,
                                            index,
                                        });
                                    }
                                    let interacting = envelope.drag_started()
                                        || is_live_drag(&envelope)
                                        || envelope.clicked();
                                    let candidates = if interacting {
                                        snap_candidates(
                                            clip_bounds,
                                            &document.markers,
                                            clip.id,
                                            playhead_position.0,
                                        )
                                    } else {
                                        Vec::new()
                                    };
                                    if envelope.drag_started()
                                        && let Some(pointer) = envelope.interact_pointer_pos()
                                    {
                                        envelope_drag =
                                            envelope_hit(&points, band, pointer).map(|index| {
                                                EnvelopeDrag {
                                                    clip: clip.id,
                                                    index,
                                                }
                                            });
                                        if envelope_drag.is_some() {
                                            envelope_edits.begin_gesture();
                                        }
                                    }
                                    if let Some(drag) =
                                        envelope_drag.filter(|drag| drag.clip == clip.id)
                                        && let Some(stored) = keys.get(drag.index)
                                        && is_live_drag(&envelope)
                                        && crate::inspector_ui::gesture_value_changed(&envelope)
                                        && let Some(pointer) = envelope.interact_pointer_pos()
                                    {
                                        let (at, guide) = envelope_snapped_local_frame(
                                            band,
                                            clip.timeline_start,
                                            duration,
                                            pointer.x,
                                            &candidates,
                                            pixels_per_frame,
                                            snapping_disabled,
                                        );
                                        if envelope.dragged() {
                                            snap_guide = guide.or(snap_guide);
                                        }
                                        let moved = envelope_move_key(
                                            keys,
                                            drag.index,
                                            at,
                                            envelope_grab_value(band, pointer.y, stored.value),
                                            duration,
                                        );
                                        let unchanged = moved == keys;
                                        envelope_edits.extend_live_value(
                                            vec![envelope_operation(clip.id, moved)],
                                            envelope_coalesce_key(clip.id),
                                            unchanged,
                                        );
                                    }
                                    if envelope.drag_stopped() {
                                        envelope_drag = None;
                                    }
                                    if envelope.clicked()
                                        && let Some(pointer) = envelope.interact_pointer_pos()
                                        && envelope_hit(&points, band, pointer).is_none()
                                    {
                                        let (at, _) = envelope_snapped_local_frame(
                                            band,
                                            clip.timeline_start,
                                            duration,
                                            pointer.x,
                                            &candidates,
                                            pixels_per_frame,
                                            snapping_disabled,
                                        );
                                        let inserted = match envelope_curve {
                                            Some(curve) => envelope_insert_key(curve, at),
                                            None => {
                                                crate::inspector_ui::upsert_keyframe(
                                                    None,
                                                    at,
                                                    i64::from(clip.audio_gain_tenth_db),
                                                )
                                                .keyframes
                                            }
                                        };
                                        if inserted != keys {
                                            envelope_edits
                                                .push(envelope_operation(clip.id, inserted));
                                        }
                                    }
                                    if envelope.secondary_clicked()
                                        && let Some(pointer) = envelope.interact_pointer_pos()
                                        && let Some(index) = envelope_hit(&points, band, pointer)
                                        && let Some(remaining) = envelope_remove_key(keys, index)
                                    {
                                        envelope_edits.push(envelope_operation(clip.id, remaining));
                                    }
                                }
                            }

                            // MO1 R23: the key lane — video tracks only, no
                            // lane without diamonds. Registered after
                            // `body`/`left`/`right` (last-registered-wins)
                            // and intersected horizontally so the trim
                            // handles keep their edges. A diamond click
                            // selects the clip, which drives the inspector
                            // to its keyframe editor.
                            let lane_diamonds = if matches!(track.kind, TrackKind::Video) {
                                key_lane_diamonds(clip, duration)
                            } else {
                                Vec::new()
                            };
                            if !lane_diamonds.is_empty() {
                                let strip = key_lane_strip(clip_rect);
                                let points = key_lane_points(
                                    strip,
                                    clip_rect.left(),
                                    &lane_diamonds,
                                    pixels_per_frame,
                                );
                                let lane = ui.interact(
                                    envelope_interact_rect(strip, body_rect),
                                    ui.make_persistent_id(("clip-key-lane", clip.id.0)),
                                    egui::Sense::click(),
                                );
                                clip_pointer_interaction |= lane.hovered();
                                if lane.hovered()
                                    && let Some(pointer) = envelope_pointer
                                    && let Some(index) = key_lane_hit(strip, &points, pointer)
                                    && let Some(frame) = lane_diamonds.get(index)
                                {
                                    key_lane_hover = Some(KeyLaneHover {
                                        clip: clip.id,
                                        frame: TimeCode(*frame),
                                    });
                                }
                                if lane.clicked() {
                                    selection = Selection::one(clip.id);
                                    selected_asset = asset.map(|asset| asset.id);
                                    // N5 K4: a diamond click focuses its key
                                    // in the keyframe editor.
                                    if let Some(pointer) = lane.interact_pointer_pos()
                                        && let Some(index) = key_lane_hit(strip, &points, pointer)
                                        && let Some(frame) = lane_diamonds.get(index)
                                    {
                                        ui.data_mut(|data| {
                                            data.insert_temp(
                                                egui::Id::new(KEYFRAME_FOCUS_MEMORY_ID),
                                                (clip.id, TimeCode(*frame)),
                                            );
                                        });
                                    }
                                }
                                if lane.double_clicked()
                                    && matches!(&clip.content, ClipContent::Title(_))
                                {
                                    title_text_focus = Some(clip.id);
                                }
                            }

                            // MO1 R24: the opacity band — video tracks with
                            // an opacity effect, under the one `Envelopes`
                            // toggle. Registered after the lane (paint
                            // order is z-order) and gated on nearness, so
                            // it steals nothing it is not drawn under.
                            let opacity_effect = matches!(track.kind, TrackKind::Video)
                                .then(|| {
                                    clip.effects.iter().find(|effect| effect.name == "opacity")
                                })
                                .flatten();
                            if let (Some(effect), Some(band)) = (
                                opacity_effect,
                                envelope_shown
                                    .then(|| opacity_band_rect(clip_rect))
                                    .flatten(),
                            ) {
                                let keys: &[Keyframe] = effect
                                    .keyframes
                                    .get("percent")
                                    .map_or(&[], |curve| &curve.keyframes);
                                let parked = effect
                                    .parameters
                                    .get("percent")
                                    .and_then(|value| match value {
                                        ParamValue::Integer(value) => Some(*value),
                                        ParamValue::Boolean(_) | ParamValue::Text(_) => None,
                                    })
                                    .unwrap_or(100);
                                let points = opacity_points(band, duration, keys);
                                let drawn = if keys.is_empty() {
                                    opacity_parked_polyline(band, parked)
                                } else {
                                    opacity_polyline(band, &points, keys, duration)
                                };
                                let dragging =
                                    opacity_drag.is_some_and(|drag| drag.clip == clip.id);
                                let near = envelope_pointer.is_some_and(|pointer| {
                                    envelope_near_curve(&drawn, band, pointer)
                                });
                                if dragging || near {
                                    let sense = if keys.is_empty() {
                                        egui::Sense::click()
                                    } else {
                                        egui::Sense::click_and_drag()
                                    };
                                    let opacity = ui.interact(
                                        envelope_interact_rect(band, body_rect),
                                        ui.make_persistent_id(("clip-opacity", clip.id.0)),
                                        sense,
                                    );
                                    clip_pointer_interaction |=
                                        opacity.hovered() || opacity.dragged();
                                    let interacting = opacity.drag_started()
                                        || is_live_drag(&opacity)
                                        || opacity.clicked();
                                    let candidates = if interacting {
                                        snap_candidates(
                                            clip_bounds,
                                            &document.markers,
                                            clip.id,
                                            playhead_position.0,
                                        )
                                    } else {
                                        Vec::new()
                                    };
                                    if opacity.drag_started()
                                        && let Some(pointer) = opacity.interact_pointer_pos()
                                    {
                                        opacity_drag =
                                            envelope_hit(&points, band, pointer).map(|index| {
                                                OpacityDrag {
                                                    clip: clip.id,
                                                    index,
                                                }
                                            });
                                        if opacity_drag.is_some() {
                                            envelope_edits.begin_gesture();
                                        }
                                    }
                                    if let Some(drag) =
                                        opacity_drag.filter(|drag| drag.clip == clip.id)
                                        && keys.get(drag.index).is_some()
                                        && is_live_drag(&opacity)
                                        && crate::inspector_ui::gesture_value_changed(&opacity)
                                        && let Some(pointer) = opacity.interact_pointer_pos()
                                    {
                                        let (at, guide) = envelope_snapped_local_frame(
                                            band,
                                            clip.timeline_start,
                                            duration,
                                            pointer.x,
                                            &candidates,
                                            pixels_per_frame,
                                            snapping_disabled,
                                        );
                                        if opacity.dragged() {
                                            snap_guide = guide.or(snap_guide);
                                        }
                                        let moved = opacity_drag_keys(
                                            keys, drag.index, at, band, pointer.y, duration,
                                        );
                                        let unchanged = moved == keys;
                                        envelope_edits.extend_live_value(
                                            vec![opacity_operation(
                                                clip.id,
                                                effect.id,
                                                effect
                                                    .keyframes
                                                    .get("percent")
                                                    .map(|curve| (curve, duration)),
                                                moved,
                                            )],
                                            opacity_coalesce_key(clip.id),
                                            unchanged,
                                        );
                                    }
                                    if opacity.drag_stopped() {
                                        opacity_drag = None;
                                    }
                                    // E53's cost, honestly named: the band
                                    // wins the last-registered tie against
                                    // `body`, so a click within 9 px of the
                                    // line inserts a key instead of selecting
                                    // the clip; the `Envelopes` toggle
                                    // disables it wholesale. The curve-free
                                    // band is click-only, so a drag starting
                                    // on the parked line still drags the clip.
                                    if opacity.clicked()
                                        && let Some(pointer) = opacity.interact_pointer_pos()
                                        && envelope_hit(&points, band, pointer).is_none()
                                    {
                                        let (at, _) = envelope_snapped_local_frame(
                                            band,
                                            clip.timeline_start,
                                            duration,
                                            pointer.x,
                                            &candidates,
                                            pixels_per_frame,
                                            snapping_disabled,
                                        );
                                        let inserted = opacity_insert_keys(
                                            effect.keyframes.get("percent"),
                                            at,
                                            parked,
                                        );
                                        if inserted != keys {
                                            envelope_edits.push(opacity_operation(
                                                clip.id,
                                                effect.id,
                                                effect
                                                    .keyframes
                                                    .get("percent")
                                                    .map(|curve| (curve, duration)),
                                                inserted,
                                            ));
                                        }
                                    }
                                    if opacity.secondary_clicked()
                                        && let Some(pointer) = opacity.interact_pointer_pos()
                                        && let Some(index) = envelope_hit(&points, band, pointer)
                                        && let Some(key) = keys.get(index)
                                    {
                                        envelope_edits.push(Operation::RemoveEffectKeyframe {
                                            clip: clip.id,
                                            effect: effect.id,
                                            name: "percent".to_owned(),
                                            at: key.at,
                                        });
                                    }
                                }
                            }

                            clip_pointer_interaction |= body.hovered()
                                || body.dragged()
                                || left.hovered()
                                || left.dragged()
                                || right.hovered()
                                || right.dragged();
                            for (response, target) in [
                                (&body, DragTarget::Clip(clip.id)),
                                (&left, DragTarget::ClipStart(clip.id)),
                                (&right, DragTarget::ClipEnd(clip.id)),
                            ] {
                                if response.drag_started_by(egui::PointerButton::Primary) {
                                    // Dragging one of several selected clips
                                    // moves them all.
                                    let held = selection.with_links(&document);
                                    if !held.contains(&clip.id) {
                                        selection = Selection::one(clip.id);
                                        selected_asset = asset.map(|asset| asset.id);
                                    }
                                    let along = held.contains(&clip.id).then_some(held);
                                    let modifiers = ui.input(|input| input.modifiers);
                                    if let Some(target) = drag::trim::grip(
                                        &committed, revision, tool, target, modifiers,
                                    ) {
                                        drag::start(
                                            ui,
                                            target,
                                            along.unwrap_or_default(),
                                            frame_at,
                                        );
                                    }
                                }
                            }
                            if body.clicked() {
                                let pick = Pick::from_modifiers(ui.input(|input| input.modifiers));
                                selection = selection.clicked(&document, clip.id, pick);
                                selected_asset = selection
                                    .main()
                                    .and_then(|clip| document.clip(clip))
                                    .filter(|clip| clip.content.references_asset())
                                    .map(|clip| clip.asset);
                            }
                            // The menu is about the clip under it, and about
                            // the whole selection when that clip is in it.
                            if body.secondary_clicked()
                                && !selection.with_links(&document).contains(&clip.id)
                            {
                                selection = Selection::one(clip.id);
                                selected_asset = asset.map(|asset| asset.id);
                            }
                            if body.double_clicked()
                                && matches!(&clip.content, ClipContent::Title(_))
                            {
                                title_text_focus = Some(clip.id);
                            }
                            let shows_shot = clip.content.composite().is_some();
                            if body.double_clicked() && shows_shot {
                                self.open_shot_in_clip(clip.id);
                            }
                            // MO1 R25: copy/paste attributes through the same
                            // `CopyClipAttributes` op the agent sends.
                            let clipboard = self.clip_attributes_clipboard;
                            body.context_menu(|ui| {
                                let make = ui.button("Make composite shot").on_hover_text(
                                    "Put the selected clips in one shot, in their place (Ctrl+G)",
                                );
                                crate::mixer_ui::record_strip_rect("menu_make_shot", make.rect);
                                if make.clicked() {
                                    self.make_composite_shot();
                                    ui.close();
                                }
                                if shows_shot {
                                    let open = ui.button("Open shot");
                                    crate::mixer_ui::record_strip_rect("menu_open_shot", open.rect);
                                    if open.clicked() {
                                        self.open_shot_in_clip(clip.id);
                                        ui.close();
                                    }
                                    let apart = ui.button("Break apart").on_hover_text(
                                        "Put the shot's own clips here in its place",
                                    );
                                    crate::mixer_ui::record_strip_rect(
                                        "menu_break_apart",
                                        apart.rect,
                                    );
                                    if apart.clicked() {
                                        self.break_shot_apart(clip.id);
                                        ui.close();
                                    }
                                }
                                if track.kind == TrackKind::Video {
                                    self.transparent_export_menu_item(ui, Some(clip.id));
                                }
                                ui.separator();
                                self.clipboard_menu(ui);
                                ui.separator();
                                if ui.button("Copy attributes").clicked() {
                                    self.clip_attributes_clipboard = Some(clip.id);
                                    selection = Selection::one(clip.id);
                                    ui.close();
                                }
                                // Labels zip the helper's [with-keys, values-only]
                                // order, which the paste tests pin.
                                let pastes = clip_attributes_paste_operations(clipboard, clip.id);
                                for (operation, label) in pastes.into_iter().zip([
                                    "Paste attributes (with keys)",
                                    "Paste attributes (values only)",
                                ]) {
                                    if ui.button(label).clicked() {
                                        pending_operations = Some(vec![operation]);
                                        selection = Selection::one(clip.id);
                                        ui.close();
                                    }
                                }
                            });

                            let draw_rect = clip_rect;
                            let selected = lit.contains(&clip.id);
                            let dragging = drag.holds_clip(clip.id);
                            match (&clip.content, asset) {
                                (ClipContent::Media | ClipContent::SampleAudio(_), Some(asset)) => {
                                    paint_clip(
                                        &painter,
                                        track.kind,
                                        self,
                                        analysis.as_ref(),
                                        asset,
                                        clip,
                                        draw_rect,
                                        body.hovered() || left.hovered() || right.hovered(),
                                        selected,
                                        dragging,
                                        pixels_per_frame,
                                        duration,
                                        document.fps,
                                    );
                                }
                                (ClipContent::Title(title), _) => paint_title_clip(
                                    &painter,
                                    title,
                                    draw_rect,
                                    body.hovered() || left.hovered() || right.hovered(),
                                    selected,
                                    dragging,
                                    clip,
                                    pixels_per_frame,
                                ),
                                (ClipContent::Freeze(freeze), Some(asset)) => paint_freeze_clip(
                                    &painter,
                                    clip,
                                    &mut self.visual_cache,
                                    analysis.as_ref(),
                                    asset,
                                    freeze.source_frame,
                                    draw_rect,
                                    body.hovered() || left.hovered() || right.hovered(),
                                    selected,
                                    dragging,
                                    pixels_per_frame,
                                ),
                                (
                                    ClipContent::Adjustment
                                    | ClipContent::Solid(_)
                                    | ClipContent::Shape(_)
                                    | ClipContent::Particles(_)
                                    | ClipContent::Model(_),
                                    _,
                                ) => {
                                    paint_generated_clip(
                                        &painter,
                                        &document,
                                        clip,
                                        draw_rect,
                                        body.hovered() || left.hovered() || right.hovered(),
                                        selected,
                                        dragging,
                                    );
                                }
                                (ClipContent::Composite(shot), _) => {
                                    let picture = matches!(track.kind, TrackKind::Video)
                                        .then(|| self.shot_thumbnail(ui.ctx(), *shot))
                                        .flatten();
                                    paint_shot_clip(
                                        &painter,
                                        track.kind,
                                        document.composite_name(*shot).unwrap_or("Shot"),
                                        picture.as_ref(),
                                        draw_rect,
                                        body.hovered() || left.hovered() || right.hovered(),
                                        selected,
                                        dragging,
                                        clip,
                                        pixels_per_frame,
                                    );
                                }
                                (
                                    ClipContent::Media
                                    | ClipContent::SampleAudio(_)
                                    | ClipContent::Freeze(_),
                                    None,
                                ) => {}
                            }
                            if let Some(transition) = &clip.transition_in {
                                paint_transition_glyph(
                                    &painter,
                                    draw_rect,
                                    transition,
                                    pixels_per_frame,
                                );
                            }
                            if (clip.content.is_media() || shows_shot)
                                && clip.speed_percent != 100
                                && clip.time_remap.is_none()
                            {
                                paint_speed_badge(&painter, draw_rect, clip.speed_percent);
                            }
                            if let Some(span) =
                                speed_ramps::speed_span(&document, clip).filter(|_| !show_speed)
                            {
                                paint_clip_badge(&painter, draw_rect, span);
                            }
                            crate::track_matte_ui::paint_clip_badge(
                                &painter, &document, clip, draw_rect,
                            );
                            crate::parent_ui::paint_clip_badge(&painter, &placed, clip, draw_rect);
                            if let Some(band) = envelope_kind
                                .filter(|_| envelope_shown)
                                .and_then(|kind| envelope_band_rect(draw_rect, kind))
                            {
                                paint_clip_envelope(
                                    &painter,
                                    band,
                                    duration,
                                    envelope_curve.map_or(&[], |curve| &curve.keyframes),
                                    clip.audio_gain_tenth_db,
                                    selected,
                                );
                            }
                            // MO1 R23: the lane paints from `draw_rect` (the
                            // drag delta), the dim wash last so a disabled
                            // clip dims its diamonds too.
                            if matches!(track.kind, TrackKind::Video) {
                                let diamonds = key_lane_diamonds(clip, duration);
                                if !diamonds.is_empty() {
                                    let strip = key_lane_strip(draw_rect);
                                    // N5 K4: the clicked diamond keeps its ring.
                                    let focused = ui
                                        .data(|data| {
                                            data.get_temp::<(ClipId, TimeCode)>(egui::Id::new(
                                                KEYFRAME_FOCUS_MEMORY_ID,
                                            ))
                                        })
                                        .filter(|(id, _)| *id == clip.id)
                                        .and_then(|(_, frame)| {
                                            diamonds.iter().position(|diamond| *diamond == frame.0)
                                        });
                                    paint_key_lane(
                                        &painter,
                                        &key_lane_points(
                                            strip,
                                            draw_rect.left(),
                                            &diamonds,
                                            pixels_per_frame,
                                        ),
                                        selected,
                                        focused,
                                    );
                                }
                            }
                            if matches!(track.kind, TrackKind::Video)
                                && let Some(effect) =
                                    clip.effects.iter().find(|effect| effect.name == "opacity")
                                && envelope_shown
                                && let Some(band) = opacity_band_rect(draw_rect)
                            {
                                paint_opacity_band(
                                    &painter,
                                    band,
                                    duration,
                                    effect
                                        .keyframes
                                        .get("percent")
                                        .map_or(&[], |curve| &curve.keyframes),
                                    effect
                                        .parameters
                                        .get("percent")
                                        .and_then(|value| match value {
                                            ParamValue::Integer(value) => Some(*value),
                                            ParamValue::Boolean(_) | ParamValue::Text(_) => None,
                                        })
                                        .unwrap_or(100),
                                    selected,
                                );
                            }
                            if let Some(wash) = disabled_clip_wash(clip.enabled) {
                                painter.rect_filled(draw_rect, radius::SM, wash);
                            }
                            if show_speed {
                                let lane = speed_ramps::Lane {
                                    document: &document,
                                    revision,
                                    rect: draw_rect,
                                    pixels_per_frame,
                                    busy: drag.held.is_some(),
                                };
                                let edit = speed_ramps::show(
                                    ui, &painter, &lane, clip, selected, frame_at,
                                );
                                match edit {
                                    Some(Ok(operations)) => {
                                        pending_operations = Some(operations);
                                    }
                                    Some(Err(error)) => refused_speed = Some((clip.id, error)),
                                    None => {}
                                }
                            }
                        }
                    }

                    for marker in document
                        .markers
                        .iter()
                        .filter(|marker| !is_internal_marker(marker))
                    {
                        let x = rect.left() + marker.position.0 as f32 * pixels_per_frame;
                        let marker_rect = egui::Rect::from_center_size(
                            egui::pos2(x + 3.0, rect.top() + size::RULER_HEIGHT / 2.0),
                            egui::vec2(14.0, size::RULER_HEIGHT),
                        );
                        let response = ui
                            .interact(
                                marker_rect,
                                ui.make_persistent_id(("timeline-marker", marker.id.0)),
                                egui::Sense::click_and_drag(),
                            )
                            .on_hover_cursor(egui::CursorIcon::ResizeHorizontal)
                            .on_hover_text(&marker.label);
                        marker_pointer_interaction |=
                            response.hovered() || response.dragged() || response.drag_stopped();
                        if response.drag_started_by(egui::PointerButton::Primary) {
                            drag::start(
                                ui,
                                DragTarget::Marker(marker.id),
                                BTreeSet::new(),
                                frame_at,
                            );
                        }
                        if response.clicked()
                            || response.drag_started()
                            || response.secondary_clicked()
                        {
                            selection = Selection::Marker(marker.id);
                        }
                        if response.secondary_clicked() {
                            pending_operations =
                                Some(vec![Operation::RemoveMarker { marker: marker.id }]);
                        }
                        paint_project_marker(
                            &painter,
                            rect,
                            marker.position.0,
                            marker.color_token,
                            selection == Selection::Marker(marker.id),
                            drag.held == Some(DragTarget::Marker(marker.id)),
                            pixels_per_frame,
                        );
                    }

                    if let Some(review) = &self.edit_loop {
                        review.paint_ruler(&painter, rect, |at| {
                            rect.left() + at.0 as f32 * pixels_per_frame
                        });
                    }
                    let playhead_x = rect.left() + playhead_position.0 as f32 * pixels_per_frame;
                    if painter.clip_rect().x_range().contains(playhead_x) {
                        paint_playhead(&painter, panel_clip, rect, playhead_x);
                    }
                    let playhead_response = ui
                        .interact(
                            egui::Rect::from_center_size(
                                egui::pos2(playhead_x, rect.top() + size::RULER_HEIGHT / 2.0),
                                egui::vec2(14.0, size::RULER_HEIGHT),
                            ),
                            ui.make_persistent_id("timeline-playhead"),
                            egui::Sense::click_and_drag(),
                        )
                        .on_hover_cursor(egui::CursorIcon::ResizeHorizontal)
                        .on_hover_text("Drag playhead");
                    if playhead_response.drag_started() {
                        scrub_started = true;
                    }
                    if (playhead_response.dragged() || playhead_response.drag_stopped())
                        && let Some(pointer) = playhead_response.interact_pointer_pos()
                    {
                        let raw = ((pointer.x - rect.left()) / pixels_per_frame).round() as i64;
                        let candidates = clip_bounds
                            .iter()
                            .flat_map(|bounds| [bounds.start, bounds.end])
                            .chain(
                                document
                                    .markers
                                    .iter()
                                    .filter(|marker| !is_internal_marker(marker))
                                    .map(|marker| marker.position.0),
                            )
                            .collect::<Vec<_>>();
                        let (snapped, guide) = if snapping_disabled {
                            (raw.max(0), None)
                        } else {
                            nearest_snap(raw.max(0), &candidates, pixels_per_frame)
                        };
                        seek = Some(TimeCode(snapped));
                        snap_guide = guide.or(snap_guide);
                    }
                    if playhead_response.drag_stopped() {
                        scrub_stopped = true;
                    }
                    if canvas_response.clicked()
                        && !clip_pointer_interaction
                        && !marker_pointer_interaction
                        && !playhead_response.hovered()
                        && let Some(pointer) = canvas_response.interact_pointer_pos()
                    {
                        let frame = ((pointer.x - rect.left()) / pixels_per_frame).round() as i64;
                        seek = Some(TimeCode(frame.max(0)));
                        scrub_stopped = true;
                        // Empty lane space lets go of the selection. The ruler
                        // only moves the playhead.
                        if pointer.y >= rect.top() + size::RULER_HEIGHT {
                            selection = Selection::Empty;
                        }
                    }

                    if let Some(boxing) = boxing {
                        painter.rect(
                            boxing.rect,
                            radius::NONE,
                            color::ACCENT_WASH,
                            egui::Stroke::new(1.0, color::ACCENT_DIM_BORDER),
                            egui::StrokeKind::Inside,
                        );
                        if boxing.released {
                            selection = selection.boxed(&boxing.clips, adding);
                            selected_asset = selection
                                .main()
                                .and_then(|clip| document.clip(clip))
                                .filter(|clip| clip.content.references_asset())
                                .map(|clip| clip.asset);
                        }
                    }

                    if let Some(ghost) = drag.refused
                        && let Some(lane) = lanes.iter().position(|track| {
                            document.tracks.get(*track).map(|track| track.id) == Some(ghost.track)
                        })
                    {
                        paint_refused_drop(
                            &painter,
                            egui::Rect::from_min_size(
                                egui::pos2(
                                    rect.left() + ghost.start as f32 * pixels_per_frame,
                                    lane_top(lane) + space::ONE,
                                ),
                                egui::vec2(
                                    (ghost.duration as f32 * pixels_per_frame)
                                        .max(MINIMUM_CLIP_WIDTH),
                                    track_height - space::TWO,
                                ),
                            ),
                        );
                    }
                    let readout = drag.readout.clone();
                    if drag.commit.is_some() || drag.notice.is_some() {
                        finished_drag = Some(drag);
                    }

                    if let Some(guide) = snap_guide {
                        let x = rect.left() + guide as f32 * pixels_per_frame;
                        painter.line_segment(
                            [egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())],
                            egui::Stroke::new(1.0, color::ACCENT),
                        );
                        painter.add(egui::Shape::convex_polygon(
                            vec![
                                egui::pos2(x, rect.top() + size::RULER_HEIGHT - 7.0),
                                egui::pos2(x + 4.0, rect.top() + size::RULER_HEIGHT - 3.0),
                                egui::pos2(x, rect.top() + size::RULER_HEIGHT + 1.0),
                                egui::pos2(x - 4.0, rect.top() + size::RULER_HEIGHT - 3.0),
                            ],
                            color::ACCENT,
                            egui::Stroke::NONE,
                        ));
                    }
                    if let Some(readout) = &readout
                        && let Some(lane) = lanes.iter().position(|track| {
                            document.tracks.get(*track).map(|track| track.id) == Some(readout.track)
                        })
                    {
                        paint_trim_readout(
                            &painter,
                            egui::Rect::from_min_size(
                                egui::pos2(rect.left(), lane_top(lane)),
                                egui::vec2(rect.width(), track_height),
                            ),
                            rect.left() + readout.frame as f32 * pixels_per_frame,
                            readout,
                        );
                    }
                    self.model_drop(ui, rect, pixels_per_frame);
                });
            if (output.state.offset.x - animated_scroll).abs() > 0.5 {
                scroll_target = output.state.offset.x;
            }
        });

        ui.data_mut(|data| {
            let id = egui::Id::new(ENVELOPE_DRAG_MEMORY_ID);
            match envelope_drag {
                Some(drag) => {
                    data.insert_temp(id, drag);
                }
                None => data.remove::<EnvelopeDrag>(id),
            }
        });
        ui.data_mut(|data| {
            let id = egui::Id::new(OPACITY_DRAG_MEMORY_ID);
            match opacity_drag {
                Some(drag) => {
                    data.insert_temp(id, drag);
                }
                None => data.remove::<OpacityDrag>(id),
            }
        });
        if let Some((clip, error)) = refused_speed {
            self.note_label(
                LabelIncident::Operations,
                IncidentSubject::Clip(clip),
                error,
            );
        }
        if let Some(operations) = pending_operations {
            self.send_operations(operations);
        }
        if let Some(drag) = finished_drag {
            self.finish_timeline_drag(drag);
        }
        self.submit_inspector_edits(envelope_edits);
        if seek.is_some() || scrub_started {
            self.edit_loop = None;
        }
        if scrub_started {
            self.resume_after_scrub = self.playing || self.pending_resume.take().is_some();
            self.qc_mask.set_scrubbing(true);
            if self.playing {
                self.playback.pause();
            }
        }
        if let Some(position) = seek {
            let maximum = self.focused().view().duration.0.saturating_sub(1).max(0);
            playhead_position = TimeCode(position.0.clamp(0, maximum));
            self.playback.request_frame(playhead_position);
        }
        if scrub_stopped {
            self.release_scrub(playhead_position);
        }
        let session = &mut self.projects[project_index];
        let previous_selected_asset = session.selected_asset;
        session.position = playhead_position;
        session.selection = selection;
        session.selected_asset = selected_asset;
        if previous_selected_asset != selected_asset {
            if let Some(asset_id) = selected_asset {
                session.selected_asset = None;
                session.cue_source_asset(asset_id);
            } else {
                session.reconcile_source_state();
            }
        }
        session.title_text_focus = title_text_focus;
        session.timeline_scroll_target = scroll_target;
        session.envelope_hover = envelope_hover;
        session.key_lane_hover = key_lane_hover;
    }
}

/// A selection box being drawn.
struct Boxing {
    rect: egui::Rect,
    clips: Vec<ClipId>,
    released: bool,
}

/// Follow a box drawn from empty lane space. `inside` gives the clips within a
/// span of frames and a range of heights below the top of the timeline.
fn select_box(
    ui: &egui::Ui,
    canvas: &egui::Response,
    rect: egui::Rect,
    frame_at: impl Fn(f32) -> f64,
    inside: impl Fn(std::ops::Range<f64>, egui::Rangef) -> Vec<ClipId>,
) -> Option<Boxing> {
    let id = egui::Id::new(SELECT_BOX_MEMORY_ID);
    if canvas.drag_started_by(egui::PointerButton::Primary)
        && let Some(from) = ui.input(|input| input.pointer.press_origin())
        // The ruler belongs to the playhead.
        && from.y >= rect.top() + size::RULER_HEIGHT
    {
        let start = SelectBox {
            frame: frame_at(from.x),
            y: from.y - rect.top(),
        };
        ui.data_mut(|data| data.insert_temp(id, start));
    }
    let start = ui.data(|data| data.get_temp::<SelectBox>(id))?;
    let released = !ui.input(|input| input.pointer.primary_down());
    let cancelled =
        ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    if released || cancelled {
        ui.data_mut(|data| data.remove::<SelectBox>(id));
    }
    let to = ui.input(|input| input.pointer.interact_pos())?;
    if cancelled {
        return None;
    }
    let frame = frame_at(to.x);
    let y = (to.y - rect.top()).max(size::RULER_HEIGHT);
    // Where the start is on screen now, by the scale `frame_at` uses.
    #[allow(clippy::cast_possible_truncation)]
    let from_x = {
        let per_frame = 1.0 / (frame_at(rect.left() + 1.0) - frame_at(rect.left()));
        rect.left() + (start.frame * per_frame) as f32
    };
    Some(Boxing {
        rect: egui::Rect::from_two_pos(
            egui::pos2(from_x, rect.top() + start.y),
            egui::pos2(to.x, rect.top() + y),
        ),
        clips: inside(
            start.frame.min(frame)..start.frame.max(frame),
            egui::Rangef::new(start.y.min(y), start.y.max(y)),
        ),
        released,
    })
}

/// Let go of any drag. The next frame shows another timeline.
pub(crate) fn forget_gestures(ctx: &egui::Context) {
    drag::forget(ctx);
    ctx.data_mut(|data| {
        data.remove::<EnvelopeDrag>(egui::Id::new(ENVELOPE_DRAG_MEMORY_ID));
        data.remove::<OpacityDrag>(egui::Id::new(OPACITY_DRAG_MEMORY_ID));
        data.remove::<SelectBox>(egui::Id::new(SELECT_BOX_MEMORY_ID));
    });
}

/// The zoom that shows the whole project, at most `MAXIMUM_ZOOM`.
#[allow(clippy::cast_precision_loss)]
fn fit_zoom(available_width: f32, duration: TimeCode) -> f32 {
    let width = (available_width - TRACK_LABEL_WIDTH - space::EIGHT).max(240.0);
    (width / duration.0.max(1) as f32).min(MAXIMUM_ZOOM)
}

/// A trim handle's width. A thin clip keeps at least half its width to grab.
fn edge_handle_width(clip_width: f32) -> f32 {
    EDGE_HANDLE_WIDTH.min(clip_width / 4.0)
}

pub(crate) fn lane_caption(track: &kinewright_core::Track, index: usize) -> (String, Icon) {
    let (label, icon) = track_caption_and_icon(track.kind, index);
    (track.name.clone().unwrap_or(label), icon)
}

/// Track indices from the top lane down: video with the topmost layer first,
/// then audio in document order.
///
/// A later video track is drawn over an earlier one in the picture, so it sits
/// above it here too.
fn lane_order(document: &Document) -> Vec<usize> {
    let of = |kind| {
        document
            .tracks
            .iter()
            .enumerate()
            .filter(move |(_, track)| track.kind == kind)
            .map(|(index, _)| index)
    };
    let mut lanes = of(TrackKind::Video).collect::<Vec<_>>();
    lanes.reverse();
    lanes.extend(of(TrackKind::Audio));
    lanes
}

fn trim_readout_rect(inside: egui::Rect, lane: egui::Rect, x: f32, size: egui::Vec2) -> egui::Rect {
    let y = [
        lane.top() - space::HALF - size.y,
        lane.bottom() + space::HALF,
    ]
    .into_iter()
    .find(|y| *y >= inside.top() && *y + size.y <= inside.bottom())
    .unwrap_or(lane.top() + space::HALF);
    let min = egui::pos2(
        (x + space::ONE)
            .min(inside.right() - size.x)
            .max(inside.left()),
        y.min(inside.bottom() - size.y).max(inside.top()),
    );
    egui::Rect::from_min_size(min, size)
}

fn paint_trim_readout(painter: &egui::Painter, lane: egui::Rect, x: f32, readout: &drag::Readout) {
    let inside = painter.clip_rect().shrink(space::ONE);
    let pad = egui::vec2(space::TWO, space::ONE);
    let wrap = (inside.width() - pad.x * 2.0).max(space::EIGHT);
    let caption = |text: &str, font, color| painter.layout(text.to_owned(), font, color, wrap);
    let text = caption(
        &readout.text,
        egui::FontId::monospace(type_size::CAPTION),
        color::TEXT_PRIMARY,
    );
    let reason = readout.refusal.as_deref().map(|reason| {
        caption(
            reason,
            egui::FontId::proportional(type_size::CAPTION),
            color::STATUS_DANGER,
        )
    });
    let text_height = text.size().y;
    let inner = egui::vec2(
        text.size()
            .x
            .max(reason.as_ref().map_or(0.0, |reason| reason.size().x)),
        text_height
            + reason
                .as_ref()
                .map_or(0.0, |reason| space::HALF + reason.size().y),
    );
    let size = inner + pad * 2.0;
    let frame = trim_readout_rect(inside, lane, x, size);
    let min = frame.min;
    let edge = if reason.is_some() {
        color::STATUS_DANGER
    } else {
        color::BORDER_STRONG
    };
    painter.rect(
        frame,
        radius::SM,
        color::SURFACE_RAISED,
        egui::Stroke::new(1.0, edge),
        egui::StrokeKind::Inside,
    );
    painter.galley(min + pad, text, color::TEXT_PRIMARY);
    if let Some(reason) = reason {
        painter.galley(
            min + pad + egui::vec2(0.0, text_height + space::HALF),
            reason,
            color::STATUS_DANGER,
        );
    }
    #[cfg(test)]
    crate::mixer_ui::record_keyed_rect(
        &format!(
            "timeline_trim_readout:{}\n{}",
            readout.text,
            readout.refusal.as_deref().unwrap_or_default()
        ),
        0,
        frame,
    );
}

/// Where a clip would land if the drop were allowed.
fn paint_refused_drop(painter: &egui::Painter, rect: egui::Rect) {
    painter.rect_filled(rect, radius::SM, color::STATUS_DANGER.gamma_multiply(0.24));
    painter.rect_stroke(
        rect,
        radius::SM,
        egui::Stroke::new(1.0, color::STATUS_DANGER),
        egui::StrokeKind::Inside,
    );
}

const MEDIA_LABEL_HEIGHT: f32 = 18.0;

#[derive(Clone, Copy)]
struct LaneColor {
    ink: egui::Color32,
    deep: egui::Color32,
}

const PICTURE: LaneColor = LaneColor {
    ink: egui::Color32::from_rgb(0x70, 0xDB, 0xFE),
    deep: egui::Color32::from_rgb(0x03, 0x95, 0xB7),
};
const SOUND: LaneColor = LaneColor {
    ink: egui::Color32::from_rgb(0x6F, 0xE2, 0xCD),
    deep: egui::Color32::from_rgb(0x03, 0x9C, 0x89),
};
const MOTION: LaneColor = LaneColor {
    ink: egui::Color32::from_rgb(0xFE, 0xAD, 0xDF),
    deep: egui::Color32::from_rgb(0xC1, 0x5D, 0x9F),
};

fn lane_color(kind: TrackKind) -> LaneColor {
    match kind {
        TrackKind::Video => PICTURE,
        TrackKind::Audio => SOUND,
    }
}

// Track indices are small and intentionally projected into egui's f32 coordinate space.
#[allow(clippy::cast_precision_loss)]
fn paint_track_labels(
    ui: &mut egui::Ui,
    document: &kinewright_core::Document,
    total_height: f32,
    track_height: f32,
) -> Option<Vec<Operation>> {
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(TRACK_LABEL_WIDTH, total_height),
        egui::Sense::hover(),
    );
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, radius::NONE, color::PANEL);
    theme::paint_caps(
        &painter,
        egui::pos2(
            rect.left() + space::TWO,
            rect.top() + size::RULER_HEIGHT / 2.0,
        ),
        egui::Align2::LEFT_CENTER,
        "TRACKS",
        color::TEXT_MUTED,
    );
    let mut pending_operations = add_track_menu(ui, &painter, rect, document);
    for (lane_index, index) in lane_order(document).into_iter().enumerate() {
        let track = &document.tracks[index];
        let top = rect.top() + size::RULER_HEIGHT + lane_index as f32 * track_height;
        let lane = egui::Rect::from_min_size(
            egui::pos2(rect.left(), top),
            egui::vec2(rect.width(), track_height),
        );
        let header = ui.interact(
            lane,
            ui.make_persistent_id(("track-header", track.id.0)),
            egui::Sense::click(),
        );
        crate::mixer_ui::record_keyed_rect("timeline_track", track.id.0, lane);
        header.context_menu(|ui| {
            if let Some(operations) = track_header_items(ui, document, track) {
                pending_operations = Some(operations);
            }
        });
        painter.rect_filled(lane, radius::NONE, color::PANEL);
        painter.line_segment(
            [lane.left_bottom(), lane.right_bottom()],
            egui::Stroke::new(1.0, color::BORDER_SUBTLE),
        );
        let (label, icon) = lane_caption(track, index);
        let left = lane.left() + space::TWO;
        let width = mix_toggle_column_x(lane) - left - space::ONE;
        let mut job = egui::text::LayoutJob::simple(
            label.clone(),
            egui::FontId::new(type_size::CAPTION, egui::FontFamily::Proportional),
            color::TEXT_PRIMARY,
            width,
        );
        job.wrap.max_rows = 1;
        let galley = painter.layout_job(job);
        let top_left = egui::pos2(left, lane.center().y - 8.0 - galley.size().y / 2.0);
        if galley.elided {
            ui.interact(
                egui::Rect::from_min_size(top_left, galley.size()),
                ui.make_persistent_id(("track-caption", track.id)),
                egui::Sense::hover(),
            )
            .on_hover_text(label);
        }
        painter.galley(top_left, galley, color::TEXT_PRIMARY);
        let icon_rect = egui::Rect::from_min_size(
            egui::pos2(lane.left() + space::TWO, lane.center().y + 2.0),
            egui::vec2(size::ICON_SM, size::ICON_SM),
        );
        icon.image(size::ICON_SM)
            .tint(lane_color(track.kind).ink)
            .paint_at(ui, icon_rect);
        crate::track_matte_ui::paint_track_mark(ui, document, track, icon_rect);

        if let Some(operation) = paint_mix_toggles(ui, &painter, lane, document, track) {
            pending_operations = Some(vec![operation]);
        }
        if let Some(operation) = paint_sync_lock_toggle(ui, &painter, lane, track) {
            pending_operations = Some(vec![operation]);
        }
    }
    pending_operations
}

/// The `+` in the header corner above the track names.
fn add_track_menu(
    ui: &mut egui::Ui,
    painter: &egui::Painter,
    rect: egui::Rect,
    document: &Document,
) -> Option<Vec<Operation>> {
    let mut chosen = None;
    let add_track = ui
        .interact(
            egui::Rect::from_min_size(
                egui::pos2(rect.right() - size::ICON_BUTTON, rect.top()),
                egui::vec2(size::ICON_BUTTON, size::RULER_HEIGHT),
            ),
            ui.make_persistent_id("timeline-add-track"),
            egui::Sense::click(),
        )
        .on_hover_text("Add a track");
    crate::mixer_ui::record_strip_rect("timeline_add_track", add_track.rect);
    painter.text(
        add_track.rect.center(),
        egui::Align2::CENTER_CENTER,
        "+",
        egui::FontId::new(type_size::TIMECODE, egui::FontFamily::Proportional),
        if add_track.hovered() {
            color::TEXT_PRIMARY
        } else {
            color::TEXT_MUTED
        },
    );
    egui::Popup::menu(&add_track).show(|ui| {
        if let Some(operations) = add_track_items(ui, document) {
            chosen = Some(operations);
        }
    });
    chosen
}

/// A track header's context menu: add a track, or delete this one.
fn track_header_items(
    ui: &mut egui::Ui,
    document: &Document,
    track: &kinewright_core::Track,
) -> Option<Vec<Operation>> {
    let mut chosen = add_track_items(ui, document);
    ui.separator();
    let label = match track.clips.len() {
        0 => "Delete track".to_owned(),
        1 => "Delete track and its clip".to_owned(),
        count => format!("Delete track and its {count} clips"),
    };
    if ui
        .add_enabled(document.tracks.len() > 1, egui::Button::new(label))
        .clicked()
    {
        chosen = Some(vec![Operation::RemoveTrack { track: track.id }]);
        ui.close();
    }
    chosen
}

/// The two "add track" menu items. A new track goes after the others, which
/// puts a video track on top of the picture.
fn add_track_items(ui: &mut egui::Ui, document: &Document) -> Option<Vec<Operation>> {
    let mut chosen = None;
    for (label, kind) in [
        ("Add video track", TrackKind::Video),
        ("Add audio track", TrackKind::Audio),
    ] {
        let id = document.next_track_id().ok();
        let item = ui.add_enabled(id.is_some(), egui::Button::new(label));
        crate::mixer_ui::record_strip_rect(label, item.rect);
        if item.clicked()
            && let Some(id) = id
        {
            chosen = Some(vec![Operation::AddTrack {
                track: empty_track(id, kind),
            }]);
            ui.close();
        }
    }
    chosen
}

pub(crate) const fn empty_track(id: TrackId, kind: TrackKind) -> kinewright_core::Track {
    kinewright_core::Track {
        id,
        kind,
        name: None,
        sync_lock: true,
        clips: Vec::new(),
    }
}

/// The track header's mute and solo toggles (AU1 §5.2).
///
/// The column sits between the caption and the sync-lock button; the two 14 px
/// squares are stacked and centred on the lane. Each returns the whole mix
/// state with one flag flipped, so a click is one idempotent operation and one
/// undo entry.
fn paint_mix_toggles(
    ui: &mut egui::Ui,
    painter: &egui::Painter,
    lane: egui::Rect,
    document: &kinewright_core::Document,
    track: &kinewright_core::Track,
) -> Option<Operation> {
    const TOGGLE: f32 = size::ICON_SM;
    let mix = document.track_mix(track.id);
    let column_x = mix_toggle_column_x(lane);
    let top = lane.center().y - TOGGLE - space::ONE / 2.0;
    let mut pending = None;
    for (offset, toggle, id) in [
        (0.0, MixToggle::Mute, "track-mute"),
        (TOGGLE + space::ONE, MixToggle::Solo, "track-solo"),
    ] {
        let rect = egui::Rect::from_min_size(
            egui::pos2(column_x, top + offset),
            egui::vec2(TOGGLE, TOGGLE),
        );
        let response = ui
            .interact(
                rect,
                ui.make_persistent_id((id, track.id.0)),
                egui::Sense::click(),
            )
            .on_hover_text(toggle.tooltip());
        paint_mix_toggle(painter, rect, toggle, toggle.is_on(&mix));
        if response.clicked() {
            pending = Some(track_mix_toggle_operation(&mix, toggle));
        }
    }
    pending
}

/// The left edge of the track header's mute/solo column (AU1 §5.2).
///
/// The column is inset from the lane's right edge by the sync-lock button and
/// the rhythm on either side of it, so the caption keeps the rest of the
/// label strip. The test asserts the resulting numbers, so changing this
/// expression fails it.
fn mix_toggle_column_x(lane: egui::Rect) -> f32 {
    lane.right() - space::TWO - size::ICON_BUTTON - space::TWO - size::ICON_SM
}

fn paint_sync_lock_toggle(
    ui: &mut egui::Ui,
    painter: &egui::Painter,
    lane: egui::Rect,
    track: &kinewright_core::Track,
) -> Option<Operation> {
    let toggle_rect = egui::Rect::from_center_size(
        egui::pos2(
            lane.right() - space::TWO - size::ICON_BUTTON / 2.0,
            lane.center().y,
        ),
        egui::vec2(size::ICON_BUTTON, size::TIMELINE_TOOLBAR_HEIGHT),
    );
    let tooltip = if track.sync_lock {
        "Sync lock on: ripple edits on other tracks shift this track to preserve sync"
    } else {
        "Sync lock off: this track runs free and stays put during ripple edits on other tracks"
    };
    let response = ui
        .interact(
            toggle_rect,
            ui.make_persistent_id(("track-sync-lock", track.id.0)),
            egui::Sense::click(),
        )
        .on_hover_text(tooltip);
    let lock_icon = if track.sync_lock {
        Icon::Lock
    } else {
        Icon::Unlock
    };
    let lock_color = if track.sync_lock {
        color::TEXT_MUTED
    } else {
        color::STATUS_WARNING
    };
    if response.hovered() || !track.sync_lock {
        painter.rect_filled(toggle_rect, radius::SM, color::SURFACE_RAISED);
    }
    let lock_offset = if track.sync_lock {
        0.0
    } else {
        space::ONE_HALF
    };
    let lock_rect = egui::Rect::from_center_size(
        egui::pos2(toggle_rect.center().x, toggle_rect.center().y + lock_offset),
        egui::vec2(size::ICON_SM, size::ICON_SM),
    );
    lock_icon
        .image(size::ICON_SM)
        .tint(lock_color)
        .paint_at(ui, lock_rect);
    if !track.sync_lock {
        theme::paint_caps(
            painter,
            egui::pos2(toggle_rect.center().x, toggle_rect.top() + space::ONE_HALF),
            egui::Align2::CENTER_CENTER,
            "FREE",
            color::STATUS_WARNING,
        );
    }
    response.clicked().then_some(Operation::SetTrackSyncLock {
        track: track.id,
        locked: !track.sync_lock,
    })
}

fn paint_playhead(painter: &egui::Painter, panel_clip: egui::Rect, rect: egui::Rect, x: f32) {
    let mut painter = painter.clone();
    let bounds = painter.clip_rect().expand2(egui::vec2(space::TWO, 0.0));
    painter.set_clip_rect(panel_clip.intersect(bounds));
    let edge = egui::Color32::from_black_alpha(217);
    let top = rect.top() + size::RULER_HEIGHT - space::HALF - space::THREE;
    let line = [egui::pos2(x, top + 8.0), egui::pos2(x, rect.bottom())];
    painter.line_segment(line, egui::Stroke::new(3.5, edge));
    painter.line_segment(line, egui::Stroke::new(2.0, po0::TEXT));
    painter.add(egui::Shape::convex_polygon(
        vec![
            egui::pos2(x - 6.0, top),
            egui::pos2(x + 6.0, top),
            egui::pos2(x + 6.0, top + 7.0),
            egui::pos2(x, top + 12.0),
            egui::pos2(x - 6.0, top + 7.0),
        ],
        po0::TEXT,
        egui::Stroke::new(0.75, edge),
    ));
}

// Ruler bounds intentionally convert between exact frames and f32 viewport pixels.
#[allow(
    clippy::too_many_arguments,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation
)]
fn paint_ruler(
    painter: &egui::Painter,
    rect: egui::Rect,
    clip_rect: egui::Rect,
    pixels_per_frame: f32,
    fps: Rational,
    content_frames: i64,
    major_tick: i64,
    minor_tick: i64,
) {
    let ruler = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width(), size::RULER_HEIGHT));
    painter.rect_filled(ruler, radius::NONE, color::PANEL);
    painter.line_segment(
        [ruler.left_bottom(), ruler.right_bottom()],
        egui::Stroke::new(1.0, color::BORDER_STRONG),
    );
    let visible_start =
        (((clip_rect.left() - rect.left()) / pixels_per_frame).floor() as i64).max(0);
    let visible_end =
        (((clip_rect.right() - rect.left()) / pixels_per_frame).ceil() as i64).min(content_frames);
    let visible = ruler.intersect(clip_rect);
    let mut frame = visible_start - visible_start.rem_euclid(minor_tick);
    while frame <= visible_end {
        let x = rect.left() + frame as f32 * pixels_per_frame;
        let major = frame.rem_euclid(major_tick) == 0;
        painter.line_segment(
            [
                egui::pos2(x, ruler.bottom()),
                egui::pos2(x, ruler.bottom() - if major { 7.0 } else { 3.0 }),
            ],
            egui::Stroke::new(
                1.0,
                if major {
                    color::TEXT_SECONDARY
                } else {
                    color::BORDER_STRONG
                },
            ),
        );
        if major && x >= visible.left() {
            let label = painter.layout_no_wrap(
                format_timecode(TimeCode(frame), fps),
                theme::ruler_font(),
                color::TEXT_SECONDARY,
            );
            let at = egui::pos2(x + space::TWO, ruler.top() + space::HALF);
            let crowded = major_tick as f32 * pixels_per_frame < label.size().x + space::FOUR;
            if at.x + label.size().x <= visible.right()
                && (!crowded || (frame / major_tick) % 2 == 0)
            {
                painter.galley(at, label, color::TEXT_SECONDARY);
            }
        }
        frame = frame.saturating_add(minor_tick);
    }
}

// Marker frame positions intentionally project into the ruler's f32 pixel space.
#[allow(clippy::cast_precision_loss)]
fn paint_project_marker(
    painter: &egui::Painter,
    timeline_rect: egui::Rect,
    position: i64,
    color_token: u8,
    selected: bool,
    dragging: bool,
    pixels_per_frame: f32,
) {
    let x = timeline_rect.left() + position as f32 * pixels_per_frame;
    let token_color = match color_token {
        1 => color::STATUS_SUCCESS,
        2 => color::STATUS_WARNING,
        3 => color::STATUS_DANGER,
        _ => color::ACCENT,
    };
    let marker_color = token_color;
    let top = timeline_rect.top() + size::RULER_HEIGHT - space::HALF - space::TWO;
    painter.line_segment(
        [
            egui::pos2(x, top),
            egui::pos2(x, timeline_rect.top() + size::RULER_HEIGHT - space::HALF),
        ],
        egui::Stroke::new(if selected || dragging { 2.0 } else { 1.5 }, marker_color),
    );
    painter.add(egui::Shape::convex_polygon(
        vec![
            egui::pos2(x, top),
            egui::pos2(x + 10.0, top + 4.0),
            egui::pos2(x, top + 8.0),
        ],
        if dragging {
            color::SURFACE_ACTIVE
        } else {
            marker_color
        },
        egui::Stroke::new(if selected { 1.0 } else { 0.0 }, color::ACCENT_DIM_BORDER),
    ));
}

// One clip paint pass keeps its layered drawing order explicit and reviewable.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn paint_clip(
    painter: &egui::Painter,
    track: TrackKind,
    app: &mut KinewrightApp,
    media: &dyn Analysis,
    asset: &MediaAsset,
    clip: &Clip,
    rect: egui::Rect,
    hovered: bool,
    selected: bool,
    dragging: bool,
    pixels_per_frame: f32,
    project_duration: TimeCode,
    project_fps: Rational,
) {
    let shown = speed_ramps::Shown::of(clip);
    let clip_bounds = painter.clip_rect();
    let lane = lane_color(track);
    let has_picture =
        track == TrackKind::Video && matches!(asset.kind, MediaKind::Video | MediaKind::AudioVideo);
    painter.rect_filled(rect, radius::SM, po0::WELL.lerp_to_gamma(lane.deep, 0.26));
    if has_picture {
        paint_filmstrip(painter, rect, |ratio| {
            app.visual_cache
                .thumbnail(media, asset, shown.frame(ratio), THUMBNAIL_WIDTH)
                .map(|texture| (texture.id(), texture.aspect_ratio()))
        });
    }
    if rect.intersects(clip_bounds)
        && let Some(waveform_rect) = envelope_band_rect(rect, band_kind(track, clip, asset))
    {
        if has_picture {
            let scrim = po0::WELL.lerp_to_gamma(SOUND.deep, 0.26);
            painter.rect_filled(
                sound_over_picture(rect),
                radius::XS,
                scrim.gamma_multiply(0.84),
            );
        }
        if let Some(audio) = clip.sample_audio() {
            if let Some(peaks) = app.sample_peaks(painter.ctx(), media, asset, audio) {
                let per_pixel = f64::from(AUDIO_EDIT_RATE) * f64::from(project_fps.denominator())
                    / (f64::from(project_fps.numerator()) * f64::from(pixels_per_frame));
                let start = frame_to_samples(clip.timeline_start, AUDIO_EDIT_RATE, project_fps);
                let lead = audio.at.saturating_sub(start);
                let visible = rect.intersect(clip_bounds);
                let mut columns = waveform_rect;
                columns.min.x = columns.left().max(visible.left());
                columns.max.x = columns.right().min(visible.right());
                if columns.width() < 1.0 {
                    columns.min.x = (visible.center().x - 0.5).max(visible.left());
                    columns.max.x = (visible.center().x + 0.5).min(visible.right());
                }
                let source_at = |x: f32| {
                    if x >= rect.right() {
                        return audio.source.end;
                    }
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let samples = (f64::from(x - rect.left()) * per_pixel).floor() as u64;
                    audio
                        .source
                        .start
                        .saturating_add(samples.saturating_sub(lead))
                        .min(audio.source.end)
                };
                // Edge columns cover the visible margins so interior peaks stay on the ruler clock.
                let mut next = source_at(visible.left());
                paint_waveform(painter, clip_bounds, columns, selected, |x| {
                    let first = next;
                    let right = if x + 1.0 >= columns.right() {
                        visible.right()
                    } else {
                        x + 1.0
                    };
                    next = source_at(right);
                    peaks.peak(audio, first..next)
                });
            }
        } else if let Some(waveform) = app.visual_cache.waveform(media, asset)
            && !waveform.peaks.is_empty()
            && asset.duration.0 > 0
        {
            paint_waveform(painter, clip_bounds, waveform_rect, selected, |x| {
                let ratio =
                    ((x - waveform_rect.left()) / waveform_rect.width().max(1.0)).clamp(0.0, 1.0);
                let source_frame = shown.place(f64::from(ratio));
                let count = waveform.peaks.len();
                #[allow(
                    clippy::cast_precision_loss,
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss
                )]
                let index =
                    ((source_frame / asset.duration.0 as f64) * count as f64).floor() as usize;
                Some(waveform.peaks[index.min(count - 1)])
            });
        }
    }
    paint_transition_affordance(painter, rect, clip, pixels_per_frame);

    paint_media_label(
        painter,
        rect,
        lane,
        &asset.name,
        clip,
        Some((project_duration, project_fps)),
    );
    paint_derived_markers(painter, clip_bounds, media, asset, shown, rect);
    paint_clip_chrome(painter, rect, hovered, selected, dragging);
}

fn paint_clip_name(painter: &egui::Painter, rect: egui::Rect, name: &str, ink: egui::Color32) {
    if rect.width() < space::FOUR {
        return;
    }
    let mut job = egui::text::LayoutJob::simple(
        name.to_owned(),
        egui::FontId::proportional(type_size::CAPTION),
        ink,
        rect.width(),
    );
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let name = painter.layout_job(job);
    let at = egui::Align2::LEFT_CENTER.anchor_size(rect.left_center(), name.size());
    painter.galley(at.min, name, ink);
}

pub(crate) struct ClipLabels {
    name: egui::Rect,
    pub(crate) matte: Option<egui::Rect>,
    pub(crate) parent: Option<egui::Rect>,
}

pub(crate) fn clip_labels(painter: &egui::Painter, clip: &Clip, rect: egui::Rect) -> ClipLabels {
    let mut name = rect.intersect(painter.clip_rect());
    let room = name.width();
    let show_matte = clip.track_matte.is_some() && room >= 64.0;
    let show_parent = clip.parent_clip().is_some() && room >= if show_matte { 128.0 } else { 64.0 };
    let width = room / if show_matte && show_parent { 3.0 } else { 2.0 };
    let mut reserve = || {
        let mut badge = name;
        badge.min.x = name.right() - width;
        name.max.x = badge.left();
        badge
    };
    let matte = show_matte.then(&mut reserve);
    let parent = show_parent.then(reserve);
    ClipLabels {
        name,
        matte,
        parent,
    }
}

fn paint_media_label(
    painter: &egui::Painter,
    rect: egui::Rect,
    lane: LaneColor,
    name: &str,
    clip: &Clip,
    duration: Option<(TimeCode, Rational)>,
) {
    let strip = egui::Rect::from_min_max(
        rect.min,
        egui::pos2(rect.right(), rect.top() + MEDIA_LABEL_HEIGHT),
    );
    let corners = egui::CornerRadius {
        sw: 0,
        se: 0,
        ..radius::SM
    };
    painter.rect_filled(strip, corners, po0::WELL.lerp_to_gamma(lane.deep, 0.42));
    let mut room = clip_labels(painter, clip, strip)
        .name
        .shrink2(egui::vec2(space::TWO, 0.0));
    let detail = match duration {
        Some((frames, fps)) if room.width() >= 124.0 => {
            Some(painter.layout_no_wrap(format_timecode(frames, fps), theme::code_font(), lane.ink))
        }
        None => {
            let hold = painter.layout_job(theme::caps_label("HOLD", lane.ink));
            if room.width() < hold.size().x {
                room = room.expand2(egui::vec2(space::ONE, 0.0));
            }
            Some(hold)
        }
        _ => None,
    };
    if let Some(galley) = detail.filter(|galley| galley.size().x <= room.width()) {
        let at = egui::Align2::RIGHT_CENTER.anchor_size(room.right_center(), galley.size());
        room.max.x = at.left() - space::TWO;
        painter.galley(at.min, galley, lane.ink);
    }
    paint_clip_name(painter, room, name, po0::TEXT);
}

#[allow(clippy::too_many_arguments)]
fn paint_freeze_clip(
    painter: &egui::Painter,
    clip: &Clip,
    visual_cache: &mut VisualCache,
    media: &dyn Analysis,
    asset: &MediaAsset,
    source_frame: TimeCode,
    rect: egui::Rect,
    hovered: bool,
    selected: bool,
    dragging: bool,
    pixels_per_frame: f32,
) {
    painter.rect_filled(
        rect,
        radius::SM,
        po0::WELL.lerp_to_gamma(PICTURE.deep, 0.26),
    );
    if rect.intersects(painter.clip_rect())
        && let Some(texture) = visual_cache.thumbnail(media, asset, source_frame, THUMBNAIL_WIDTH)
    {
        let frame = (texture.id(), texture.aspect_ratio());
        paint_filmstrip(painter, rect, |_| Some(frame));
    }
    paint_transition_affordance(painter, rect, clip, pixels_per_frame);
    paint_media_label(painter, rect, PICTURE, &asset.name, clip, None);
    paint_clip_chrome(painter, rect, hovered, selected, dragging);
}

#[allow(clippy::too_many_arguments)]
fn paint_title_clip(
    painter: &egui::Painter,
    title: &Title,
    rect: egui::Rect,
    hovered: bool,
    selected: bool,
    dragging: bool,
    clip: &Clip,
    pixels_per_frame: f32,
) {
    painter.rect_filled(rect, radius::SM, po0::WELL.lerp_to_gamma(MOTION.deep, 0.42));
    paint_transition_affordance(painter, rect, clip, pixels_per_frame);
    let visible = clip_labels(painter, clip, rect).name;
    if visible.width() >= 18.0 {
        let mut label = visible.shrink2(egui::vec2(space::TWO, 0.0));
        let icon_center = (label.left() + space::TWO).min(visible.center().x);
        painter.text(
            egui::pos2(icon_center, visible.center().y),
            egui::Align2::CENTER_CENTER,
            "T",
            theme::semibold(type_size::HEADING),
            MOTION.ink,
        );
        label.min.x = icon_center + space::THREE;
        paint_clip_name(
            painter,
            label,
            title.text.lines().next().unwrap_or("Title"),
            po0::TEXT,
        );
    }
    paint_clip_chrome(painter, rect, hovered, selected, dragging);
}

/// MO2 R26: an adjustment or a shape (labelled wash) or a solid (its own colour).
fn paint_generated_clip(
    painter: &egui::Painter,
    document: &Document,
    clip: &Clip,
    rect: egui::Rect,
    hovered: bool,
    selected: bool,
    dragging: bool,
) {
    let raised = po0::WELL.lerp_to_gamma(MOTION.deep, 0.32);
    let (fill, label) = match &clip.content {
        ClipContent::Solid(_) if crate::parent_ui::is_controller(clip) => (raised, "Controller"),
        ClipContent::Solid(color) => (egui::Color32::from_rgb(color.r, color.g, color.b), "Solid"),
        ClipContent::Shape(kind) => (raised, kind.label()),
        ClipContent::Particles(preset) => (raised, preset.label()),
        ClipContent::Model(model) => (
            raised,
            document
                .model_asset(model.asset())
                .map_or("Model", |asset| asset.title.as_str()),
        ),
        _ => (raised, "Adjustment"),
    };
    painter.rect_filled(rect, radius::SM, fill);
    let text_color = if fill.intensity() > 0.5 {
        egui::Color32::BLACK
    } else {
        color::TEXT_PRIMARY
    };
    let label_rect = clip_labels(painter, clip, rect)
        .name
        .shrink2(egui::vec2(space::TWO + space::HALF, 0.0));
    paint_clip_name(painter, label_rect, label, text_color);
    paint_clip_chrome(painter, rect, hovered, selected, dragging);
}

/// A composite shot: its picture once at the front, then its name. The second
/// edge along the top makes it read as a stack rather than as footage.
#[allow(clippy::too_many_arguments)]
fn paint_shot_clip(
    painter: &egui::Painter,
    track: TrackKind,
    name: &str,
    picture: Option<&egui::TextureHandle>,
    rect: egui::Rect,
    hovered: bool,
    selected: bool,
    dragging: bool,
    clip: &Clip,
    pixels_per_frame: f32,
) {
    const STACK_EDGE: f32 = 4.0;
    const SHOT_NAME_ROOM: f32 = 48.0;
    let lane = lane_color(track);
    painter.rect_filled(rect, radius::SM, po0::WELL.lerp_to_gamma(lane.deep, 0.32));
    let painter = painter.with_clip_rect(rect);
    let front =
        egui::Rect::from_min_max(egui::pos2(rect.left(), rect.top() + STACK_EDGE), rect.max);
    let mut text_left = rect.left() + space::TWO;
    let picture = picture.map(|picture| {
        let [width, height] = picture.size();
        #[allow(clippy::cast_precision_loss)]
        let aspect = width as f32 / height.max(1) as f32;
        let size = egui::vec2(front.height() * aspect, front.height());
        (picture, egui::Rect::from_min_size(front.min, size))
    });
    // On a short clip the name matters more than the picture.
    if let Some((picture, picture_rect)) =
        picture.filter(|(_, rect)| rect.width() + SHOT_NAME_ROOM <= front.width())
    {
        painter.image(
            picture.id(),
            picture_rect,
            egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
            egui::Color32::WHITE,
        );
        text_left = picture_rect.right() + space::TWO;
    }
    paint_transition_affordance(&painter, rect, clip, pixels_per_frame);
    painter.line_segment(
        [front.left_top(), front.right_top()],
        egui::Stroke::new(1.0, lane.ink.gamma_multiply(0.56)),
    );
    let mut label = clip_labels(&painter, clip, rect)
        .name
        .intersect(front)
        .shrink2(egui::vec2(space::TWO, 0.0));
    label.min.x = label.left().max(text_left);
    paint_clip_name(&painter, label, name, po0::TEXT);
    paint_clip_chrome(&painter, rect, hovered, selected, dragging);
}

/// MO2 R26: the push/slide/wipe letter and motion arrow inside the wedge.
/// The descriptor's sign names the entry edge (−1 = left/top), so the
/// content moves the other way.
#[allow(clippy::cast_precision_loss)]
fn paint_transition_glyph(
    painter: &egui::Painter,
    rect: egui::Rect,
    transition: &Transition,
    pixels_per_frame: f32,
) {
    let Some((letter, direction)) = transition_glyph(&transition.name) else {
        return;
    };
    let width = (transition.duration.0 as f32 * pixels_per_frame).min(rect.width());
    if width < 18.0 {
        return;
    }
    let center = egui::pos2(
        rect.left() + EDGE_HANDLE_WIDTH + width / 2.0,
        rect.center().y,
    );
    let stroke = egui::Stroke::new(1.5, color::TEXT_PRIMARY);
    painter.arrow(center - direction * 6.0, direction * 12.0, stroke);
    let font = egui::FontId::new(type_size::CAPTION, egui::FontFamily::Proportional);
    let at = center + egui::vec2(0.0, -8.0);
    painter.text(
        at,
        egui::Align2::CENTER_BOTTOM,
        letter,
        font,
        color::TEXT_PRIMARY,
    );
}

/// MO2 R26: a directional transition's letter and on-screen motion. Pure.
pub(crate) fn transition_glyph(name: &str) -> Option<(&'static str, egui::Vec2)> {
    use kinewright_core::{TransitionAxis, TransitionShading};
    let (letter, axis, sign) = match kinewright_core::transition_descriptor(name)?.shading {
        TransitionShading::Push { axis, sign } => ("P", axis, sign),
        TransitionShading::Slide { axis, sign } => ("S", axis, sign),
        TransitionShading::Wipe { axis, sign } => ("W", axis, sign),
        _ => return None,
    };
    let toward = -f32::from(sign);
    Some(match axis {
        TransitionAxis::Horizontal => (letter, egui::vec2(toward, 0.0)),
        TransitionAxis::Vertical => (letter, egui::vec2(0.0, toward)),
    })
}

/// MO2 R26: why a generated clip found no track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlacementRefusal {
    pub(crate) kind: &'static str,
    pub(crate) span: std::ops::Range<TimeCode>,
    /// The highest intended affected track an adjustment must sit above.
    pub(crate) above: Option<TrackId>,
    /// The default span would end past the last representable frame.
    pub(crate) overflow: bool,
}

impl std::fmt::Display for PlacementRefusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (start, end) = (self.span.start.0, self.span.end.0);
        if self.overflow {
            let kind = self.kind;
            return write!(
                formatter,
                "A new {kind} from frame {start} would end past the last frame; move the playhead earlier"
            );
        }
        let above = self.above.map(|track| format!(" above track {track}"));
        let above = above.unwrap_or_default();
        write!(
            formatter,
            "No video track{above} is free across frames {start}..{end} for the new {}; \
             add a video track{above} or clear that span",
            self.kind
        )
    }
}

/// MO2 R26 placement. Span: the selection's range for an adjustment, else
/// `max(1, round(2×fps))` frames from the playhead. An adjustment sits above
/// every intended affected track (the selection's, else every video track
/// with content in the span); a solid needs only a free video track. An
/// eligible `target` wins, else the lowest-index eligible track. Pure.
pub(crate) fn generated_clip_placement(
    document: &Document,
    adjustment: bool,
    selected: Option<ClipId>,
    playhead: TimeCode,
    target: Option<TrackId>,
) -> Result<Operation, PlacementRefusal> {
    let clip_end = |clip: &Clip| {
        let duration = document.clip_duration(clip).unwrap_or(TimeCode::ZERO);
        TimeCode(clip.timeline_start.0.saturating_add(duration.0))
    };
    let tracks = &document.tracks;
    let selection = selected.filter(|_| adjustment).and_then(|id| {
        (tracks.iter().enumerate())
            .find_map(|(index, track)| Some((index, track.clips.iter().find(|c| c.id == id)?)))
    });
    let fps = document.fps;
    let two_seconds = (2 * i64::from(fps.numerator()) + i64::from(fps.denominator()) / 2)
        / i64::from(fps.denominator()).max(1);
    let kind = if adjustment {
        "adjustment clip"
    } else {
        "solid"
    };
    let refusal = |span, above, overflow| PlacementRefusal {
        kind,
        span,
        above,
        overflow,
    };
    // Lazy and checked: a selection never computes the default span.
    let span = match selection {
        Some((_, c)) => c.timeline_start..clip_end(c),
        None => match playhead.0.checked_add(two_seconds.max(1)) {
            Some(end) => playhead..TimeCode(end),
            None => return Err(refusal(playhead..playhead, None, true)),
        },
    };
    let overlaps = |clip: &Clip| clip.timeline_start < span.end && clip_end(clip) > span.start;
    let floor = selection.map(|(index, _)| index).or_else(|| {
        (tracks.iter().enumerate())
            .filter(|(_, t)| {
                adjustment && t.kind == TrackKind::Video && t.clips.iter().any(overlaps)
            })
            .map(|(index, _)| index)
            .max()
    });
    let eligible = |index: usize| {
        let track = &tracks[index];
        track.kind == TrackKind::Video
            && floor.is_none_or(|floor| index > floor)
            && !track.clips.iter().any(overlaps)
    };
    let chosen = target
        .and_then(|id| tracks.iter().position(|track| track.id == id))
        .filter(|index| eligible(*index))
        .or_else(|| (0..tracks.len()).find(|index| eligible(*index)));
    let (timeline_start, duration) = (span.start, TimeCode(span.end.0 - span.start.0));
    let Some(index) = chosen else {
        let above = floor.map(|floor| tracks[floor].id);
        return Err(refusal(span, above, false));
    };
    let track = tracks[index].id;
    Ok(if adjustment {
        let effects = Vec::new();
        Operation::AddAdjustmentClip {
            track,
            timeline_start,
            duration,
            effects,
        }
    } else {
        let color = kinewright_core::SolidColor {
            r: 128,
            g: 128,
            b: 128,
        };
        Operation::AddSolidClip {
            track,
            timeline_start,
            duration,
            color,
        }
    })
}

fn paint_clip_chrome(
    painter: &egui::Painter,
    rect: egui::Rect,
    hovered: bool,
    selected: bool,
    dragging: bool,
) {
    let active = selected || dragging;
    if active || hovered {
        let wash = if dragging {
            color::SURFACE_ACTIVE.gamma_multiply(0.72)
        } else {
            po0::YOU.gamma_multiply(if selected { 0.16 } else { 0.08 })
        };
        painter.rect_filled(rect, radius::SM, wash);
        if rect.width() >= 24.0 {
            let inset = edge_handle_width(rect.width()) - 1.5;
            for x in [rect.left() + inset, rect.right() - inset] {
                let grip = egui::Rect::from_center_size(
                    egui::pos2(x, rect.center().y),
                    egui::vec2(2.0, space::THREE),
                );
                painter.rect_filled(grip.expand(1.0), radius::XS, color::MEDIA_SCRIM_78);
                painter.rect_filled(grip, radius::XS, po0::TEXT);
            }
        }
    }
    if active && rect.width() >= 6.0 {
        painter.rect_stroke(
            rect.shrink(2.0),
            radius::XS,
            egui::Stroke::new(1.0, egui::Color32::from_rgba_unmultiplied(8, 8, 10, 128)),
            egui::StrokeKind::Inside,
        );
    }
    let stroke = if active {
        egui::Stroke::new(2.0, po0::YOU)
    } else if hovered {
        egui::Stroke::new(1.0, po0::YOU)
    } else {
        egui::Stroke::new(1.0, color::LETTERBOX)
    };
    painter.rect_stroke(rect, radius::SM, stroke, egui::StrokeKind::Inside);
}

// Transition frame widths are intentionally projected into f32 timeline pixels.
#[allow(clippy::cast_precision_loss)]
fn paint_transition_affordance(
    painter: &egui::Painter,
    rect: egui::Rect,
    clip: &Clip,
    pixels_per_frame: f32,
) {
    let Some(duration) = clip
        .transition_in
        .as_ref()
        .map(|transition| transition.duration)
        .filter(|duration| duration.0 > 0)
    else {
        return;
    };
    let left = rect.left() + EDGE_HANDLE_WIDTH;
    let width = duration.0 as f32 * pixels_per_frame;
    let right = (left + width).min(rect.right() - EDGE_HANDLE_WIDTH);
    if right <= left || rect.height() <= space::ONE * 2.0 {
        return;
    }
    let top = rect.top() + space::ONE;
    let bottom = rect.bottom() - space::ONE;
    painter.add(egui::Shape::convex_polygon(
        vec![
            egui::pos2(left, top),
            egui::pos2(left, bottom),
            egui::pos2(right, bottom),
        ],
        color::MEDIA_SCRIM_78,
        egui::Stroke::new(1.0, color::ACCENT_DIM_BORDER),
    ));
}

// Derived source-frame positions are intentionally projected into f32 clip pixels.
#[allow(clippy::cast_precision_loss)]
fn paint_derived_markers(
    painter: &egui::Painter,
    clip_bounds: egui::Rect,
    media: &dyn Analysis,
    asset: &MediaAsset,
    shown: speed_ramps::Shown<'_>,
    rect: egui::Rect,
) {
    let visible = rect.intersect(clip_bounds);
    if !visible.is_positive() {
        return;
    }
    if shown.is_ramped() {
        speed_ramps::paint_derived_markers(painter, visible, media, asset, shown, rect);
        return;
    }
    let source_range = shown.source_range;
    let source_span = source_range
        .end
        .0
        .saturating_sub(source_range.start.0)
        .max(1);
    let source_x = |frame: TimeCode| {
        rect.left()
            + frame.0.saturating_sub(source_range.start.0) as f32 / source_span as f32
                * rect.width()
    };

    if let SilenceStatus::Ready(silences) = media.silence_status(asset) {
        for span in &silences.spans {
            let start = span.source_start.max(source_range.start);
            let end = span.source_end.min(source_range.end);
            if end.0.saturating_sub(start.0) < 6 {
                continue;
            }
            let underline = egui::Rect::from_min_max(
                egui::pos2(source_x(start).max(visible.left()), rect.bottom() - 3.0),
                egui::pos2(source_x(end).min(visible.right()), rect.bottom() - 1.0),
            );
            if underline.is_positive() {
                painter.rect_filled(underline, radius::NONE, color::TEXT_MUTED);
            }
        }
    }

    if let SceneStatus::Ready(scenes) = media.scene_status(asset) {
        for change in &scenes.changes {
            if change.confidence_basis_points < 1_000
                || change.source_frame < source_range.start
                || change.source_frame >= source_range.end
            {
                continue;
            }
            let x = source_x(change.source_frame);
            if x < visible.left() || x > visible.right() {
                continue;
            }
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

// Filmstrip sampling intentionally converts between bounded pixel columns and source frames.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn paint_filmstrip(
    painter: &egui::Painter,
    rect: egui::Rect,
    mut frame_at: impl FnMut(f64) -> Option<(egui::TextureId, f32)>,
) {
    let visible = rect.intersect(painter.clip_rect());
    if !visible.is_positive() {
        return;
    }
    let tile_count = (rect.width() / FILMSTRIP_TILE_WIDTH).ceil().max(1.0) as usize;
    let first = (((visible.left() - rect.left()) / FILMSTRIP_TILE_WIDTH).floor() as usize)
        .min(tile_count.saturating_sub(1));
    let last =
        (((visible.right() - rect.left()) / FILMSTRIP_TILE_WIDTH).ceil() as usize).min(tile_count);
    for tile in first..last.max(first + 1) {
        let left = rect.left() + tile as f32 * FILMSTRIP_TILE_WIDTH;
        let tile_rect = egui::Rect::from_min_max(
            egui::pos2(left, rect.top() + MEDIA_LABEL_HEIGHT),
            egui::pos2(
                (left + FILMSTRIP_TILE_WIDTH).min(rect.right()),
                rect.bottom(),
            ),
        );
        let ratio = (tile as f64 + 0.5) / tile_count as f64;
        if let Some((id, aspect)) = frame_at(ratio) {
            let scale = tile_rect.aspect_ratio() / aspect;
            let uv = egui::Rect::from_center_size(
                egui::pos2(0.5, 0.5),
                egui::vec2(scale.min(1.0), scale.recip().min(1.0)),
            );
            painter.image(id, tile_rect, uv, color::MEDIA_TINT_78);
        }
    }
}

// Waveform rasterization intentionally converts bounded pixels and peak indices across domains.
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
fn paint_waveform(
    painter: &egui::Painter,
    clip_bounds: egui::Rect,
    rect: egui::Rect,
    selected: bool,
    mut peak_at: impl FnMut(f32) -> Option<WaveformPeak>,
) {
    let visible = rect.intersect(clip_bounds);
    if !visible.is_positive() {
        return;
    }
    let columns = visible.width().ceil().max(1.0) as usize;
    let center = rect.center().y;
    let amplitude = rect.height() / 2.0;
    let stroke = egui::Stroke::new(
        1.0,
        if selected {
            color::TEXT_PRIMARY
        } else {
            SOUND.ink
        },
    );
    for column in 0..columns {
        let x = visible.left() + column as f32;
        let Some(peak) = peak_at(x) else { continue };
        let minimum = f32::from(peak.minimum) / f32::from(i16::MAX);
        let maximum = f32::from(peak.maximum) / f32::from(i16::MAX);
        painter.line_segment(
            [
                egui::pos2(x, center - maximum * amplitude),
                egui::pos2(x, center - minimum * amplitude),
            ],
            stroke,
        );
    }
}

/// The clips that move, trim and delete together with `primary`.
///
/// A link id names one shot's picture and sound. A cut can leave several
/// pieces of a track under one id (a transcript or agent cut does, and so did
/// this app's own blade before it relinked), and then each piece keeps only
/// the linked clips it covers. Otherwise deleting one piece would delete the
/// whole shot.
pub(crate) fn linked_members(document: &Document, primary: ClipId) -> Vec<(TrackId, Clip)> {
    let Some((primary_track, primary_clip)) = document.tracks.iter().find_map(|track| {
        let clip = track.clips.iter().find(|clip| clip.id == primary)?;
        Some((track, clip))
    }) else {
        return Vec::new();
    };
    let Some(link) = primary_clip.link else {
        return vec![(primary_track.id, primary_clip.clone())];
    };
    let span = |clip: &Clip| {
        let start = clip.timeline_start.0;
        let duration = document
            .clip_duration(clip)
            .map_or(0, |duration| duration.0);
        start..start.saturating_add(duration)
    };
    let pieces = primary_track
        .clips
        .iter()
        .filter(|clip| clip.link == Some(link))
        .map(|clip| (clip.id, span(clip)))
        .collect::<Vec<_>>();
    document
        .tracks
        .iter()
        .flat_map(|track| track.clips.iter().map(move |clip| (track, clip)))
        .filter(|(track, clip)| {
            clip.id == primary
                || (clip.link == Some(link)
                    && (pieces.len() == 1
                        || (track.id != primary_track.id
                            && piece_covering(&pieces, &span(clip)) == Some(primary))))
        })
        .map(|(track, clip)| (track.id, clip.clone()))
        .collect()
}

/// Which of one track's `pieces` a linked clip at `span` belongs to: the piece
/// over at least three quarters of what they cover of it, or the nearest when
/// none touches it. A clip spread across several pieces belongs to none.
fn piece_covering(
    pieces: &[(ClipId, std::ops::Range<i64>)],
    span: &std::ops::Range<i64>,
) -> Option<ClipId> {
    let shared = |piece: &std::ops::Range<i64>| {
        (piece.end.min(span.end) - piece.start.max(span.start)).max(0)
    };
    let total = pieces.iter().map(|(_, piece)| shared(piece)).sum::<i64>();
    if total == 0 {
        return pieces
            .iter()
            .min_by_key(|(_, piece)| (piece.start - span.end).max(span.start - piece.end))
            .map(|(id, _)| *id);
    }
    pieces
        .iter()
        .find(|(_, piece)| shared(piece).saturating_mul(4) >= total.saturating_mul(3))
        .map(|(id, _)| *id)
}

/// The clip the blade cuts: the selected one when the playhead is inside it,
/// else the topmost clip under the playhead, picture before sound.
fn clip_to_split(document: &Document, selected: Option<ClipId>, at: TimeCode) -> Option<ClipId> {
    let under = |clip: &&Clip| {
        clip.timeline_start < at && clip_end(document, clip).is_some_and(|end| at < end)
    };
    let selected = selected.and_then(|id| document.clip(id));
    if let Some(clip) = selected.filter(under) {
        return Some(clip.id);
    }
    lane_order(document)
        .into_iter()
        .find_map(|track| document.tracks[track].clips.iter().find(under))
        // Nothing to cut here. Name the selected clip so the refusal can.
        .or(selected)
        .map(|clip| clip.id)
}

fn clip_end(document: &Document, clip: &Clip) -> Option<TimeCode> {
    clip.timeline_start
        .checked_add(document.clip_duration(clip).ok()?)
}

/// Cut `clip` and every clip linked to it at `at`, as one undoable batch.
///
/// The pieces after the cut get a link of their own. Core copies the link id
/// to the new piece, which would leave both halves of the shot moving and
/// deleting as one.
fn split_operations(
    document: &Document,
    clip: ClipId,
    at: TimeCode,
) -> Result<Vec<Operation>, String> {
    let mut working = document.clone();
    let mut operations = Vec::new();
    let mut after = Vec::new();
    let members = linked_members(document, clip);
    let relink = members.len() > 1;
    for (track, member) in members {
        if member.id != clip {
            if member.timeline_start >= at {
                after.push(member.id);
                continue;
            }
            if clip_end(document, &member).is_none_or(|end| end <= at) {
                continue;
            }
        }
        let split = Operation::SplitClip {
            clip: member.id,
            at,
        };
        split
            .apply(&mut working)
            .map_err(|error| error.to_string())?;
        operations.push(split);
        after.extend(
            working
                .tracks
                .iter()
                .find(|candidate| candidate.id == track)
                .and_then(|track| track.clips.iter().find(|clip| clip.timeline_start == at))
                .map(|clip| clip.id),
        );
    }
    if relink {
        operations.push(if after.len() > 1 {
            Operation::LinkClips { clips: after }
        } else {
            Operation::UnlinkClips { clips: after }
        });
    }
    Ok(operations)
}

fn linked_minimum_primary_start(document: &Document, primary: ClipId) -> i64 {
    let Some(primary_start) = document.clip(primary).map(|clip| clip.timeline_start.0) else {
        return 0;
    };
    let minimum_member = linked_members(document, primary)
        .iter()
        .map(|(_, clip)| clip.timeline_start.0)
        .min()
        .unwrap_or(primary_start);
    primary_start.saturating_sub(minimum_member)
}

/// MO1 R25: the paste operations the clip context menu offers — the with-keys
/// and values-only `CopyClipAttributes`, or nothing when the clipboard is
/// empty or holds this same clip.
pub(crate) fn clip_attributes_paste_operations(
    clipboard: Option<ClipId>,
    clip: ClipId,
) -> Vec<Operation> {
    let Some(from_clip) = clipboard.filter(|from| *from != clip) else {
        return Vec::new();
    };
    [true, false]
        .into_iter()
        .map(|include_keyframes| Operation::CopyClipAttributes {
            from_clip,
            to_clip: clip,
            names: None,
            include_keyframes,
        })
        .collect()
}

fn linked_moves(
    document: &Document,
    primary: ClipId,
    primary_track: TrackId,
    to: TimeCode,
) -> Vec<ClipMove> {
    let Some(primary_start) = document.clip(primary).map(|clip| clip.timeline_start.0) else {
        return Vec::new();
    };
    let delta = to.0.saturating_sub(primary_start);
    linked_members(document, primary)
        .into_iter()
        .filter_map(|(track, clip)| {
            let target = TimeCode(clip.timeline_start.0.saturating_add(delta));
            (target != clip.timeline_start || (clip.id == primary && track != primary_track))
                .then_some(ClipMove {
                    clip: clip.id,
                    to_track: if clip.id == primary {
                        primary_track
                    } else {
                        track
                    },
                    to: target,
                })
        })
        .collect()
}

/// The rate a clip plays its shot at, speed change included.
fn shot_rate(
    document: &Document,
    clip: &Clip,
    shot: kinewright_core::CompositeId,
) -> Result<Rational, String> {
    let fps = document
        .composite_fps(shot)
        .ok_or_else(|| "This shot no longer exists".to_owned())?;
    constant_rate(fps, clip)
}

/// The rate a clip that keeps one speed plays its source at.
pub(crate) fn constant_rate(source_fps: Rational, clip: &Clip) -> Result<Rational, String> {
    match kinewright_core::clip_time_map(source_fps, clip).map_err(|error| error.to_string())? {
        ClipTimeMap::Constant(rate) => Ok(rate),
        ClipTimeMap::Remap(_) => Err(format!("Clip {} changes speed", clip.id)),
    }
}

fn linked_trim_operations(
    document: &Document,
    primary: ClipId,
    new_source: std::ops::Range<TimeCode>,
    edge: TrimEdge,
) -> Result<Vec<Operation>, String> {
    let primary_clip = document
        .clip(primary)
        .ok_or_else(|| format!("Clip {primary} no longer exists"))?;
    let primary_fps = match &primary_clip.content {
        ClipContent::Media => {
            let asset = document
                .asset(primary_clip.asset)
                .ok_or_else(|| format!("Asset {} no longer exists", primary_clip.asset))?;
            constant_rate(asset.fps, primary_clip)?
        }
        ClipContent::Composite(shot) => shot_rate(document, primary_clip, *shot)?,
        _ => document.fps,
    };
    let (old_boundary, new_boundary) = match edge {
        TrimEdge::Left => (primary_clip.source_range.start, new_source.start),
        TrimEdge::Right => (primary_clip.source_range.end, new_source.end),
    };
    let project_delta =
        source_boundary_project_delta(old_boundary, new_boundary, primary_fps, document.fps)?;
    linked_trims_by(document, primary, Some(&new_source), project_delta, edge)
}

/// Move one edge of a clip and of the clips linked to it by the same number of
/// timeline frames. `new_source` is the clip's own new range, when it is known.
fn linked_trims_by(
    document: &Document,
    primary: ClipId,
    new_source: Option<&std::ops::Range<TimeCode>>,
    project_delta: i64,
    edge: TrimEdge,
) -> Result<Vec<Operation>, String> {
    let mut operations = Vec::new();
    for (_, clip) in linked_members(document, primary) {
        if clip.time_remap.is_some() {
            operations.extend(speed_ramps::trim(document, &clip, project_delta, edge));
            continue;
        }
        let (source_fps, maximum_end) = match &clip.content {
            ClipContent::Media => {
                let asset = document
                    .asset(clip.asset)
                    .ok_or_else(|| format!("Asset {} no longer exists", clip.asset))?;
                (constant_rate(asset.fps, &clip)?, asset.duration.0)
            }
            // A shot can be shown past its end, where it is empty.
            ClipContent::Composite(shot) => (shot_rate(document, &clip, *shot)?, i64::MAX),
            _ => (document.fps, i64::MAX),
        };
        let own = new_source.filter(|_| clip.id == primary);
        let linked_source = if let Some(new_source) = own {
            new_source.clone()
        } else {
            let source_delta = project_delta_to_source(project_delta, document.fps, source_fps);
            match edge {
                TrimEdge::Left => {
                    let start = TimeCode(
                        clip.source_range
                            .start
                            .0
                            .saturating_add(source_delta)
                            .clamp(0, clip.source_range.end.0.saturating_sub(1)),
                    );
                    start..clip.source_range.end
                }
                TrimEdge::Right => {
                    let end = TimeCode(
                        clip.source_range
                            .end
                            .0
                            .saturating_add(source_delta)
                            .clamp(clip.source_range.start.0.saturating_add(1), maximum_end),
                    );
                    clip.source_range.start..end
                }
            }
        };
        if linked_source != clip.source_range {
            operations.push(Operation::TrimClip {
                clip: clip.id,
                new_source: linked_source,
            });
        }
    }
    Ok(operations)
}

fn freeze_frame_operations(document: &Document, at: TimeCode) -> Result<Vec<Operation>, String> {
    let source = timeline_source_at(document, at)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "A media clip is required under the playhead".to_owned())?;
    let clip = document
        .clip(source.clip)
        .ok_or_else(|| format!("Clip {} no longer exists", source.clip))?;
    let duration = TimeCode(i64::from(nominal_fps(document.fps)).saturating_mul(2));
    let mut operations = Vec::with_capacity(3);
    if at > clip.timeline_start && at < source.timeline_end {
        // The gap only shifts clips that start after the freeze. Linked sound
        // left uncut would stay put and lose sync with the picture.
        operations.extend(split_operations(document, source.clip, at)?);
    }
    operations.extend([
        Operation::RippleInsertGap {
            track: source.track,
            at,
            duration,
        },
        Operation::AddFreezeFrame {
            track: source.track,
            at,
            duration,
            asset: source.asset,
            source_frame: source.source_at,
        },
    ]);
    Ok(operations)
}

fn source_boundary_project_delta(
    old: TimeCode,
    new: TimeCode,
    source_fps: Rational,
    project_fps: Rational,
) -> Result<i64, String> {
    match new.cmp(&old) {
        std::cmp::Ordering::Greater => {
            map_source_range_to_project(old..new, source_fps, project_fps)
                .map(|delta| delta.0)
                .map_err(|error| error.to_string())
        }
        std::cmp::Ordering::Less => map_source_range_to_project(new..old, source_fps, project_fps)
            .map(|delta| delta.0.saturating_neg())
            .map_err(|error| error.to_string()),
        std::cmp::Ordering::Equal => Ok(0),
    }
}

/// `pub(crate)` for AU6 §6.1 step 4 (R62): (d)'s person-path test lives in
/// `mixer_ui.rs` and drives the blade's delete through this builder rather
/// than restating the `DeleteClip` it emits.
pub(crate) fn linked_delete_operations(
    document: &Document,
    primary: ClipId,
    ripple: bool,
) -> Vec<Operation> {
    let mut members = linked_members(document, primary);
    if members.is_empty() {
        return Vec::new();
    }
    members.sort_by(|(left_track, left), (right_track, right)| {
        left_track
            .cmp(right_track)
            .then_with(|| right.timeline_start.cmp(&left.timeline_start))
    });
    if !ripple {
        return members
            .into_iter()
            .map(|(_, clip)| Operation::DeleteClip { clip: clip.id })
            .collect();
    }

    let mut operations = members
        .into_iter()
        .filter(|(_, clip)| clip.id != primary)
        .map(|(_, clip)| Operation::DeleteClip { clip: clip.id })
        .collect::<Vec<_>>();
    operations.push(Operation::RippleDeleteClip { clip: primary });
    operations
}

// Speed percentages are small integers; the f64 division is display-only.
#[allow(clippy::cast_precision_loss)]
fn paint_speed_badge(painter: &egui::Painter, rect: egui::Rect, speed_percent: u32) {
    let text = format!("{:.2}x", f64::from(speed_percent) / 100.0);
    paint_clip_badge(painter, rect, text);
}

fn paint_clip_badge(painter: &egui::Painter, rect: egui::Rect, text: String) {
    if rect.width() < 64.0 {
        return;
    }
    painter.text(
        egui::pos2(rect.right() - space::ONE, rect.top() + 21.0),
        egui::Align2::RIGHT_TOP,
        text,
        egui::FontId::new(type_size::MICRO, egui::FontFamily::Monospace),
        color::TEXT_PRIMARY,
    );
}

/// Build the operations for a speed change. Room opens first after every
/// linked clip that grows into a later one, on its own track; what ripples
/// together moves together. Shrinking leaves a gap by design.
pub(super) fn clip_speed_operations(
    document: &Document,
    clip_id: ClipId,
    speed_percent: u32,
) -> Result<Vec<Operation>, String> {
    let clip = document
        .clip(clip_id)
        .ok_or_else(|| format!("Clip {clip_id} no longer exists"))?;
    let has_speed = |clip: &Clip| clip.content.is_media() || clip.content.composite().is_some();
    if !has_speed(clip) {
        return Err("Only media clips have a playback speed".to_owned());
    }
    let mut lasting = Vec::new();
    let mut changes = Vec::new();
    for (_, member) in linked_members(document, clip_id) {
        if has_speed(&member) {
            let lasts = document
                .clip_duration_at_speed(&member, speed_percent)
                .map_err(|error| error.to_string())?;
            lasting.push((member.id, lasts));
            changes.push(Operation::SetClipSpeed {
                clip: member.id,
                speed_percent,
            });
        }
    }
    let mut operations =
        kinewright_core::make_room(document, &lasting).map_err(|error| error.to_string())?;
    operations.append(&mut changes);
    Ok(operations)
}

pub(super) fn linked_transition_operations(
    document: &Document,
    primary: ClipId,
    transition: Option<&Transition>,
) -> Vec<Operation> {
    let mut operations = Vec::new();
    for (_, clip) in linked_members(document, primary) {
        if clip.transition_in.is_some() {
            operations.push(Operation::RemoveTransition { clip: clip.id });
        }
        if let Some(transition) = transition {
            operations.push(Operation::AddTransition {
                clip: clip.id,
                transition: transition.clone(),
            });
        }
    }
    operations
}

fn next_marker_id(document: &Document) -> Option<MarkerId> {
    document
        .markers
        .iter()
        .map(|marker| marker.id.0)
        .max()
        .unwrap_or(0)
        .checked_add(1)
        .map(MarkerId)
}

struct TimelineBounds {
    document: std::sync::Weak<Document>,
    clips: Vec<ClipBounds>,
    tracks: Vec<std::ops::Range<usize>>,
}

impl TimelineBounds {
    fn for_view(ui: &egui::Ui, document: &Arc<Document>) -> Arc<Self> {
        let id = egui::Id::new("timeline-clip-bounds");
        let source = Arc::downgrade(document);
        if let Some(bounds) = ui.data(|data| data.get_temp::<Arc<Self>>(id))
            && bounds.document.ptr_eq(&source)
        {
            return bounds;
        }

        let mut clips = Vec::new();
        let mut tracks = Vec::with_capacity(document.tracks.len());
        for track in &document.tracks {
            let start = clips.len();
            clips.extend(
                track
                    .clips
                    .iter()
                    .filter_map(|clip| ClipBounds::of(document, clip)),
            );
            tracks.push(start..clips.len());
        }
        let bounds = Arc::new(Self {
            document: source,
            clips,
            tracks,
        });
        ui.data_mut(|data| data.insert_temp(id, Arc::clone(&bounds)));
        bounds
    }
}

impl ClipBounds {
    fn of(document: &Document, clip: &Clip) -> Option<Self> {
        Some(Self {
            id: clip.id,
            start: clip.timeline_start.0,
            end: clip_end(document, clip)?.0,
        })
    }
}

fn collect_clip_bounds(document: &kinewright_core::Document) -> Vec<ClipBounds> {
    document
        .tracks
        .iter()
        .flat_map(|track| &track.clips)
        .filter_map(|clip| ClipBounds::of(document, clip))
        .collect()
}

fn snap_candidates(
    bounds: &[ClipBounds],
    markers: &[Marker],
    exclude: ClipId,
    playhead: i64,
) -> Vec<i64> {
    let mut candidates = vec![playhead];
    candidates.extend(
        markers
            .iter()
            .filter(|marker| !is_internal_marker(marker))
            .map(|marker| marker.position.0),
    );
    candidates.extend(
        bounds
            .iter()
            .filter(|bounds| bounds.id != exclude)
            .flat_map(|bounds| [bounds.start, bounds.end]),
    );
    candidates
}

fn marker_snap_candidates(
    bounds: &[ClipBounds],
    markers: &[Marker],
    exclude: MarkerId,
    playhead: i64,
) -> Vec<i64> {
    let mut candidates = vec![playhead];
    candidates.extend(bounds.iter().flat_map(|bounds| [bounds.start, bounds.end]));
    candidates.extend(
        markers
            .iter()
            .filter(|marker| marker.id != exclude && !is_internal_marker(marker))
            .map(|marker| marker.position.0),
    );
    candidates
}

fn snap_move(
    raw_start: i64,
    duration: i64,
    candidates: &[i64],
    pixels_per_frame: f32,
) -> (i64, Option<i64>) {
    let (start_snap, start_guide) = nearest_snap(raw_start, candidates, pixels_per_frame);
    let raw_end = raw_start.saturating_add(duration);
    let (end_snap, end_guide) = nearest_snap(raw_end, candidates, pixels_per_frame);
    let start_distance = start_snap.saturating_sub(raw_start).saturating_abs();
    let end_distance = end_snap.saturating_sub(raw_end).saturating_abs();
    if end_guide.is_some() && (start_guide.is_none() || end_distance < start_distance) {
        (end_snap.saturating_sub(duration).max(0), end_guide)
    } else {
        (start_snap.max(0), start_guide)
    }
}

/// The nearest edit point, marker or playhead within reach of `raw`, and the
/// guide to draw there. Any other frame stays as it is.
// The tolerance is a small positive number of pixels.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn nearest_snap(raw: i64, candidates: &[i64], pixels_per_frame: f32) -> (i64, Option<i64>) {
    let tolerance = (SNAP_TOLERANCE / pixels_per_frame.max(0.01)).ceil() as u64;
    candidates
        .iter()
        .copied()
        .min_by_key(|candidate| candidate.abs_diff(raw))
        .filter(|candidate| candidate.abs_diff(raw) <= tolerance)
        .map_or((raw, None), |candidate| (candidate, Some(candidate)))
}

// Tick selection compares exact frame intervals in egui's f32 pixel coordinate space.
#[allow(clippy::cast_precision_loss)]
fn tick_density(pixels_per_frame: f32, fps: Rational) -> (i64, i64) {
    let nominal = i64::from(nominal_fps(fps).max(1));
    let candidates = [
        1_i64,
        2,
        3,
        4,
        5,
        6,
        8,
        10,
        nominal / 2,
        nominal,
        nominal * 2,
        nominal * 5,
        nominal * 10,
        nominal * 30,
        nominal * 60,
        nominal * 300,
        nominal * 600,
    ];
    let major = candidates
        .into_iter()
        .filter(|&frames| frames > 0 && (nominal % frames == 0 || frames % nominal == 0))
        .find(|candidate| *candidate as f32 * pixels_per_frame >= 72.0)
        .unwrap_or(nominal.saturating_mul(600).max(1));
    let minor = [major / 10, major / 5, major / 2, major]
        .into_iter()
        .filter(|candidate| *candidate > 0 && major % candidate == 0)
        .find(|candidate| *candidate as f32 * pixels_per_frame >= 8.0)
        .unwrap_or(major)
        .max(1);
    (major.max(1), minor)
}

pub(crate) fn nominal_fps(fps: Rational) -> u32 {
    fps.numerator().saturating_add(fps.denominator() / 2) / fps.denominator().max(1)
}

pub(crate) fn format_timecode(frame: TimeCode, fps: Rational) -> String {
    let nominal = i64::from(nominal_fps(fps).max(1));
    let frame = frame.0.max(0);
    let frames = frame % nominal;
    let seconds_total = frame / nominal;
    let seconds = seconds_total % 60;
    let minutes_total = seconds_total / 60;
    let minutes = minutes_total % 60;
    let hours = minutes_total / 60;
    format!("{hours:02}:{minutes:02}:{seconds:02}:{frames:02}")
}

fn project_delta_to_source(project_delta: i64, project_fps: Rational, source_fps: Rational) -> i64 {
    let sign = project_delta.signum();
    let magnitude = TimeCode(project_delta.saturating_abs());
    map_frames_with_rounding(magnitude, project_fps, source_fps, FrameRounding::Nearest)
        .map_or(0, |frames| frames.0.saturating_mul(sign))
}

/// AU5 §6.4 rule 129: the toolbar button that fills a gap with room tone.
pub(crate) const ROOM_TONE_BUTTON: &str = "Room tone";
/// The code a refused fill carries (AU5 §0 R134, `IN1b` §5.4 rule 27).
///
/// Not `LOOK_INCIDENT_CODE`: the button is a timeline gesture, and a
/// `Room tone` refusal filed under "Look" tells the editor to go and look at
/// a surface that had nothing to do with it. This is the only producer of
/// `timeline_unclassified`, the seventeenth label: it appeared at no literal
/// call site of the old sink at all, so a per-label census of that sink missed
/// it (`IN1b` §2.1 rule 3).
pub(crate) const ROOM_TONE_INCIDENT_CODE: IncidentCode =
    IncidentCode::Label(LabelIncident::Timeline);
/// AU5 §6.4 rule 129: why the button is grey with nothing selected.
pub(crate) const ROOM_TONE_NEEDS_CLIP: &str = "Select a clip on the track whose gap to fill";
/// AU5 §6.4 rule 129: why the button is grey on a track with no hole in it.
pub(crate) const ROOM_TONE_NEEDS_GAP: &str = "That track has no gap to fill";
/// AU5 §5.3 rule 95: the most clips one fill may lay.
///
/// The agent's `plan_room_tone_fill` holds the same ceiling; a gap that needs
/// more than 64 tiles of one capture is a hole, not a seam.
pub(crate) const ROOM_TONE_MAX_TILES: usize = 64;
/// What the button says while its first capture is decoding.
pub(crate) const ROOM_TONE_CAPTURING: &str = "Capturing room tone\u{2026}";

/// AU5 §6.4 rule 129: the gap this click fills.
///
/// The nearest gap on the selected clip's own track, measured from the
/// playhead: distance zero while the playhead is inside a gap, and the
/// distance to the nearer edge otherwise. Leading and interior gaps only,
/// which is what [`Document::track_gaps`] answers; a track that ends before
/// the project does has no hole in it.
pub(crate) fn room_tone_target(
    document: &Document,
    clip: ClipId,
    playhead: TimeCode,
) -> Option<(TrackId, std::ops::Range<TimeCode>)> {
    let track = document
        .tracks
        .iter()
        .find(|track| track.clips.iter().any(|candidate| candidate.id == clip))?;
    let gaps = document.track_gaps(track.id)?;
    let nearest = gaps.into_iter().min_by_key(|gap| {
        if playhead < gap.start {
            gap.start.0.saturating_sub(playhead.0)
        } else if playhead >= gap.end {
            playhead.0.saturating_sub(gap.end.0)
        } else {
            0
        }
    })?;
    Some((track.id, nearest))
}

/// The room-tone asset already in this project's pool, if there is one.
///
/// The store is content-addressed under `<stem>.kinewright-assets/room-tone`,
/// so "is this room tone?" is a question about where the file lives rather
/// than about a document flag: AU5 §5.1 rule 89 keeps room tone an **ordinary**
/// `MediaAsset` and adds no new document type to ask.
pub(crate) fn existing_room_tone_asset<'a>(
    document: &'a Document,
    room_tone_dir: &std::path::Path,
) -> Option<&'a MediaAsset> {
    document
        .media_pool
        .iter()
        .find(|asset| asset.path.parent() == Some(room_tone_dir))
}

/// Why one gap is refused, in the words `plan_room_tone_fill` uses (AU5 §0
/// R137).
///
/// All three of core's mapping refusals are matched **by name**, in the
/// agent's own words, so the button and `plan_room_tone_fill` answer one
/// sentence each. They are three different failures and the editor is told
/// which: an exact-in-frames range usually *does* exist at 30 → 25, so
/// "no exact source range" over a coverage failure would have them conclude
/// the rate pair is unusable, and `SourceTooShortToCover` is the one whose
/// answer really is *record more room tone*. A `_ =>` wildcard over the three
/// would put the first sentence on all of them, which is the misdirection
/// AU5 §0 R137 exists to end.
fn room_tone_skip_reason(
    length: TimeCode,
    source_fps: Rational,
    project_fps: Rational,
    error: &kinewright_core::TimeMappingError,
) -> String {
    let rates = format!("{} / {}", rate_text(source_fps), rate_text(project_fps));
    match error {
        kinewright_core::TimeMappingError::InexactDuration { .. } => format!(
            "gap of {} project frames has no exact source range at {rates}",
            length.0
        ),
        kinewright_core::TimeMappingError::NoCoveringSourceRange {
            source_duration, ..
        } => format!(
            "gap of {} project frames has no exact source range at {rates} that also carries its \
             sample frames within the {source_duration}-source-frame room-tone asset",
            length.0
        ),
        kinewright_core::TimeMappingError::SourceTooShortToCover {
            minimum_source_frames,
            source_duration,
            ..
        } => format!(
            "gap of {} project frames needs at least {minimum_source_frames} source frames of room \
             tone at {rates}, and this asset carries only {source_duration}",
            length.0
        ),
        other => format!(
            "gap of {} project frames has no usable source range at {rates}: {other}",
            length.0
        ),
    }
}

/// AU5 §5.3: the `AddClip`s that fill one gap from one room-tone asset.
///
/// Butt-joined, no fade, tiling forward from `gap.start`, capped at
/// [`ROOM_TONE_MAX_TILES`]. Every tile is written at the default
/// `speed_percent` — `AddClip` carries no speed field — which is what makes
/// each tile's mapped project span exactly the span it was asked for
/// (AU5 §0 R44).
///
/// **Each tile's source range comes from
/// core's `covering_source_range_for_project_duration`, not from
/// `map_project_duration_to_source(TimeCode::ZERO, …)`** (AU5 §0 R135). The
/// latter answers a range that is exact in project *frames*, which is not the
/// same as one that carries enough *samples*: the mixer maps source samples to
/// project samples one for one, so at 30 → 25 a phase-0 seven-frame fill
/// (`0..8`) is 640 sample frames short and the join dips to silence. The core
/// helper sweeps the source phase and returns the first range that both maps
/// exactly and supplies the gap's sample frames, which at 25 fps is `1..10`
/// rather than `0..8`. Tiles may therefore start at a **non-zero** source
/// frame and differ from one another by a frame in length; what is fixed is
/// the project span each maps to.
///
/// **Core is asked once per pass, with what is left of the gap** (AU5 §0
/// R141). Its answer is the largest coverable span **at most** that long, so a
/// remainder it cannot cover is simply split again rather than refusing the
/// whole gap: coverability is not monotone in `want`, and "the remainder is
/// uncoverable while `remainder − 1` and `1` both are" is common rather than
/// exotic. Wherever a single hoisted tile would have worked, this emits the
/// identical tiles — with `remaining ≥ whole` core returns the same `whole`
/// every pass — so R137's "chosen once, not per tile" survives in effect while
/// the pathological remainders stop being fatal. It is also exactly
/// `plan_room_tone_fill`'s loop, which is what makes R140's "one rule" true.
///
/// # Errors
///
/// Returns the gap's own reason when no source range covers it at these two
/// rates, or when the gap needs more than the tile ceiling.
pub(crate) fn room_tone_fill_operations(
    document: &Document,
    track: TrackId,
    gap: &std::ops::Range<TimeCode>,
    asset: &MediaAsset,
) -> Result<Vec<Operation>, String> {
    let project_fps = document.fps;
    let length = TimeCode(gap.end.0.saturating_sub(gap.start.0));
    let mut operations = Vec::new();
    let mut cursor = gap.start;
    while cursor < gap.end {
        if operations.len() >= ROOM_TONE_MAX_TILES {
            return Err(format!(
                "gap of {} project frames needs more than {ROOM_TONE_MAX_TILES} tiles of this \
                 room tone",
                length.0
            ));
        }
        let remaining = TimeCode(gap.end.0 - cursor.0);
        let placed_so_far = operations.len();
        let (want, source) = kinewright_core::longest_coverable_project_tile(
            asset.duration,
            asset.fps,
            project_fps,
            kinewright_media::ROOM_TONE_SAMPLE_RATE,
            remaining,
        )
        .map_err(|error| {
            let reason = room_tone_skip_reason(length, asset.fps, project_fps, &error);
            if remaining == length {
                reason
            } else {
                format!(
                    "{reason}; {placed_so_far} tile(s) covered all but its last {} project \
                     frame(s)",
                    remaining.0
                )
            }
        })?;
        operations.push(Operation::AddClip {
            track,
            asset: asset.id,
            at: cursor,
            source,
        });
        cursor = TimeCode(cursor.0 + want.0);
    }
    if cursor != gap.end {
        return Err(format!(
            "the fill would end at {} rather than at the gap's own {}",
            cursor.0, gap.end.0
        ));
    }
    Ok(operations)
}

/// One frame rate as `30/1`, for a per-gap refusal an editor can act on.
fn rate_text(fps: kinewright_core::Rational) -> String {
    format!("{}/{}", fps.numerator(), fps.denominator())
}

impl KinewrightApp {
    /// AU5 §6.4 rule 129: why the `Room tone` button is grey, if it is.
    pub(crate) fn room_tone_block(&self) -> Option<&'static str> {
        let session = self.focused();
        let Some(clip) = session.selection.main() else {
            return Some(ROOM_TONE_NEEDS_CLIP);
        };
        if room_tone_target(session.view(), clip, session.position).is_none() {
            return Some(ROOM_TONE_NEEDS_GAP);
        }
        None
    }

    /// AU5 §6.4 rule 129: fill the gap nearest the playhead on the selected
    /// clip's track.
    ///
    /// One `DoBatch` and therefore one undo entry, either way: with a
    /// room-tone asset already in the pool the batch is the `AddClip`s alone
    /// and goes out on this frame; without one, the capture runs on a worker
    /// — DESIGN.md's performance contract keeps decode off the UI thread —
    /// and the same single batch, `AddAsset` first, goes out when it lands.
    pub(crate) fn fill_room_tone_at_selection(&mut self) {
        let mut edits = InspectorEdits::default();
        // A refused fill is a timeline refusal, not a look one (AU5 §0 R134).
        edits.set_incident_code(ROOM_TONE_INCIDENT_CODE);
        let capture = self.plan_room_tone_fill(&mut edits);
        self.submit_inspector_edits(edits);
        if let Some(job) = capture {
            self.spawn_room_tone_capture(job);
        }
    }

    /// Fill now if the pool already holds room tone; otherwise name the
    /// capture that has to run first.
    ///
    /// Every refusal is an `InspectorEdits` error and never a live write:
    /// a fill is a discrete action, so the timeline's one coalescing path
    /// stays the envelope's (AU4 §5.1 rule 105).
    fn plan_room_tone_fill(&self, edits: &mut InspectorEdits) -> Option<RoomToneCaptureJob> {
        let session = self.focused();
        let Some(clip) = session.selection.main() else {
            edits.push_error(ROOM_TONE_NEEDS_CLIP);
            return None;
        };
        let Some((track, gap)) = room_tone_target(session.view(), clip, session.position) else {
            edits.push_error(ROOM_TONE_NEEDS_GAP);
            return None;
        };
        let store = match self.room_tone_store() {
            Ok(store) => store,
            Err(message) => {
                edits.push_error(message);
                return None;
            }
        };
        let directory = store.room_tone_dir();
        if let Some(asset) = existing_room_tone_asset(session.view(), &directory) {
            match room_tone_fill_operations(session.view(), track, &gap, asset) {
                Ok(operations) => edits.extend_operations(operations),
                Err(reason) => edits.push_error(reason),
            }
            return None;
        }
        let Some((asset, source)) = self.longest_silence_on_track(track) else {
            edits.push_error(ROOM_TONE_CAPTURE_NEEDS_SILENCE);
            return None;
        };
        Some(RoomToneCaptureJob {
            timeline: session.open_timeline(),
            track,
            gap,
            asset,
            source,
            store,
        })
    }

    /// The store this project's room tone lives in.
    fn room_tone_store(&self) -> Result<RoomToneStore, String> {
        let session = self.focused();
        let Some(path) = session.project_path.as_ref() else {
            return Err(ROOM_TONE_NEEDS_SAVED_PROJECT.to_owned());
        };
        RoomToneStore::for_project(path)
            .map_err(|error| format!("Could not open the room-tone store: {error}"))
    }

    /// The longest silence on one track, in its own asset's source frames.
    ///
    /// Filtered by the caller on `TimelineSilenceSpan.track`, exactly as the
    /// `Learn` gesture filters it (AU5 §0 R46): the routine has no track
    /// argument.
    fn longest_silence_on_track(
        &self,
        track: TrackId,
    ) -> Option<(MediaAsset, std::ops::Range<TimeCode>)> {
        let document = self.focused().view();
        let spans = self
            .focused()
            .analysis()
            .timeline_silences(document, None, TimeCode(1))
            .ok()?;
        let span = spans
            .into_iter()
            .filter(|span| span.track == track)
            .max_by_key(|span| span.source_end.0 - span.source_start.0)?;
        let asset = document
            .media_pool
            .iter()
            .find(|asset| asset.id == span.asset)?
            .clone();
        Some((asset, span.source_start..span.source_end))
    }

    /// Capture on a worker, then land one batch (AU5 §6.4 rule 129).
    fn spawn_room_tone_capture(&mut self, job: RoomToneCaptureJob) {
        let RoomToneCaptureJob {
            timeline,
            track,
            gap,
            asset,
            source,
            store,
        } = job;
        let session = self.focused();
        let (session_id, revision) = (session.id, session.revision);
        let analysis = Arc::clone(&self.focused().analysis());
        let result_tx = self.room_tone_tx.clone();
        let capped = capped_capture_range(&source, asset.fps);
        let spawned = self
            .spawn_media_worker("kinewright-room-tone", move || {
                let cancellation = kinewright_core::ExportCancellation::default();
                let result = store
                    .capture_room_tone(&asset, capped, &cancellation)
                    .map_err(|error| format!("Could not capture room tone: {error}"))
                    .and_then(|capture| {
                        analysis
                            .probe(&capture.path)
                            .map_err(|error| {
                                format!("Could not probe the captured room tone: {error}")
                            })
                            .map(|probed| MediaAsset {
                                name: format!("Room tone \u{2014} {}", asset.name),
                                ..probed
                            })
                    });
                let _ = result_tx.send(RoomToneCaptureResponse {
                    session_id,
                    timeline,
                    revision,
                    track,
                    gap,
                    result,
                });
            })
            .is_ok();
        if spawned {
            self.room_tone_pending = self.room_tone_pending.saturating_add(1);
            ROOM_TONE_CAPTURING.clone_into(&mut self.status);
        } else {
            // Appendix B row 124, the one row that constructs
            // `IncidentSubject::Track`: `RoomToneCaptureJob::track` is still
            // in scope and one track's capture refusal is one problem.
            self.note_label(
                LabelIncident::Media,
                IncidentSubject::Track(track),
                "Could not start the room-tone capture worker",
            );
        }
    }

    /// Drain the capture worker; called from `poll_background`.
    pub(crate) fn poll_room_tone(&mut self, ctx: &egui::Context) {
        while let Ok(response) = self.room_tone_rx.try_recv() {
            self.room_tone_pending = self.room_tone_pending.saturating_sub(1);
            let mut edits = InspectorEdits::default();
            edits.set_incident_code(ROOM_TONE_INCIDENT_CODE);
            match self.room_tone_batch(&response) {
                Ok(operations) => edits.extend_operations(operations),
                Err(message) => edits.push_error(message),
            }
            self.submit_inspector_edits(edits);
        }
        if self.room_tone_pending > 0 {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
    }

    /// The one batch a completed capture lands: `[AddAsset, AddClip…]`.
    fn room_tone_batch(
        &self,
        response: &RoomToneCaptureResponse,
    ) -> Result<Vec<Operation>, String> {
        let asset = response.result.as_ref().map_err(Clone::clone)?;
        let session = self.focused();
        if session.id != response.session_id
            || session.open_timeline() != response.timeline
            || session.revision != response.revision
        {
            return Err(ROOM_TONE_DOCUMENT_MOVED.to_owned());
        }
        let mut operations = vec![Operation::AddAsset {
            asset: asset.clone(),
        }];
        operations.extend(room_tone_fill_operations(
            session.view(),
            response.track,
            &response.gap,
            asset,
        )?);
        Ok(operations)
    }
}

/// AU5 §6.4: one capture the button decided has to run before it can fill.
///
/// A named struct rather than a five-tuple, so the fill's decision and the
/// worker that carries it out cannot drift on argument order.
pub(crate) struct RoomToneCaptureJob {
    /// The timeline with the gap.
    timeline: kinewright_core::CompositeId,
    track: TrackId,
    gap: std::ops::Range<TimeCode>,
    /// The asset the room tone is taken **from**, raw and pre-chain (AU5
    /// §5.1 rule 91).
    asset: MediaAsset,
    /// The silence to capture, in that asset's own source frames.
    source: std::ops::Range<TimeCode>,
    store: RoomToneStore,
}

/// AU5 §6.4: what one finished capture hands back to the app.
pub(crate) struct RoomToneCaptureResponse {
    pub(crate) session_id: u64,
    pub(crate) timeline: kinewright_core::CompositeId,
    /// The revision the fill was derived against; a moved document is refused
    /// rather than filled at the wrong frames.
    pub(crate) revision: kinewright_core::TimelineRevision,
    pub(crate) track: TrackId,
    pub(crate) gap: std::ops::Range<TimeCode>,
    pub(crate) result: Result<MediaAsset, String>,
}

/// AU5 §6.4: why a capture cannot start.
pub(crate) const ROOM_TONE_CAPTURE_NEEDS_SILENCE: &str =
    "No silence on that track to capture room tone from yet";
/// AU5 §5.1: the store is rooted at the project file, so there has to be one.
pub(crate) const ROOM_TONE_NEEDS_SAVED_PROJECT: &str =
    "Save the project before capturing room tone";
/// AU5 §6.4: a capture that finished against a document that has since moved.
pub(crate) const ROOM_TONE_DOCUMENT_MOVED: &str =
    "The timeline changed while the room tone was capturing; press Room tone again";

/// Trim one silence to the store's writer cap (AU5 §5.1 rule 90).
///
/// The cap guards the **writer**: `write_capture` refuses a buffer over
/// `ROOM_TONE_MAX_CAPTURE_MILLISECONDS`, so a two-minute silence is trimmed
/// here rather than decoded and then refused.
pub(crate) fn capped_capture_range(
    source: &std::ops::Range<TimeCode>,
    fps: Rational,
) -> std::ops::Range<TimeCode> {
    let end = source
        .end
        .0
        .min(source.start.0.saturating_add(longest_capture_frames(fps)));
    source.start..TimeCode(end)
}

/// The longest capture the store will write, in this asset's source frames.
pub(crate) fn longest_capture_frames(fps: Rational) -> i64 {
    i64::try_from(
        kinewright_media::ROOM_TONE_MAX_CAPTURE_MILLISECONDS
            .saturating_mul(u64::from(fps.numerator()))
            / (1_000 * u64::from(fps.denominator()).max(1)),
    )
    .unwrap_or(i64::MAX)
    .max(1)
}

#[cfg(test)]
mod tests {
    mod sample_peaks;
    mod toolbar;
    use std::path::PathBuf;

    use std::collections::BTreeMap;

    use kinewright_core::{
        AssetId, Effect, KeyframeInterpolation, LinkId, MediaAsset, Track,
        covering_source_range_for_project_duration, map_project_duration_to_source,
    };

    use super::*;

    #[test]
    fn ix1_imported_dissolve_body_trims_and_moves_with_its_audio() {
        use kinewright_core::{LossCode, RefusedMedia, apply_batch};
        use kinewright_media::test_support::TempDirectory;

        let temp = TempDirectory::new("ix1-ui-dissolve");
        let path = temp.path("dissolve.fcpxml");
        std::fs::write(
            &path,
            br#"<fcpxml version="1.13">
              <resources>
                <format id="f" frameDuration="1/25s" width="1920" height="1080"/>
                <asset id="a" format="f" start="0s" duration="6s" hasVideo="1" hasAudio="1" name="First">
                  <media-rep kind="original-media" src="before.mov"/>
                </asset>
                <asset id="b" format="f" start="0s" duration="6s" hasVideo="1" hasAudio="1" name="Incoming">
                  <media-rep kind="original-media" src="after.mov"/>
                </asset>
              </resources>
              <project><sequence format="f"><spine>
                <asset-clip ref="a" start="1s" duration="1s"/>
                <transition offset="23/25s" duration="6/25s"/>
                <asset-clip ref="b" offset="1s" start="1s" duration="2s"/>
              </spine></sequence></project>
            </fcpxml>"#,
        ).unwrap();
        let prepared = crate::ix1_tests::prepare_edit(&path, std::sync::Arc::new(RefusedMedia));
        assert!(
            prepared
                .record()
                .rows
                .iter()
                .any(|row| row.code == LossCode::TransitionLane)
        );
        let mut document = kinewright_project::interchange::commit(prepared, |_, document, _| {
            Ok::<_, ()>(document)
        })
        .unwrap();
        let incoming = document
            .media_pool
            .iter()
            .find(|asset| asset.name == "Incoming")
            .unwrap()
            .id;
        let part = |kind, start| {
            let (track, clip) = document
                .tracks
                .iter()
                .filter(|track| track.kind == kind)
                .flat_map(|track| track.clips.iter().map(move |clip| (track, clip)))
                .find(|(_, clip)| clip.asset == incoming && clip.timeline_start == TimeCode(start))
                .expect("imported dissolve part exists");
            (track.id, clip.id)
        };
        let (_, video_head) = part(TrackKind::Video, 23);
        let (_, audio_head) = part(TrackKind::Audio, 23);
        let (video_track, video_body) = part(TrackKind::Video, 29);
        let (_, audio_body) = part(TrackKind::Audio, 29);
        let clip = |d: &Document, id| d.clip(id).unwrap().clone();
        let video_head_before = clip(&document, video_head);
        let audio_head_before = clip(&document, audio_head);
        let video_before = clip(&document, video_body);
        let audio_before = clip(&document, audio_body);
        assert!(video_before.link.is_some());
        assert_eq!(video_before.link, audio_before.link);
        assert_ne!(video_before.link, video_head_before.link);
        assert_ne!(audio_before.link, audio_head_before.link);

        let shorten =
            video_before.source_range.start..TimeCode(video_before.source_range.end.0 - 3);
        let trims =
            linked_trim_operations(&document, video_body, shorten, TrimEdge::Right).unwrap();
        assert_eq!(trims.len(), 2);
        apply_batch(&mut document, &trims).unwrap();
        assert_eq!(
            clip(&document, video_body).source_range.end.0,
            video_before.source_range.end.0 - 3
        );
        assert_eq!(
            clip(&document, audio_body).source_range.end.0,
            audio_before.source_range.end.0 - 3
        );
        assert_eq!(clip(&document, video_head), video_head_before);
        assert_eq!(clip(&document, audio_head), audio_head_before);
        document.validate().unwrap();

        let moves = linked_moves(&document, video_body, video_track, TimeCode(84));
        assert_eq!(moves.len(), 2);
        Operation::OverwriteMove { moves }
            .apply(&mut document)
            .unwrap();
        assert_eq!(clip(&document, video_body).timeline_start, TimeCode(84));
        assert_eq!(clip(&document, audio_body).timeline_start, TimeCode(84));
        assert_eq!(clip(&document, video_head), video_head_before);
        assert_eq!(clip(&document, audio_head), audio_head_before);
        document.validate().unwrap();
    }

    #[test]
    fn ix1_named_track_paints_its_name_in_the_track_header() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut document = linked_fixture();
        document.tracks[1].name = Some("VO".into());
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            assert!(paint_track_labels(ui, &document, 200.0, size::TRACK_HEIGHT).is_none());
        });
        let text = crate::theme::painted_text(&output);
        assert!(text.iter().any(|text| text == "VO"), "{text:?}");
        assert!(text.iter().any(|text| text == "V1"), "{text:?}");
        assert!(!text.iter().any(|text| text == "A2"), "{text:?}");
    }

    /// AU1 §7 item 24: the header paints its mix toggles, and a frame of
    /// painting writes nothing.
    #[test]
    fn track_labels_paint_the_mix_toggles_and_write_nothing() {
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let document = linked_fixture();
        let mut operation = None;
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            operation = paint_track_labels(ui, &document, 200.0, size::TRACK_HEIGHT);
        });
        assert!(
            operation.is_none(),
            "painting the track headers writes no operation"
        );
        let painted = crate::theme::painted_text(&output);
        for expected in ["TRACKS", "V1", "A2", "M", "S"] {
            assert!(
                painted.iter().any(|text| text == expected),
                "the track header paints {expected}; it painted {painted:?}"
            );
        }
    }

    /// AU1 §5.2: the mix column sits inside the widened label strip, clear of
    /// both the caption column and the sync-lock button.
    #[test]
    fn the_mix_toggle_column_fits_between_the_caption_and_the_sync_lock() {
        assert!((TRACK_LABEL_WIDTH - 96.0).abs() < f32::EPSILON);
        let lane = egui::Rect::from_min_size(
            egui::pos2(0.0, 0.0),
            egui::vec2(TRACK_LABEL_WIDTH, size::TRACK_HEIGHT),
        );
        let column_left = mix_toggle_column_x(lane);
        assert!(
            (column_left - 40.0).abs() < f32::EPSILON,
            "the mix column starts at x = 40; it starts at {column_left}"
        );
        assert!(
            (column_left + size::ICON_SM - 54.0).abs() < f32::EPSILON,
            "the mix column ends at x = 54; it ends at {}",
            column_left + size::ICON_SM
        );
        assert!(
            column_left + size::ICON_SM <= 62.0,
            "the toggles must not overlap the sync-lock button, which starts at x = 62"
        );
        assert!(
            column_left >= space::TWO + size::ICON_SM,
            "the caption and kind icon keep their column"
        );
    }

    fn linked_fixture() -> Document {
        let fps = Rational::new(30, 1).unwrap();
        let asset = MediaAsset {
            remote_locator: None,
            id: AssetId(1),
            path: PathBuf::from("linked.mp4"),
            name: "linked.mp4".to_owned(),
            duration: TimeCode(120),
            fps,
            kind: MediaKind::AudioVideo,
            resolution: Some((1_920, 1_080)),
            source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
            color_description: kinewright_core::ColorDescription::default(),
            hdr_source_metadata: Vec::new(),
            assumed_from: None,
        };
        let clip = |id, track_start| Clip {
            enabled: true,
            enabled_curve: None,
            id: ClipId(id),
            asset: asset.id,
            source_range: TimeCode(0)..TimeCode(30),
            content: kinewright_core::ClipContent::Media,
            timeline_start: TimeCode(track_start),
            effects: Vec::new(),
            transition_in: None,
            link: Some(LinkId(7)),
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
        };
        Document {
            investigator: None,
            imported_from: Vec::new(),
            motion_tracks: std::collections::BTreeMap::new(),
            composites: Vec::new(),
            opened: None,
            catalog: kinewright_core::MediaCatalog::default(),
            audio_mix: kinewright_core::AudioMix::default(),
            color_context: kinewright_core::ColorContext::default(),
            tracks: vec![
                Track {
                    id: TrackId(1),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: vec![clip(1, 0)],
                },
                Track {
                    id: TrackId(2),
                    kind: TrackKind::Audio,
                    name: None,
                    sync_lock: true,
                    clips: vec![clip(2, 0)],
                },
            ],
            media_pool: vec![asset],
            markers: Vec::new(),
            fps,
            resolution: (1_920, 1_080),
            lut_assets: Vec::new(),
            model_assets: Vec::new(),
            blender_scenes: Vec::new(),
            duration: TimeCode(30),
        }
    }

    #[test]
    // This test checks the same intentional frame-to-pixel projection as tick_density.
    #[allow(clippy::cast_precision_loss)]
    fn ruler_density_keeps_labels_and_minor_ticks_readable() {
        for rate in [24, 25, 30, 60] {
            let fps = Rational::new(rate, 1).unwrap();
            for zoom in [0.25, 0.75, 1.0, 6.0, 20.0] {
                let (major, minor) = tick_density(zoom, fps);
                assert!(major as f32 * zoom >= 72.0);
                assert!(minor as f32 * zoom >= 8.0);
                assert_eq!(major % minor, 0);
                assert!(i64::from(rate) % major == 0 || major % i64::from(rate) == 0);
            }
        }
    }

    #[test]
    fn ruler_keeps_scrolled_timecodes_clear_of_the_playhead_and_markers() {
        let ctx = egui::Context::default();
        theme::install(&ctx);
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 120.0));
        let viewport = egui::Rect::from_x_y_ranges(8.5..=320.0, rect.y_range());
        let fps = Rational::new(25, 1).unwrap();
        let (major, minor) = tick_density(0.75, fps);
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let painter = ui.painter_at(viewport);
            paint_ruler(&painter, rect, viewport, 0.75, fps, 1200, major, minor);
            paint_project_marker(&painter, rect, 165, 1, true, false, 0.75);
            paint_playhead(&painter, rect, rect, 210.0);
        });
        let marks: Vec<_> = output
            .shapes
            .iter()
            .filter(|mark| matches!(mark.shape, egui::Shape::Path(_)))
            .map(|mark| mark.shape.visual_bounding_rect())
            .collect();
        assert_eq!(marks.len(), 2);
        let ruler =
            egui::Rect::from_min_size(rect.min, egui::vec2(rect.width(), size::RULER_HEIGHT));
        assert!(
            marks.iter().all(|mark| ruler.contains_rect(*mark)),
            "{marks:?}"
        );
        let mut labels = Vec::new();
        for shape in &output.shapes {
            if let egui::Shape::Text(text) = &shape.shape {
                let bounds = text.galley.rect.translate(text.pos.to_vec2());
                assert!(
                    viewport.contains_rect(bounds),
                    "clipped timecode at {bounds:?}"
                );
                for mark in &marks {
                    assert!(
                        !text.visual_bounding_rect().intersects(*mark),
                        "ruler text {bounds:?} overlaps indicator {mark:?}"
                    );
                }
                labels.push(text.galley.text());
            }
        }
        assert_eq!(labels, ["00:00:05:00", "00:00:10:00"]);
    }

    #[test]
    fn timecode_uses_hour_minute_second_frame_fields() {
        let fps = Rational::new(30, 1).unwrap();
        assert_eq!(format_timecode(TimeCode(0), fps), "00:00:00:00");
        assert_eq!(format_timecode(TimeCode(108_029), fps), "01:00:00:29");
    }

    #[test]
    fn freeze_at_playhead_builds_one_split_gap_add_batch_and_one_undo_reverts_it() {
        use kinewright_core::{Command, Event};
        use kinewright_project::operation_actor::Core;

        let mut document = linked_fixture();
        document.tracks.truncate(1);
        let operations = freeze_frame_operations(&document, TimeCode(10)).unwrap();
        assert_eq!(
            operations,
            vec![
                Operation::SplitClip {
                    clip: ClipId(1),
                    at: TimeCode(10),
                },
                Operation::RippleInsertGap {
                    track: TrackId(1),
                    at: TimeCode(10),
                    duration: TimeCode(60),
                },
                Operation::AddFreezeFrame {
                    track: TrackId(1),
                    at: TimeCode(10),
                    duration: TimeCode(60),
                    asset: AssetId(1),
                    source_frame: TimeCode(10),
                },
            ]
        );

        let core = Core::for_test(document.clone()).unwrap();
        core.request(Command::DoBatch(operations)).unwrap();
        let undone = match core.request(Command::Undo).unwrap() {
            Event::DocumentChanged { doc, .. } => doc,
            other => panic!("unexpected event: {other:?}"),
        };
        assert_eq!(undone.as_ref(), &document);
    }

    #[test]
    fn freeze_at_clip_start_skips_split_and_requires_media_under_playhead() {
        let document = linked_fixture();
        assert_eq!(
            freeze_frame_operations(&document, TimeCode::ZERO).unwrap(),
            vec![
                Operation::RippleInsertGap {
                    track: TrackId(1),
                    at: TimeCode::ZERO,
                    duration: TimeCode(60),
                },
                Operation::AddFreezeFrame {
                    track: TrackId(1),
                    at: TimeCode::ZERO,
                    duration: TimeCode(60),
                    asset: AssetId(1),
                    source_frame: TimeCode::ZERO,
                },
            ]
        );
        assert_eq!(
            freeze_frame_operations(&document, TimeCode(30)).unwrap_err(),
            "A media clip is required under the playhead"
        );
    }

    /// A linked recording draws its waveform and level line on the clip that
    /// plays its sound, and nowhere else.
    #[test]
    fn a_picture_only_clip_has_no_sound_band() {
        let mut document = linked_fixture();
        let operation = Operation::LinkClips {
            clips: vec![ClipId(1), ClipId(2)],
        };
        operation.apply(&mut document).unwrap();
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(200.0, 60.0));
        let band = |track: &Track| {
            let kind = band_kind(track.kind, &track.clips[0], &document.media_pool[0]);
            envelope_band_rect(rect, kind)
        };
        assert_eq!(band(&document.tracks[0]), None);
        assert_eq!(
            band(&document.tracks[1]),
            envelope_band_rect(rect, MediaKind::Audio)
        );
    }

    #[test]
    fn snapping_prefers_closest_clip_edge_and_respects_screen_tolerance() {
        let candidates = [100, 240];
        assert_eq!(nearest_snap(97, &candidates, 2.0), (100, Some(100)));
        assert_eq!(nearest_snap(80, &candidates, 2.0), (80, None));
        assert_eq!(snap_move(191, 50, &candidates, 2.0), (190, Some(240)));
    }

    #[test]
    fn snapping_candidates_include_markers_and_other_tracks() {
        let bounds = [
            ClipBounds {
                id: ClipId(1),
                start: 10,
                end: 40,
            },
            ClipBounds {
                id: ClipId(2),
                start: 60,
                end: 90,
            },
        ];
        let markers = [
            Marker {
                id: MarkerId(3),
                position: TimeCode(50),
                label: "Review".to_owned(),
                color_token: 0,
            },
            Marker {
                id: MarkerId(4),
                position: TimeCode(75),
                label: "__kinewright_reframe_subject_v1:sidecar".to_owned(),
                color_token: 0,
            },
        ];
        assert_eq!(
            snap_candidates(&bounds, &markers, ClipId(1), 25),
            vec![25, 50, 60, 90]
        );
    }

    #[test]
    fn reframe_provenance_markers_are_not_editorial_or_snap_targets() {
        let editorial = Marker {
            id: MarkerId(3),
            position: TimeCode(50),
            label: "Review".to_owned(),
            color_token: 0,
        };
        let internal = Marker {
            id: MarkerId(4),
            position: TimeCode(75),
            label: "__kinewright_reframe_subject_v1:sidecar".to_owned(),
            color_token: 0,
        };
        assert!(!is_internal_marker(&editorial));
        assert!(is_internal_marker(&internal));

        let markers = [editorial, internal];
        let bounds = [ClipBounds {
            id: ClipId(1),
            start: 10,
            end: 40,
        }];
        assert_eq!(
            marker_snap_candidates(&bounds, &markers, MarkerId(3), 25),
            vec![25, 10, 40]
        );
    }

    #[test]
    fn linked_move_trim_and_delete_expand_to_atomic_batch_members() {
        let document = linked_fixture();
        assert_eq!(
            linked_moves(&document, ClipId(1), TrackId(1), TimeCode(10)),
            vec![
                ClipMove {
                    clip: ClipId(1),
                    to_track: TrackId(1),
                    to: TimeCode(10),
                },
                ClipMove {
                    clip: ClipId(2),
                    to_track: TrackId(2),
                    to: TimeCode(10),
                },
            ]
        );
        assert_eq!(
            linked_trim_operations(
                &document,
                ClipId(1),
                TimeCode(5)..TimeCode(30),
                TrimEdge::Left,
            )
            .unwrap(),
            vec![
                Operation::TrimClip {
                    clip: ClipId(1),
                    new_source: TimeCode(5)..TimeCode(30),
                },
                Operation::TrimClip {
                    clip: ClipId(2),
                    new_source: TimeCode(5)..TimeCode(30),
                },
            ]
        );
        assert_eq!(
            linked_delete_operations(&document, ClipId(1), true),
            vec![
                Operation::DeleteClip { clip: ClipId(2) },
                Operation::RippleDeleteClip { clip: ClipId(1) },
            ]
        );
    }

    #[test]
    fn linked_transition_operations_replace_each_member_in_one_batch() {
        let mut document = linked_fixture();
        document.tracks[0].clips[0].transition_in = Some(Transition {
            name: "crossfade".into(),
            duration: TimeCode(6),
        });
        let replacement = Transition {
            name: "fade_from_white".into(),
            duration: TimeCode(12),
        };

        assert_eq!(
            linked_transition_operations(&document, ClipId(1), Some(&replacement)),
            vec![
                Operation::RemoveTransition { clip: ClipId(1) },
                Operation::AddTransition {
                    clip: ClipId(1),
                    transition: replacement.clone(),
                },
                Operation::AddTransition {
                    clip: ClipId(2),
                    transition: replacement,
                },
            ]
        );
        assert_eq!(
            linked_transition_operations(&document, ClipId(1), None),
            vec![Operation::RemoveTransition { clip: ClipId(1) }]
        );
    }

    #[test]
    fn clip_speed_operations_open_a_gap_only_when_growth_collides() {
        let fps = Rational::new(30, 1).unwrap();
        let mut document = Document {
            fps,
            ..Document::default()
        };
        document.media_pool.push(MediaAsset {
            remote_locator: None,
            id: AssetId(1),
            path: std::path::PathBuf::from("speed.mp4"),
            name: "speed.mp4".to_owned(),
            duration: TimeCode(300),
            fps,
            kind: MediaKind::Video,
            resolution: Some((1_920, 1_080)),
            source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
            color_description: kinewright_core::ColorDescription::default(),
            hdr_source_metadata: Vec::new(),
            assumed_from: None,
        });
        document.tracks.push(Track {
            id: TrackId(1),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![
                Clip {
                    enabled: true,
                    enabled_curve: None,
                    id: ClipId(1),
                    asset: AssetId(1),
                    source_range: TimeCode(0)..TimeCode(30),
                    content: ClipContent::Media,
                    timeline_start: TimeCode::ZERO,
                    effects: Vec::new(),
                    transition_in: None,
                    link: None,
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
                },
                Clip {
                    enabled: true,
                    enabled_curve: None,
                    id: ClipId(2),
                    asset: AssetId(1),
                    source_range: TimeCode(60)..TimeCode(90),
                    content: ClipContent::Media,
                    timeline_start: TimeCode(30),
                    effects: Vec::new(),
                    transition_in: None,
                    link: None,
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
                },
            ],
        });
        document.duration = TimeCode(60);

        // Slowing clip 1 to half speed doubles it into clip 2: gap first.
        assert_eq!(
            clip_speed_operations(&document, ClipId(1), 50).unwrap(),
            vec![
                Operation::RippleInsertGap {
                    track: TrackId(1),
                    at: TimeCode(30),
                    duration: TimeCode(30),
                },
                Operation::SetClipSpeed {
                    clip: ClipId(1),
                    speed_percent: 50,
                },
            ]
        );
        // Speeding up shrinks and needs no gap.
        assert_eq!(
            clip_speed_operations(&document, ClipId(1), 200).unwrap(),
            vec![Operation::SetClipSpeed {
                clip: ClipId(1),
                speed_percent: 200,
            }]
        );
        // The trailing clip grows into open space: no gap needed either.
        assert_eq!(
            clip_speed_operations(&document, ClipId(2), 50).unwrap(),
            vec![Operation::SetClipSpeed {
                clip: ClipId(2),
                speed_percent: 50,
            }]
        );
    }

    /// A band of the exact geometry §5.1's cases produce, at a clip width that
    /// makes the mapping rect 240 px wide.
    fn envelope_test_band(track_height: f32, kind: MediaKind) -> egui::Rect {
        let lane = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(400.0, track_height));
        let clip_rect = egui::Rect::from_min_size(
            egui::pos2(lane.left(), lane.top() + space::ONE),
            egui::vec2(244.0, lane.height() - space::TWO),
        );
        envelope_band_rect(clip_rect, kind).expect("an audio clip has a band")
    }

    fn envelope_curve(keys: &[(i64, i64)]) -> AutomationCurve {
        AutomationCurve {
            motion: None,
            keyframes: keys
                .iter()
                .map(|(at, value)| Keyframe {
                    at: TimeCode(*at),
                    value: *value,
                    interpolation: kinewright_core::KeyframeInterpolation::Linear,
                    tangent_in: 0,
                    tangent_out: 0,
                })
                .collect(),
        }
    }

    /// Every circle and every stroked path one paint pass emitted.
    ///
    /// Shared by the envelope's paint tests: `Shape::Vec` nests, so the walk is
    /// recursive and worth writing once.
    fn collect_envelope_shapes(
        shape: &egui::epaint::Shape,
        circles: &mut Vec<(f32, egui::Color32)>,
        lines: &mut Vec<(Vec<egui::Pos2>, f32, egui::Color32)>,
    ) {
        match shape {
            egui::epaint::Shape::Circle(circle) => circles.push((circle.radius, circle.fill)),
            egui::epaint::Shape::Path(path) => {
                if let egui::epaint::ColorMode::Solid(color) = path.stroke.color {
                    lines.push((path.points.clone(), path.stroke.width, color));
                }
            }
            egui::epaint::Shape::Vec(shapes) => {
                for shape in shapes {
                    collect_envelope_shapes(shape, circles, lines);
                }
            }
            _ => {}
        }
    }

    /// AU4 §7 B1: the four pure mappings, with no window.
    ///
    /// The three band heights are exactly 38.00, 18.88 and 10.00 px, so
    /// 520 / 18.88 = 27.54 and an equality assert on 27.5 would fail; the
    /// resolutions are asserted within ±0.1 and printed.
    #[test]
    fn envelope_mappings_round_trip_and_place_unity_at_23_percent() {
        let band = envelope_test_band(size::TRACK_HEIGHT, MediaKind::Audio);
        assert!(
            (band.width() - 240.0).abs() < f32::EPSILON,
            "the mapping rect is 240 px wide; it is {}",
            band.width()
        );
        let duration = TimeCode(300);
        for frame in 0..duration.0 {
            let at = TimeCode(frame);
            let x = envelope_local_frame_to_x(band, duration, at);
            assert_eq!(
                envelope_x_to_local_frame(band, duration, x),
                at,
                "frame {frame} of a 300-frame clip round-trips through a 240 px rect"
            );
        }

        let unity = envelope_value_to_y(band, 0);
        let fraction = (unity - band.top()) / band.height();
        assert!(
            (fraction - 0.231).abs() <= 0.001,
            "unity sits at (120 - 0) / 520 = 23.1 % from the top; it sits at {fraction}"
        );
        assert_eq!(
            envelope_y_to_value(band, unity),
            0,
            "and maps back to unity"
        );
        assert!(
            (envelope_value_to_y(band, ENVELOPE_DISPLAY_MIN_TENTH_DB - 1) - band.bottom()).abs()
                < f32::EPSILON,
            "-401 clamps to the bottom edge"
        );
        assert!(
            (envelope_value_to_y(band, ENVELOPE_DISPLAY_MAX_TENTH_DB + 1) - band.top()).abs()
                < f32::EPSILON,
            "121 clamps to the top edge"
        );

        for (label, height, expected) in [
            ("a pure-audio clip on a 72 px track", 38.00_f32, 13.7_f32),
            ("an audio+video clip on a 72 px track", 18.88, 27.5),
            ("a pure-audio clip on the 44 px minimum track", 10.00, 52.0),
        ] {
            let case = match (height, label.contains("audio+video")) {
                (_, true) => envelope_test_band(size::TRACK_HEIGHT, MediaKind::AudioVideo),
                (h, false) if (h - 38.00).abs() < 0.01 => {
                    envelope_test_band(size::TRACK_HEIGHT, MediaKind::Audio)
                }
                _ => envelope_test_band(44.0, MediaKind::Audio),
            };
            assert!(
                (case.height() - height).abs() <= 0.01,
                "{label} gives a {height} px band; it gave {}",
                case.height()
            );
            #[allow(clippy::cast_precision_loss)]
            let resolution = ENVELOPE_DISPLAY_SPAN_TENTH_DB as f32 / case.height();
            println!(
                "AU4_ENVELOPE_RESOLUTION case={label} band_px={} tenth_db_per_px={resolution}",
                case.height()
            );
            assert!(
                (resolution - expected).abs() <= 0.1,
                "{label} resolves at {expected} tenth-dB per logical pixel; it resolved at {resolution}"
            );
        }

        assert!(
            envelope_band_rect(
                egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(240.0, 64.0)),
                MediaKind::Video
            )
            .is_none(),
            "a Video asset has no band, and a Title or Freeze clip reaches this with no kind at all"
        );
    }

    /// AU4 §7 B2: the hit radius, the allocation floor, and the trim handles.
    #[test]
    fn envelope_hit_stays_inside_nine_pixels_and_off_both_trim_handles() {
        let band = envelope_test_band(size::TRACK_HEIGHT, MediaKind::Audio);
        let key = band.center();
        assert_eq!(
            envelope_hit(&[key], band, key + egui::vec2(9.0, 0.0)),
            Some(0),
            "a key is found within 9.0"
        );
        assert_eq!(
            envelope_hit(&[key], band, key + egui::vec2(9.1, 0.0)),
            None,
            "and not at 9.1"
        );
        assert!(envelope_near_curve(
            &[key, key + egui::vec2(80.0, 0.0)],
            band,
            key + egui::vec2(40.0, 8.0)
        ));
        assert!(!envelope_near_curve(
            &[key, key + egui::vec2(80.0, 0.0)],
            band,
            key + egui::vec2(40.0, 10.0)
        ));

        // Rule 97: no hit-testing at all under 24 px of clip width.
        assert!(
            envelope_is_offered(TimeCode(30), 0.8, true),
            "24 px of clip is offered"
        );
        assert!(
            !envelope_is_offered(TimeCode(30), 0.79, true),
            "23.7 px of clip is not"
        );

        let clip_rect = egui::Rect::from_min_size(egui::pos2(100.0, 20.0), egui::vec2(244.0, 64.0));
        let body_rect = egui::Rect::from_min_max(
            egui::pos2(clip_rect.left() + EDGE_HANDLE_WIDTH, clip_rect.top()),
            egui::pos2(clip_rect.right() - EDGE_HANDLE_WIDTH, clip_rect.bottom()),
        );
        let band = envelope_band_rect(clip_rect, MediaKind::Audio).unwrap();
        let interact = envelope_interact_rect(band, body_rect);
        assert!(
            interact.left() >= body_rect.left() && interact.right() <= body_rect.right(),
            "the envelope interact never overlaps either 6 px trim handle in x: {interact:?}"
        );
        let probe = egui::pos2(clip_rect.left() + 2.0, band.center().y + 3.0);
        let left_handle = egui::Rect::from_min_max(
            clip_rect.min,
            egui::pos2(clip_rect.left() + EDGE_HANDLE_WIDTH, clip_rect.bottom()),
        );
        assert!(
            left_handle.contains(probe),
            "the probe is on the left handle"
        );
        assert!(
            !interact.contains(probe),
            "and the envelope interact does not cover it"
        );
    }

    /// AU4 §7 B3: the three gesture rules, pure, over the whole key list.
    #[test]
    fn envelope_gesture_rules_are_pure_over_the_key_list() {
        let curve = envelope_curve(&[(0, 0), (60, -200), (120, 0)]);
        let duration = TimeCode(180);

        // Insert takes the curve's current value at the snapped frame.
        let inserted = envelope_insert_key(&curve, TimeCode(30));
        assert_eq!(inserted.len(), 4);
        assert_eq!(inserted[1].at, TimeCode(30));
        assert_eq!(inserted[1].value, curve.value_at(TimeCode(30)).unwrap());
        assert_eq!(
            envelope_insert_key(&curve, TimeCode(60)),
            curve.keyframes,
            "a frame that already carries a key is left alone"
        );

        let far = envelope_move_key(&curve.keyframes, 1, TimeCode(500), 999, duration);
        assert_eq!(
            far[1].at,
            TimeCode(119),
            "x stops one frame short of its neighbour"
        );
        assert_eq!(
            far[1].value,
            i64::from(TRACK_MIX_GAIN_MAX),
            "y clamps to +120"
        );
        let low = envelope_move_key(&curve.keyframes, 1, TimeCode(-9), -9_999, duration);
        assert_eq!(
            low[1].at,
            TimeCode(1),
            "and one frame past the one before it"
        );
        assert_eq!(
            low[1].value,
            i64::from(TRACK_MIX_GAIN_MIN),
            "y clamps to -600"
        );
        let last = envelope_move_key(&curve.keyframes, 2, TimeCode(9_999), 0, duration);
        assert_eq!(
            last[2].at,
            TimeCode(179),
            "the last key stops at duration - 1"
        );

        // Remove drops one key; the last one cannot be removed.
        let removed = envelope_remove_key(&curve.keyframes, 1).expect("three keys leave two");
        assert_eq!(removed.len(), 2);
        assert_eq!(removed[1].at, TimeCode(120));
        let only = envelope_curve(&[(0, 0)]);
        assert!(
            envelope_remove_key(&only.keyframes, 0).is_none(),
            "the last key cannot be removed: clearing is the inspector's `Clear`"
        );
    }

    /// AU4 §7 B3 and rules 96/103: a snapped insert lands on a project frame
    /// converted by subtracting `timeline_start`, and Alt bypasses snapping
    /// through the existing frame-level flag.
    #[test]
    fn envelope_snapping_runs_on_project_frames_and_alt_bypasses_it() {
        let band = envelope_test_band(size::TRACK_HEIGHT, MediaKind::Audio);
        let duration = TimeCode(300);
        let clip_start = TimeCode(40);
        // A guide at project frame 100 is clip-local frame 60.
        let candidates = [100_i64];
        let x = envelope_local_frame_to_x(band, duration, TimeCode(58));
        let (snapped, guide) =
            envelope_snapped_local_frame(band, clip_start, duration, x, &candidates, 1.0, false);
        assert_eq!(snapped, TimeCode(60), "the guide at project frame 100 wins");
        assert_eq!(
            guide,
            Some(100),
            "and paints through the existing snap path"
        );
        let (raw, guide) =
            envelope_snapped_local_frame(band, clip_start, duration, x, &candidates, 1.0, true);
        assert_eq!(raw, TimeCode(58), "Alt bypasses snapping on envelope keys");
        assert_eq!(guide, None, "and paints no guide");
    }

    /// AU4 §7 B4: one rubber-band drag is one undo entry, on the
    /// `a_coalesced_bus_fader_drag_is_one_undo_entry` template
    /// (`au2_core.rs:1387`).
    #[test]
    fn a_coalesced_envelope_drag_is_one_undo_entry() {
        use kinewright_core::{Command, Event};
        use kinewright_project::operation_actor::Core;

        let mut document = linked_fixture();
        document.tracks[1].clips[0].audio_gain_curve =
            Some(Box::new(envelope_curve(&[(0, 0), (20, 0)])));
        let clip = document.tracks[1].clips[0].id;
        let key = kinewright_core::envelope_coalesce_key(clip);
        assert_eq!(key, format!("envelope:{clip}"));
        let core = Core::for_test(document.clone()).unwrap();

        let duration = TimeCode(30);
        let stored = document.tracks[1].clips[0]
            .audio_gain_curve
            .clone()
            .unwrap();
        let mut last = None;
        for step in 1..=10_i64 {
            let moved = envelope_move_key(
                &stored.keyframes,
                1,
                TimeCode(20),
                i32::try_from(-step * 10).unwrap(),
                duration,
            );
            let Event::DocumentChanged { doc, .. } = core
                .request(Command::DoBatchCoalesced {
                    operations: vec![envelope_operation(clip, moved)],
                    coalesce_key: format!("{key}#1"),
                })
                .unwrap()
            else {
                panic!("a coalesced envelope batch should be accepted");
            };
            last = Some(doc);
        }
        let last = last.unwrap();
        assert_eq!(
            last.tracks[1].clips[0]
                .audio_gain_curve
                .as_ref()
                .unwrap()
                .keyframes[1]
                .value,
            -100
        );
        let Event::DocumentChanged { doc, .. } = core.request(Command::Undo).unwrap() else {
            panic!("the gesture should be undoable");
        };
        assert_eq!(
            doc.as_ref(),
            &document,
            "one undo restores the pre-gesture document: ten drag frames are one entry"
        );

        // A frame whose recomputed curve equals the document writes nothing.
        let settled = envelope_move_key(&stored.keyframes, 1, TimeCode(20), 0, duration);
        assert_eq!(
            settled, stored.keyframes,
            "a frame that asks for the values the document already holds is not an edit"
        );

        // And a discrete edit in the same frame drops the key.
        let mut edits = crate::inspector_ui::InspectorEdits::default();
        edits.extend_live(
            vec![envelope_operation(clip, stored.keyframes.clone())],
            key.clone(),
        );
        assert_eq!(edits.coalesce_key(), Some(key.as_str()));
        edits.push(envelope_operation(clip, stored.keyframes.clone()));
        assert_eq!(
            edits.coalesce_key(),
            None,
            "a frame that also carries a discrete edit drops the key"
        );
    }

    /// AU4 §7 B4 (rule 105): the regression risk of grafting `InspectorEdits`
    /// into `timeline()` is that a clip move, a trim, a marker drag or a
    /// playhead drag starts filing per-frame batches. `timeline()` therefore
    /// owns exactly one `InspectorEdits`, submits it once, and never reaches
    /// the live path under any key but the envelope's — plus, since MO1 R24,
    /// the opacity band's, which files through the same accumulator under its
    /// own key.
    #[test]
    fn the_timeline_has_exactly_one_coalescing_path_and_the_envelope_owns_it() {
        const FILE: &str = include_str!("timeline_ui.rs");
        let source = FILE
            .split_once("\n#[cfg(test)]")
            .expect("timeline_ui.rs has a test module")
            .0;
        assert_eq!(
            source.matches("InspectorEdits::default()").count(),
            3,
            "the timeline gains ONE `InspectorEdits` for the envelope and AU5's two \
             discrete room-tone paths, and nothing else"
        );
        assert_eq!(
            source.matches("submit_inspector_edits(").count(),
            3,
            "and each submits exactly once"
        );
        for live in ["extend_live(", "push_live("] {
            for (index, _) in source.match_indices(live) {
                let window = &source[index..(index + 240).min(source.len())];
                assert!(
                    window.contains("envelope_coalesce_key")
                        || window.contains("opacity_coalesce_key"),
                    "every live write in the timeline is the envelope's or the band's: {live}"
                );
            }
        }
        assert!(
            source.matches("pending_operations = ").count() >= 5,
            "the discrete edits here still go through `pending_operations`; clip and \
             marker drags are committed by `drag.rs`, once, on release"
        );
    }

    /// AU4 §7 B5: a painted frame of the band writes no operation and paints
    /// the polyline and its points at the contract's radii, in `ACCENT` when
    /// the clip is selected and `TEXT_PRIMARY_64` otherwise.
    #[test]
    fn a_painted_envelope_writes_nothing_and_draws_its_points_and_line() {
        let curve = envelope_curve(&[(0, 0), (15, -200), (29, 0)]);
        for (selected, expected) in [(false, color::TEXT_PRIMARY_64), (true, color::ACCENT)] {
            let ctx = egui::Context::default();
            crate::theme::install(&ctx);
            let band = envelope_test_band(size::TRACK_HEIGHT, MediaKind::Audio);
            let output = ctx.run_ui(egui::RawInput::default(), |ui| {
                paint_clip_envelope(
                    ui.painter(),
                    band,
                    TimeCode(30),
                    &curve.keyframes,
                    0,
                    selected,
                );
            });
            let mut circles = Vec::new();
            let mut lines = Vec::new();
            for clipped in &output.shapes {
                collect_envelope_shapes(&clipped.shape, &mut circles, &mut lines);
            }
            assert_eq!(circles.len(), 3, "one point per key");
            for (radius, fill) in &circles {
                assert!((radius - ENVELOPE_POINT_RADIUS).abs() < f32::EPSILON);
                assert_eq!(*fill, expected);
            }
            assert!(
                lines.iter().any(
                    |(_, width, tint)| (width - ENVELOPE_STROKE).abs() < f32::EPSILON
                        && *tint == expected
                ),
                "the polyline is 1.6 px in {expected:?}; it painted {lines:?}"
            );
        }
        assert!(
            (ENVELOPE_HIT_RADIUS - crate::curve_editor_widget::HIT_RADIUS).abs() < f32::EPSILON
                && (ENVELOPE_POINT_RADIUS - crate::curve_editor_widget::POINT_RADIUS).abs()
                    < f32::EPSILON
                && (ENVELOPE_STROKE - crate::curve_editor_widget::CURVE_STROKE).abs()
                    < f32::EPSILON,
            "the three literals are the curve editor's own, reused rather than re-invented"
        );
    }

    /// AU4 §7 B6: the `Envelopes` toggle is session state, defaults on, and
    /// when off nothing paints and no interact is allocated.
    #[test]
    fn the_envelopes_toggle_is_session_state_that_defaults_on() {
        assert!(
            envelope_is_offered(TimeCode(30), 6.0, true),
            "the overlay is offered on an ordinary clip"
        );
        assert!(
            !envelope_is_offered(TimeCode(30), 6.0, false),
            "and hidden, with all its hit-testing, when the toggle is off"
        );
        let session = include_str!("project.rs");
        assert!(
            session.contains("show_envelopes: bool"),
            "the toggle lives beside `pixels_per_frame` on the session, not on the document"
        );
        assert!(session.contains("show_envelopes: true"), "and defaults on");
    }

    /// AU4 §7 B14: the timeline's first `include_str!` docs pin.
    #[test]
    fn the_design_note_states_the_timeline_envelope_rules() {
        const DESIGN: &str = include_str!("../../../docs/DESIGN.md");
        let timeline = DESIGN
            .split_once("### Timeline")
            .expect("DESIGN.md has a Timeline section")
            .1
            .split_once("\n### ")
            .expect("the Timeline section ends at the next heading")
            .0;
        // The file is hard-wrapped, so each phrase is one that fits a line.
        for expected in [
            "gain envelope",
            "`band.shrink2(vec2(2, 4))`, the same rect the waveform uses",
            "9 point hit radius",
            "3.5 point handles on a 1.6 point line",
            "`Envelopes` toolbar toggle",
            "Alt bypasses snapping on envelope keys as it does everywhere",
            "−40 to +12 dB",
            "Delete or Backspace over a key removes the key, not the clip",
            "a click on that line lands the first key there, holding that gain",
            "the band is the coarse gesture and the inspector's keyframe list is the exact one",
            // AU5 §6.5 rule 133: the `Room tone` button.
            "A `Room tone` toolbar button sits beside `Envelopes`",
            "grey until a clip is",
            "selected and that clip's track has a gap in it",
            "fills the gap nearest the",
            "playhead on that track",
            "butt joins and",
            "captures from that track's longest silence the first time it is",
            "Leading and interior gaps only",
            "The result is an ordinary clip",
            "trims, splits and",
            "deletes like any other, and deleting it brings the gap warning back",
            "one undo entry",
        ] {
            assert!(
                timeline.contains(expected),
                "DESIGN.md's Timeline section must state: {expected}"
            );
        }
    }

    /// AU4 §5.1 rule 101 (AU4 §0 E49): Delete arbitrates between the hovered
    /// envelope key and the selected clip.
    ///
    /// `keyboard_shortcuts` runs before the timeline paints, so the whole
    /// question is decided by [`envelope_delete_action`] against the report the
    /// timeline left last frame. Both directions are proven here: a hovered key
    /// yields a `SetClipGainEnvelope` that keeps the clip, and no hover yields
    /// `Clip`, which is the old `delete_selected` path untouched.
    #[test]
    fn delete_over_a_hovered_envelope_key_removes_the_key_and_not_the_clip() {
        let mut document = linked_fixture();
        document.tracks[1].clips[0].audio_gain_curve =
            Some(Box::new(envelope_curve(&[(0, 0), (15, -200), (29, 0)])));
        let clip = document.tracks[1].clips[0].id;

        // No band hovered: Delete still deletes the selected clip.
        assert_eq!(
            envelope_delete_action(&document, None),
            EnvelopeDelete::Clip,
            "with nothing hovered Delete is the clip delete it has always been"
        );

        let hovered = envelope_delete_action(&document, Some(EnvelopeHover { clip, index: 1 }));
        let EnvelopeDelete::RemoveKey { clip: target, keys } = hovered else {
            panic!("a hovered key is removed, not the clip: {hovered:?}");
        };
        assert_eq!(target, clip, "the removal names the hovered clip");
        // The one operation `remove_hovered_envelope_key` sends for it.
        let operation = envelope_operation(target, keys);
        assert!(
            matches!(
                &operation,
                Operation::SetClipGainEnvelope { clip: target, curve: Some(_) } if *target == clip
            ),
            "the removal is one `SetClipGainEnvelope` on the hovered clip: {operation:?}"
        );
        let clips_before = document
            .tracks
            .iter()
            .map(|track| track.clips.len())
            .sum::<usize>();
        let mut applied = document.clone();
        kinewright_core::apply_batch(&mut applied, std::slice::from_ref(&operation))
            .expect("removing one key is a valid operation");
        assert_eq!(
            applied
                .tracks
                .iter()
                .map(|track| track.clips.len())
                .sum::<usize>(),
            clips_before,
            "no clip is deleted"
        );
        let remaining = applied
            .clip(clip)
            .and_then(|clip| clip.audio_gain_curve.as_deref())
            .expect("the envelope survives");
        assert_eq!(
            remaining
                .keyframes
                .iter()
                .map(|key| key.at.0)
                .collect::<Vec<_>>(),
            vec![0, 29],
            "and exactly the hovered key is gone"
        );

        let mut single = document.clone();
        single.tracks[1].clips[0].audio_gain_curve = Some(Box::new(envelope_curve(&[(0, 0)])));
        assert_eq!(
            envelope_delete_action(&single, Some(EnvelopeHover { clip, index: 0 })),
            EnvelopeDelete::RefuseLastKey,
            "the last key stays"
        );

        let mut cleared = document.clone();
        cleared.tracks[1].clips[0].audio_gain_curve = None;
        assert_eq!(
            envelope_delete_action(&cleared, Some(EnvelopeHover { clip, index: 1 })),
            EnvelopeDelete::Clip,
            "a report whose curve is gone is not a veto"
        );

        let keys = include_str!("keys.rs");
        let envelope = keys
            .find("remove_hovered_envelope_key")
            .expect("`keyboard_shortcuts` consults the envelope report");
        let delete = keys
            .find("self.delete_selected()")
            .expect("`keyboard_shortcuts` still has its clip-delete path");
        assert!(
            envelope < delete,
            "the hovered-key branch is arbitrated before any `delete_selected`"
        );
        assert!(
            keys.contains("egui::Key::Backspace") && keys.contains("egui::Key::Delete"),
            "both keys reach it"
        );
        assert!(
            keys.contains("envelope_hover.take()"),
            "and the report is taken, so a frame in which the timeline does not draw \
             cannot leave a stale hover behind to swallow a later Delete"
        );
        assert!(
            keys.find("egui_wants_keyboard_input") < keys.find("remove_hovered_envelope_key"),
            "a Delete typed into a text field is still swallowed by the guard"
        );
        let timeline = include_str!("timeline_ui.rs");
        let sense = timeline
            .find("let sense = if keys.is_empty() {")
            .expect("the envelope interact picks its sense from the key list");
        assert!(
            timeline[sense..sense + 200].contains("egui::Sense::click()"),
            "the curve-free band senses clicks only"
        );
    }

    /// MO1 R23: one keyframe at `at` holding `value`.
    fn lane_key(at: i64, value: i64) -> Keyframe {
        Keyframe {
            at: TimeCode(at),
            value,
            interpolation: KeyframeInterpolation::Linear,
            tangent_in: 0,
            tangent_out: 0,
        }
    }

    /// MO1 R23: two effects sharing frame 15, a negative kept-outside key,
    /// and an `enabled` sibling key — the union's awkward cases in one.
    fn lane_effects_fixture() -> Vec<Effect> {
        vec![
            Effect {
                enabled: true,
                enabled_curve: None,
                id: EffectId(1),
                name: "transform".to_owned(),
                parameters: BTreeMap::new(),
                keyframes: BTreeMap::from([
                    (
                        "scale_fine_hundredths".to_owned(),
                        AutomationCurve {
                            motion: None,
                            keyframes: vec![lane_key(-20, 10_000), lane_key(0, 10_000)],
                        },
                    ),
                    (
                        "x_basis_points".to_owned(),
                        AutomationCurve {
                            motion: None,
                            keyframes: vec![lane_key(15, 800)],
                        },
                    ),
                ]),
            },
            Effect {
                enabled: true,
                enabled_curve: Some(AutomationCurve {
                    motion: None,
                    keyframes: vec![lane_key(29, 1)],
                }),
                id: EffectId(2),
                name: "opacity".to_owned(),
                parameters: BTreeMap::new(),
                keyframes: BTreeMap::from([(
                    "percent".to_owned(),
                    AutomationCurve {
                        motion: None,
                        keyframes: vec![lane_key(15, 100), lane_key(29, 90)],
                    },
                )]),
            },
        ]
    }

    /// MO1 R23: the lane unions every effect owner — param curves and
    /// `enabled` siblings — into distinct non-negative frames; negatives
    /// clip, and the clip's own enable curve stays out.
    #[test]
    fn key_lane_diamonds_union_owners_and_clip_negatives() {
        let mut document = linked_fixture();
        document.tracks[0].clips[0].effects = lane_effects_fixture();
        let clip = &document.tracks[0].clips[0];
        assert_eq!(key_lane_diamonds(clip, TimeCode(30)), [0, 15, 29]);

        let mut with_clip_curve = document.clone();
        with_clip_curve.tracks[0].clips[0].enabled_curve = Some(Box::new(AutomationCurve {
            motion: None,
            keyframes: vec![lane_key(7, 1)],
        }));
        assert_eq!(
            key_lane_diamonds(&with_clip_curve.tracks[0].clips[0], TimeCode(30)),
            [0, 15, 29],
            "the clip's own enable curve is not an effect key"
        );

        let mut bare = document.clone();
        bare.tracks[0].clips[0].effects = Vec::new();
        assert!(key_lane_diamonds(&bare.tracks[0].clips[0], TimeCode(30)).is_empty());
    }

    /// MO1 R23: the strip sits below the label, points map frames to x, and
    /// the hit keeps the AU4 9 px radius.
    #[test]
    fn key_lane_geometry_maps_frames_and_hits_within_nine_pixels() {
        let clip_rect =
            egui::Rect::from_min_size(egui::Pos2::new(100.0, 50.0), egui::vec2(300.0, 60.0));
        let strip = key_lane_strip(clip_rect);
        for (actual, expected) in [
            (strip.top(), 69.0),
            (strip.bottom(), 79.0),
            (strip.left(), 100.0),
            (strip.right(), 400.0),
        ] {
            assert!(
                (actual - expected).abs() < f32::EPSILON,
                "strip edge {actual} against {expected}"
            );
        }
        let points = key_lane_points(strip, clip_rect.left(), &[0, 15, 29], 6.0);
        assert_eq!(points.len(), 3);
        for (point, expected) in points
            .iter()
            .zip([(100.0, 74.0), (190.0, 74.0), (274.0, 74.0)])
        {
            assert!(
                (point.x - expected.0).abs() < f32::EPSILON
                    && (point.y - expected.1).abs() < f32::EPSILON,
                "diamond at {point:?} against {expected:?}"
            );
        }

        // On a diamond, and nearest-wins between two.
        assert_eq!(
            key_lane_hit(strip, &points, egui::pos2(190.0, 74.0)),
            Some(1)
        );
        assert_eq!(
            key_lane_hit(strip, &points, egui::pos2(186.0, 74.0)),
            Some(1)
        );
        assert_eq!(
            key_lane_hit(strip, &points, egui::pos2(100.0, 74.0)),
            Some(0)
        );
        // Past the 9 px radius: nothing.
        assert_eq!(
            key_lane_hit(strip, &points, egui::pos2(190.0, 74.0 + 9.1)),
            None
        );
        assert_eq!(key_lane_hit(strip, &points, egui::pos2(145.0, 74.0)), None);
        // Far below the strip: nothing, however close in x.
        assert_eq!(key_lane_hit(strip, &points, egui::pos2(190.0, 200.0)), None);
    }

    #[test]
    fn title_word_keys_show_on_the_lane_and_delete() {
        let mut document = linked_fixture();
        document.tracks[0].clips[0].content = ClipContent::Title(Title {
            text: "One two".into(),
            words_revealed_curve: Some(Box::new(AutomationCurve {
                motion: None,
                keyframes: vec![lane_key(-5, 0), lane_key(3, 0), lane_key(15, 2)],
            })),
            ..Title::default()
        });
        let clip = document.tracks[0].clips[0].id;
        assert_eq!(
            key_lane_diamonds(&document.tracks[0].clips[0], TimeCode(30)),
            [3, 15]
        );
        let delete = |document: &Document, frame| {
            key_lane_delete_operations(&key_lane_delete_action(
                document,
                Some(KeyLaneHover {
                    clip,
                    frame: TimeCode(frame),
                }),
            ))
        };
        assert_eq!(
            delete(&document, 3),
            [Operation::SetTitleRevealCurve {
                clip,
                curve: Some(AutomationCurve {
                    motion: None,
                    keyframes: vec![lane_key(-5, 0), lane_key(15, 2)],
                }),
            }]
        );
        assert!(delete(&document, 4).is_empty(), "no key, so the clip goes");

        let ClipContent::Title(title) = &mut document.tracks[0].clips[0].content else {
            unreachable!("the clip is the title set above");
        };
        title.words_revealed_curve = Some(Box::new(AutomationCurve {
            motion: None,
            keyframes: vec![lane_key(15, 2)],
        }));
        assert_eq!(
            delete(&document, 15),
            [Operation::SetTitleRevealCurve { clip, curve: None }],
            "the last key clears the reveal"
        );
    }

    /// MO1 R23: Delete over a hovered diamond removes the frame's key from
    /// every owner curve holding it — one batch, the clip kept — and a
    /// last-key delete performs R16's last-key-to-static. Stale reports
    /// fall through to the clip delete.
    #[test]
    fn delete_over_a_hovered_lane_diamond_removes_every_owner_key() {
        let mut document = linked_fixture();
        document.tracks[0].clips[0].effects = lane_effects_fixture();
        let clip = document.tracks[0].clips[0].id;

        assert_eq!(
            key_lane_delete_action(&document, None),
            KeyLaneDelete::Clip,
            "with nothing hovered Delete is the clip delete it has always been"
        );
        let hovered = key_lane_delete_action(
            &document,
            Some(KeyLaneHover {
                clip,
                frame: TimeCode(15),
            }),
        );
        let KeyLaneDelete::RemoveKeys {
            clip: target,
            frame,
            removes,
            title_writes,
        } = hovered
        else {
            panic!("a hovered diamond is removed, not the clip: {hovered:?}");
        };
        assert_eq!((target, frame), (clip, TimeCode(15)));
        assert!(title_writes.is_empty());
        assert_eq!(
            removes,
            [
                (EffectId(1), "x_basis_points".to_owned()),
                (EffectId(2), "percent".to_owned()),
            ],
            "every owner holding frame 15, in compositor order"
        );

        let mut applied = document.clone();
        let operations: Vec<Operation> = removes
            .into_iter()
            .map(|(effect, name)| Operation::RemoveEffectKeyframe {
                clip: target,
                effect,
                name,
                at: frame,
            })
            .collect();
        kinewright_core::apply_batch(&mut applied, &operations)
            .expect("lane removals are valid operations");
        let landed = applied.clip(clip).unwrap();
        assert!(
            landed.effects.iter().all(|effect| effect
                .keyframes
                .values()
                .all(|curve| curve.keyframes.iter().all(|key| key.at.0 != 15))),
            "frame 15 is gone from every owner"
        );
        assert_eq!(
            key_lane_diamonds(landed, TimeCode(30)),
            [0, 29],
            "and the lane shows the survivors"
        );

        // Stale reports are not vetoes.
        assert_eq!(
            key_lane_delete_action(
                &document,
                Some(KeyLaneHover {
                    clip,
                    frame: TimeCode(99),
                }),
            ),
            KeyLaneDelete::Clip,
            "a report whose keys are gone is not a veto"
        );
        assert_eq!(
            key_lane_delete_action(
                &document,
                Some(KeyLaneHover {
                    clip: ClipId(999),
                    frame: TimeCode(15),
                }),
            ),
            KeyLaneDelete::Clip,
            "a report whose clip is gone is not a veto"
        );

        // And the report is one-shot, arbitrated before any clip delete.
        let keys = include_str!("keys.rs");
        let lane = keys
            .find("remove_hovered_lane_key")
            .expect("`keyboard_shortcuts` consults the lane report");
        let delete = keys
            .find("self.delete_selected()")
            .expect("`keyboard_shortcuts` still has its clip-delete path");
        assert!(
            lane < delete,
            "the lane branch is arbitrated before any `delete_selected`"
        );
        assert!(
            keys.contains("key_lane_hover.take()"),
            "and the report is taken, so a stale hover never swallows a clip delete"
        );
    }

    /// N5 K6 (M9): the lane Delete arbitrates the `enabled` sibling too — a
    /// hovered diamond over an enabled key removes it alongside the param
    /// keys, and the ops land through R16.
    #[test]
    fn delete_over_a_hovered_diamond_removes_the_enabled_sibling_key() {
        let mut document = linked_fixture();
        document.tracks[0].clips[0].effects = vec![Effect {
            enabled: false,
            enabled_curve: Some(AutomationCurve {
                motion: None,
                keyframes: vec![lane_key(15, 1)],
            }),
            id: EffectId(1),
            name: "transform".to_owned(),
            parameters: BTreeMap::new(),
            keyframes: BTreeMap::from([(
                "x_basis_points".to_owned(),
                AutomationCurve {
                    motion: None,
                    keyframes: vec![lane_key(15, 100)],
                },
            )]),
        }];
        let clip = document.tracks[0].clips[0].id;
        let KeyLaneDelete::RemoveKeys { removes, .. } = key_lane_delete_action(
            &document,
            Some(KeyLaneHover {
                clip,
                frame: TimeCode(15),
            }),
        ) else {
            panic!("a hovered diamond removes its owners");
        };
        assert_eq!(
            removes,
            [
                (EffectId(1), "x_basis_points".to_owned()),
                (EffectId(1), "enabled".to_owned()),
            ],
            "the param key and the enabled sibling, in order"
        );
        let mut applied = document.clone();
        let operations: Vec<Operation> = removes
            .into_iter()
            .map(|(effect, name)| Operation::RemoveEffectKeyframe {
                clip,
                effect,
                name,
                at: TimeCode(15),
            })
            .collect();
        kinewright_core::apply_batch(&mut applied, &operations)
            .expect("the sibling removal is a valid operation");
        let landed = applied.clip(clip).unwrap();
        assert!(
            landed.effects[0].enabled,
            "R16 writes the removed enabled value into the static"
        );
        assert!(
            landed.effects[0].enabled_curve.is_none(),
            "the last sibling key clears the curve"
        );
    }

    /// MO1 R23: a last-key lane delete still removes — R16 writes the
    /// key's value to the static and the lane empties.
    #[test]
    fn delete_over_a_last_lane_key_performs_last_key_to_static() {
        let mut document = linked_fixture();
        document.tracks[0].clips[0].effects = vec![Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(1),
            name: "transform".to_owned(),
            parameters: BTreeMap::new(),
            keyframes: BTreeMap::from([(
                "scale_fine_hundredths".to_owned(),
                AutomationCurve {
                    motion: None,
                    keyframes: vec![lane_key(0, 11_000)],
                },
            )]),
        }];
        let clip = document.tracks[0].clips[0].id;
        let KeyLaneDelete::RemoveKeys { removes, .. } = key_lane_delete_action(
            &document,
            Some(KeyLaneHover {
                clip,
                frame: TimeCode(0),
            }),
        ) else {
            panic!("a last lane key removes through R16");
        };
        assert_eq!(removes.len(), 1);
        let mut applied = document.clone();
        kinewright_core::apply_batch(
            &mut applied,
            &[Operation::RemoveEffectKeyframe {
                clip,
                effect: EffectId(1),
                name: "scale_fine_hundredths".to_owned(),
                at: TimeCode(0),
            }],
        )
        .unwrap();
        assert_eq!(
            key_lane_diamonds(&applied.tracks[0].clips[0], TimeCode(30)),
            Vec::<i64>::new(),
            "the lane is empty"
        );
    }

    /// MO1 R24: the one band rect — refused under 24 px, the bottom 42%
    /// clamped below the key lane, shrunk for paint/hit/interact alike.
    #[test]
    fn opacity_band_rect_shares_one_geometry() {
        let tall =
            egui::Rect::from_min_size(egui::Pos2::new(100.0, 50.0), egui::vec2(300.0, 100.0));
        let band = opacity_band_rect(tall).expect("a tall clip is offered a band");
        // Bottom 42% of 100 px is 42 px, shrunk by (2, 4).
        assert!((band.left() - 102.0).abs() < f32::EPSILON);
        assert!((band.right() - 398.0).abs() < f32::EPSILON);
        assert!((band.top() - 112.0).abs() < f32::EPSILON, "{band:?}");
        assert!((band.bottom() - 146.0).abs() < f32::EPSILON, "{band:?}");

        let narrow =
            egui::Rect::from_min_size(egui::Pos2::new(100.0, 50.0), egui::vec2(23.9, 100.0));
        assert_eq!(
            opacity_band_rect(narrow),
            None,
            "no band under 24 px of clip width"
        );

        // A short clip clamps the band below the lane instead of overlapping.
        let short =
            egui::Rect::from_min_size(egui::Pos2::new(100.0, 50.0), egui::vec2(300.0, 42.0));
        let band = opacity_band_rect(short).expect("a short clip keeps a thin band");
        assert!(
            band.top() >= 81.0,
            "the band starts below the lane strip: {band:?}"
        );
    }

    /// MO1 R24: the vertical mapping is linear 0 … 100, clamped past the
    /// edges, and a 0 key keeps 0 while the pointer reads the floor — the
    /// E58 shape, so a horizontal drag never lifts it.
    #[test]
    fn opacity_mapping_is_linear_and_the_floor_holds_zero() {
        let band = egui::Rect::from_min_size(egui::Pos2::new(0.0, 0.0), egui::vec2(300.0, 40.0));
        assert!((opacity_value_to_y(band, 100) - 0.0).abs() < f32::EPSILON);
        assert!((opacity_value_to_y(band, 0) - 40.0).abs() < f32::EPSILON);
        assert!((opacity_value_to_y(band, 50) - 20.0).abs() < f32::EPSILON);
        assert!((opacity_value_to_y(band, 9_999) - 0.0).abs() < f32::EPSILON);
        assert!((opacity_value_to_y(band, -9_999) - 40.0).abs() < f32::EPSILON);
        assert_eq!(opacity_y_to_value(band, 0.0), 100);
        assert_eq!(opacity_y_to_value(band, 40.0), 0);
        assert_eq!(opacity_y_to_value(band, 20.0), 50);
        assert_eq!(opacity_y_to_value(band, -100.0), 100);
        assert_eq!(opacity_y_to_value(band, 100.0), 0);

        // The floor identity: a horizontal drag at the floor y keeps a 0 key.
        let floor = opacity_value_to_y(band, 0);
        assert_eq!(opacity_grab_value(band, floor, 0), 0);
        assert_eq!(
            opacity_grab_value(band, floor, 40),
            0,
            "the pointer means it"
        );
        assert_eq!(
            opacity_grab_value(band, 20.0, 0),
            50,
            "off the floor, the drag means it"
        );
    }

    /// MO1 R24: a band move keeps x strictly between the neighbours and
    /// inside the clip, and clamps y to 0 … 100.
    #[test]
    fn opacity_move_key_clamps_like_the_envelope() {
        let keys = vec![lane_key(0, 50), lane_key(15, 100), lane_key(29, 90)];
        let duration = TimeCode(30);
        // Past the next neighbour stops one short.
        let moved = opacity_move_key(&keys, 1, TimeCode(99), 80, duration);
        assert_eq!((moved[1].at, moved[1].value), (TimeCode(28), 80));
        // Before the previous neighbour stops one past it.
        let moved = opacity_move_key(&keys, 1, TimeCode(0), 80, duration);
        assert_eq!((moved[1].at, moved[1].value), (TimeCode(1), 80));
        // Values clamp to the percent range; the interpolation rides along.
        let moved = opacity_move_key(&keys, 0, TimeCode(0), 9_999, duration);
        assert_eq!(moved[0].value, 100);
        assert_eq!(moved[0].interpolation, KeyframeInterpolation::Linear);
        let moved = opacity_move_key(&keys, 2, TimeCode(29), -9_999, duration);
        assert_eq!(moved[2].value, 0);
    }

    /// MO1 §10 gate 10: one opacity clip with a two-key `percent` curve,
    /// plus the clip id and the stored keys.
    fn opacity_gate_fixture() -> (Document, ClipId, Vec<Keyframe>) {
        let mut document = linked_fixture();
        document.tracks[0].clips[0].effects = vec![Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(1),
            name: "opacity".to_owned(),
            parameters: BTreeMap::from([("percent".to_owned(), ParamValue::Integer(80))]),
            keyframes: BTreeMap::from([(
                "percent".to_owned(),
                AutomationCurve {
                    motion: None,
                    keyframes: vec![lane_key(0, 50), lane_key(15, 100)],
                },
            )]),
        }];
        let clip = document.tracks[0].clips[0].id;
        let stored = document.tracks[0].clips[0]
            .effects
            .iter()
            .find(|effect| effect.name == "opacity")
            .and_then(|effect| effect.keyframes.get("percent"))
            .unwrap()
            .keyframes
            .clone();
        (document, clip, stored)
    }

    /// N5 K4: the band clips drawing to the clip bounds — an outside key's
    /// value never paints at the edge; the edge segments hold the value the
    /// curve evaluates to at frames 0 and duration-1.
    #[test]
    fn opacity_band_clips_drawing_to_the_clip_bounds() {
        let band = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(300.0, 40.0));
        let duration = TimeCode(30);
        let hold = |at: i64, value: i64| Keyframe {
            at: TimeCode(at),
            value,
            interpolation: KeyframeInterpolation::Hold,
            tangent_in: 0,
            tangent_out: 0,
        };
        let keys = vec![
            hold(-20, 0),
            lane_key(0, 50),
            lane_key(29, 100),
            hold(60, 0),
        ];
        let points = opacity_points(band, duration, &keys);
        let drawn = opacity_polyline(band, &points, &keys, duration);
        assert!(drawn.len() >= 2);
        assert!(
            drawn
                .iter()
                .all(|point| point.x >= band.left() && point.x <= band.right()),
            "every drawn point sits inside the band: {drawn:?}"
        );
        assert!((drawn.first().unwrap().x - band.left()).abs() < f32::EPSILON);
        assert!(
            (drawn.first().unwrap().y - opacity_value_to_y(band, 50)).abs() < f32::EPSILON,
            "the left edge holds value-at-0, not the -20 key's 0"
        );
        assert!((drawn.last().unwrap().x - band.right()).abs() < f32::EPSILON);
        assert!(
            (drawn.last().unwrap().y - opacity_value_to_y(band, 100)).abs() < f32::EPSILON,
            "the right edge holds value-at-29, not the frame-60 key"
        );
        let dots = opacity_dots(band, &points);
        assert_eq!(dots.len(), 2, "outside keys draw no dots");
    }

    /// N5.1 L6 (cosmetic): a Hold key before the clip draws its edge flat —
    /// the band holds the edge value until the first inside key, then steps.
    #[test]
    fn hold_before_the_clip_draws_its_edge_flat() {
        let band = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(300.0, 40.0));
        let duration = TimeCode(30);
        let keys = vec![
            Keyframe {
                at: TimeCode(-20),
                value: 0,
                interpolation: KeyframeInterpolation::Hold,
                tangent_in: 0,
                tangent_out: 0,
            },
            lane_key(10, 100),
        ];
        let points = opacity_points(band, duration, &keys);
        let drawn = opacity_polyline(band, &points, &keys, duration);
        assert_eq!(drawn.len(), 4, "edge, flat, step, edge: {drawn:?}");
        assert!((drawn[0].x - band.left()).abs() < f32::EPSILON);
        assert!((drawn[1].x - drawn[2].x).abs() < f32::EPSILON);
        assert!(
            (drawn[1].y - opacity_value_to_y(band, 0)).abs() < f32::EPSILON,
            "flat at the held edge value until the first key: {drawn:?}"
        );
        assert!(
            (drawn[2].y - opacity_value_to_y(band, 100)).abs() < f32::EPSILON,
            "then the Hold step: {drawn:?}"
        );
    }

    /// N5 K6 (M6): one band-drag frame folds the pointer's grab value through
    /// the neighbour clamps — dragging up off a 0 key lifts it (M6's
    /// `stored.value` would pin it at 0).
    #[test]
    fn opacity_band_drag_frame_folds_the_pointer_value() {
        let band = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(300.0, 40.0));
        let keys = vec![lane_key(0, 0), lane_key(15, 100)];
        let moved = opacity_drag_keys(&keys, 0, TimeCode(0), band, band.top(), TimeCode(30));
        assert_eq!(
            moved[0].value, 100,
            "the pointer's value wins over the stored 0: {moved:?}"
        );
        assert_eq!(moved[1], keys[1], "neighbours are untouched");
    }

    /// N5 K6 (M6b): a curve-free band click inserts its first key at the
    /// parked value, not 100; a curved band inserts the evaluated value.
    #[test]
    fn opacity_band_insert_uses_the_parked_or_evaluated_value() {
        let inserted = opacity_insert_keys(None, TimeCode(9), 40);
        assert_eq!(
            inserted,
            vec![Keyframe {
                at: TimeCode(9),
                value: 40,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            }]
        );
        let curve = AutomationCurve {
            motion: None,
            keyframes: vec![lane_key(0, 0), lane_key(20, 100)],
        };
        let inserted = opacity_insert_keys(Some(&curve), TimeCode(10), 40);
        assert_eq!(
            inserted.iter().map(|key| key.value).collect::<Vec<_>>(),
            vec![0, 50, 100]
        );
    }

    #[test]
    fn live_opacity_moves_from_one_displayed_curve_keep_the_final_position() {
        let (mut document, clip, _) = opacity_gate_fixture();
        let duration = TimeCode(30);
        let effect = &mut document.tracks[0].clips[0].effects[0];
        let curve = effect.keyframes.get_mut("percent").unwrap();
        curve
            .fit_motion(
                kinewright_core::ProtectedFrames::default(),
                TimeCode(45),
                duration,
            )
            .unwrap();
        let displayed = curve.clone();
        for at in [displayed.keyframes[1].at, TimeCode(13), TimeCode(18)] {
            let moved = opacity_move_key(&displayed.keyframes, 1, at, 80, duration);
            opacity_operation(clip, EffectId(1), Some((&displayed, duration)), moved)
                .apply(&mut document)
                .unwrap();
            if at == displayed.keyframes[1].at {
                let written = &document.clip(clip).unwrap().effects[0].keyframes["percent"];
                assert_eq!(written.motion, displayed.motion);
            }
        }
        let final_curve = &document.clip(clip).unwrap().effects[0].keyframes["percent"];
        assert_eq!(final_curve.keyframes[1].at, TimeCode(18));
        assert!(final_curve.motion.is_some());
    }

    /// MO1 §10 gate 10: a band drag produces exactly the curve the
    /// equivalent operations would — the band's whole-curve `Set` against
    /// the single-key remove+insert path.
    #[test]
    fn opacity_band_matches_operation_path() {
        let (document, clip, stored) = opacity_gate_fixture();
        let duration = TimeCode(30);

        // The band gesture: key 1 rides to (20, 80) as one whole-curve Set.
        let moved = opacity_move_key(&stored, 1, TimeCode(20), 80, duration);
        let mut banded = document.clone();
        kinewright_core::apply_batch(
            &mut banded,
            std::slice::from_ref(&opacity_operation(clip, EffectId(1), None, moved)),
        )
        .expect("the band's Set applies");

        // The equivalent op path: remove the old key, insert the moved one.
        let mut operated = document.clone();
        kinewright_core::apply_batch(
            &mut operated,
            &[
                Operation::RemoveEffectKeyframe {
                    clip,
                    effect: EffectId(1),
                    name: "percent".to_owned(),
                    at: TimeCode(15),
                },
                Operation::UpsertEffectKeyframe {
                    clip,
                    effect: EffectId(1),
                    name: "percent".to_owned(),
                    key: Keyframe {
                        at: TimeCode(20),
                        value: 80,
                        interpolation: stored[1].interpolation,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                },
            ],
        )
        .expect("the op path applies");
        let banded_curve = banded.tracks[0].clips[0]
            .effects
            .iter()
            .find(|effect| effect.name == "opacity")
            .and_then(|effect| effect.keyframes.get("percent"))
            .unwrap();
        let operated_curve = operated.tracks[0].clips[0]
            .effects
            .iter()
            .find(|effect| effect.name == "opacity")
            .and_then(|effect| effect.keyframes.get("percent"))
            .unwrap();
        assert_eq!(
            banded_curve.keyframes, operated_curve.keyframes,
            "the band drag and the op path land the same curve"
        );
    }

    /// MO1 §10 gate 10, second half: the band's whole-curve insert equals
    /// one upsert holding the evaluated value, and drag frames share the
    /// band's own coalesce key — one undo entry.
    #[test]
    fn opacity_band_insert_matches_upsert_and_drags_coalesce() {
        let (document, clip, stored) = opacity_gate_fixture();
        let duration = TimeCode(30);
        let curve = AutomationCurve {
            motion: None,
            keyframes: stored.clone(),
        };
        let inserted = envelope_insert_key(&curve, TimeCode(9));
        let mut via_band = document.clone();
        kinewright_core::apply_batch(
            &mut via_band,
            std::slice::from_ref(&opacity_operation(clip, EffectId(1), None, inserted)),
        )
        .unwrap();
        let mut via_op = document.clone();
        kinewright_core::apply_batch(
            &mut via_op,
            std::slice::from_ref(&Operation::UpsertEffectKeyframe {
                clip,
                effect: EffectId(1),
                name: "percent".to_owned(),
                key: Keyframe {
                    at: TimeCode(9),
                    value: curve.value_at(TimeCode(9)).unwrap(),
                    interpolation: KeyframeInterpolation::Linear,
                    tangent_in: 0,
                    tangent_out: 0,
                },
            }),
        )
        .unwrap();
        let via_band_curve = via_band.tracks[0].clips[0]
            .effects
            .iter()
            .find(|effect| effect.name == "opacity")
            .and_then(|effect| effect.keyframes.get("percent"))
            .unwrap();
        let via_op_curve = via_op.tracks[0].clips[0]
            .effects
            .iter()
            .find(|effect| effect.name == "opacity")
            .and_then(|effect| effect.keyframes.get("percent"))
            .unwrap();
        assert_eq!(
            via_band_curve.keyframes, via_op_curve.keyframes,
            "the band insert and one upsert land the same curve"
        );

        // Drag frames share the band's own coalesce key — one undo entry.
        let key = opacity_coalesce_key(clip);
        assert_eq!(key, format!("opacity:{clip}"));
        let mut drag = crate::inspector_ui::InspectorEdits::default();
        drag.begin_gesture();
        for at in [16, 17, 18] {
            drag.push_live(
                opacity_operation(
                    clip,
                    EffectId(1),
                    None,
                    opacity_move_key(&stored, 1, TimeCode(at), 80, duration),
                ),
                key.clone(),
            );
        }
        assert_eq!(drag.coalesce_key(), Some(key.as_str()));
        assert!(drag.gesture_started());
    }

    /// MO1 R24: the band paints its parked offer muted and keyless, and its
    /// keyed line and dots in the selection tint.
    #[test]
    fn the_band_paints_its_offer_and_its_keys() {
        let band = opacity_band_rect(egui::Rect::from_min_size(
            egui::Pos2::new(100.0, 50.0),
            egui::vec2(300.0, 100.0),
        ))
        .expect("a tall clip is offered a band");
        let duration = TimeCode(30);
        for (keys, parked, selected, dots, line) in [
            (Vec::new(), 80, false, 0, color::TEXT_MUTED),
            (
                vec![lane_key(0, 50), lane_key(15, 100)],
                80,
                false,
                2,
                color::TEXT_PRIMARY_64,
            ),
            (
                vec![lane_key(0, 50), lane_key(15, 100)],
                80,
                true,
                2,
                color::ACCENT,
            ),
        ] {
            let ctx = egui::Context::default();
            crate::theme::install(&ctx);
            let output = ctx.run_ui(egui::RawInput::default(), |ui| {
                paint_opacity_band(ui.painter(), band, duration, &keys, parked, selected);
            });
            let mut circles = Vec::new();
            let mut lines = Vec::new();
            for clipped in &output.shapes {
                collect_envelope_shapes(&clipped.shape, &mut circles, &mut lines);
            }
            assert_eq!(circles.len(), dots, "one dot per key, none parked");
            for (radius, fill) in &circles {
                assert!((radius - ENVELOPE_POINT_RADIUS).abs() < f32::EPSILON);
                assert_eq!(*fill, line);
            }
            assert!(
                lines.iter().any(|(_, width, tint)| {
                    (width - ENVELOPE_STROKE).abs() < f32::EPSILON && *tint == line
                }),
                "the line paints in {line:?}; it painted {lines:?}"
            );
        }
    }

    /// MO1 R23: a disabled clip dims under the veil; an enabled one paints
    /// no wash at all.
    #[test]
    fn disabled_clips_dim_and_enabled_ones_do_not() {
        assert_eq!(disabled_clip_wash(false), Some(color::MEDIA_VEIL_24));
        assert_eq!(disabled_clip_wash(true), None);
    }

    /// MO1 R23: the lane paints one diamond per frame — accent on the
    /// selected clip, the envelope's muted tint otherwise.
    #[test]
    fn the_lane_paints_one_diamond_per_frame() {
        fn diamonds(output: &egui::FullOutput) -> Vec<(usize, egui::Color32)> {
            fn collect(shape: &egui::epaint::Shape, found: &mut Vec<(usize, egui::Color32)>) {
                match shape {
                    egui::epaint::Shape::Path(path) if path.fill != egui::Color32::TRANSPARENT => {
                        found.push((path.points.len(), path.fill));
                    }
                    egui::epaint::Shape::Vec(shapes) => {
                        for shape in shapes {
                            collect(shape, found);
                        }
                    }
                    _ => {}
                }
            }
            let mut found = Vec::new();
            for clipped in &output.shapes {
                collect(&clipped.shape, &mut found);
            }
            found
        }

        let strip = key_lane_strip(egui::Rect::from_min_size(
            egui::Pos2::new(100.0, 50.0),
            egui::vec2(300.0, 60.0),
        ));
        let points = key_lane_points(strip, 100.0, &[0, 15, 29], 6.0);
        for (selected, expected) in [(false, color::TEXT_PRIMARY_64), (true, color::ACCENT)] {
            let ctx = egui::Context::default();
            crate::theme::install(&ctx);
            let output = ctx.run_ui(egui::RawInput::default(), |ui| {
                paint_key_lane(ui.painter(), &points, selected, None);
            });
            let found = diamonds(&output);
            assert_eq!(found.len(), 3, "one diamond per frame");
            for (corners, fill) in &found {
                assert_eq!(*corners, 4, "diamonds, not dots");
                assert_eq!(*fill, expected);
            }
        }
    }

    /// N5 K4: the clicked diamond keeps a light ring, so the selected key
    /// reads even on a selected (all-accent) clip.
    #[test]
    fn the_lane_rings_the_focused_diamond() {
        fn strokes(output: &egui::FullOutput) -> Vec<egui::epaint::PathStroke> {
            fn collect(shape: &egui::epaint::Shape, found: &mut Vec<egui::epaint::PathStroke>) {
                match shape {
                    egui::epaint::Shape::Path(path) if path.fill != egui::Color32::TRANSPARENT => {
                        found.push(path.stroke.clone());
                    }
                    egui::epaint::Shape::Vec(shapes) => {
                        for shape in shapes {
                            collect(shape, found);
                        }
                    }
                    _ => {}
                }
            }
            let mut found = Vec::new();
            for clipped in &output.shapes {
                collect(&clipped.shape, &mut found);
            }
            found
        }

        let strip = key_lane_strip(egui::Rect::from_min_size(
            egui::Pos2::new(100.0, 50.0),
            egui::vec2(300.0, 60.0),
        ));
        let points = key_lane_points(strip, 100.0, &[0, 15, 29], 6.0);
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            paint_key_lane(ui.painter(), &points, true, Some(1));
        });
        let found = strokes(&output);
        assert_eq!(found.len(), 3);
        assert_eq!(
            found[1],
            egui::epaint::PathStroke::from(egui::Stroke::new(1.5, color::TEXT_PRIMARY))
        );
        assert_eq!(found[0], egui::epaint::PathStroke::NONE);
        assert_eq!(found[2], egui::epaint::PathStroke::NONE);
    }

    /// AU4 §0 E53: a clip with no curve still shows a band — one flat, muted
    /// line at its parked `audio_gain_tenth_db` — and a click on it lands the
    /// first key there.
    #[test]
    fn a_curve_free_clip_shows_a_flat_parked_line_that_a_click_seeds() {
        const PARKED: i32 = -60;
        let band = envelope_test_band(size::TRACK_HEIGHT, MediaKind::Audio);
        let parked_y = envelope_value_to_y(band, PARKED);

        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            paint_clip_envelope(ui.painter(), band, TimeCode(30), &[], PARKED, false);
        });
        let mut circles = Vec::new();
        let mut lines = Vec::new();
        for clipped in &output.shapes {
            collect_envelope_shapes(&clipped.shape, &mut circles, &mut lines);
        }
        assert!(circles.is_empty(), "a curve-free clip draws no key dots");
        assert_eq!(lines.len(), 1, "and exactly one line: {lines:?}");
        let (points, width, tint) = &lines[0];
        assert!(
            (width - ENVELOPE_STROKE).abs() < f32::EPSILON && *tint == color::TEXT_MUTED,
            "the parked line is {ENVELOPE_STROKE} px of TEXT_MUTED: {width} {tint:?}"
        );
        assert_eq!(points.len(), 2, "it is flat: {points:?}");
        assert!(
            (points[0].x - band.left()).abs() < f32::EPSILON
                && (points[1].x - band.right()).abs() < f32::EPSILON
                && (points[0].y - parked_y).abs() < f32::EPSILON
                && (points[1].y - parked_y).abs() < f32::EPSILON,
            "it spans the band at the parked value: {points:?} against {parked_y}"
        );

        // It hit-tests on the same 9 px rule the real curve does.
        let drawn = envelope_parked_polyline(band, PARKED);
        let on_line = egui::pos2(band.center().x, parked_y + 8.0);
        let off_line = egui::pos2(band.center().x, parked_y - 10.0);
        assert!(
            envelope_near_curve(&drawn, band, on_line),
            "8 px from the parked line is on it"
        );
        assert!(
            !envelope_near_curve(&drawn, band, off_line),
            "10 px from it is not"
        );
        assert!(
            envelope_hit(&[], band, on_line).is_none(),
            "there is no key to grab, so the click is an insertion"
        );

        let at = envelope_x_to_local_frame(band, TimeCode(30), on_line.x);
        let seeded = crate::inspector_ui::upsert_keyframe(None, at, i64::from(PARKED)).keyframes;
        assert_eq!(seeded.len(), 1, "one key: {seeded:?}");
        assert_eq!(
            (seeded[0].at, seeded[0].value),
            (at, i64::from(PARKED)),
            "at the snapped frame, holding the parked gain"
        );

        // The 24 px floor still gates the whole offer, curve or no curve.
        assert!(
            !envelope_is_offered(TimeCode(30), 0.5, true),
            "a 15 px clip is offered no band to click"
        );
    }

    /// AU4 §5.1 rules 95 and 101: a band grab clamps to −600 … +120 but does
    /// not raise a key parked below the −400 display floor unless the pointer
    /// actually leaves the floor.
    #[test]
    fn a_band_grab_clamps_to_the_gain_range_without_raising_a_parked_key() {
        let band = envelope_test_band(size::TRACK_HEIGHT, MediaKind::Audio);

        // The floor of the band reads back as the display floor …
        assert_eq!(
            envelope_y_to_value(band, band.bottom()),
            ENVELOPE_DISPLAY_MIN_TENTH_DB
        );
        assert_eq!(
            envelope_grab_value(band, band.bottom(), -500),
            -500,
            "a key below the display floor keeps its value while the pointer stays on the floor"
        );
        // The moment the pointer leaves the floor, the drag means it.
        let lifted = envelope_grab_value(band, band.center().y, -500);
        assert_eq!(
            lifted,
            envelope_y_to_value(band, band.center().y),
            "a pointer off the floor writes what it points at"
        );
        assert!(lifted > ENVELOPE_DISPLAY_MIN_TENTH_DB);
        // An ordinary key is unaffected: the floor is still the floor.
        assert_eq!(
            envelope_grab_value(band, band.bottom(), 0),
            ENVELOPE_DISPLAY_MIN_TENTH_DB,
            "a key inside the display range is clamped to the floor as before"
        );
        // And rule 101's own −600 … +120 clamp is untouched.
        let keys = envelope_curve(&[(0, 0), (29, 0)]).keyframes;
        let moved = envelope_move_key(&keys, 0, TimeCode(0), -900, TimeCode(30));
        assert_eq!(
            moved[0].value,
            i64::from(TRACK_MIX_GAIN_MIN),
            "the grab is still clamped to −600"
        );
    }

    /// AU4 §5.1 rules 98 and 99: the allocation predicate tests the rect the
    /// interact actually takes, not the whole band.
    ///
    /// The band reaches `space::HALF` into the clip's edge while the interact
    /// stops at `EDGE_HANDLE_WIDTH`, so a pointer sitting *outside* the clip,
    /// at the height of the line's left end, used to be within 9 px of the
    /// polyline and allocate an interact whose rect could never contain it.
    #[test]
    fn the_allocation_predicate_uses_the_interact_rect_not_the_band() {
        let lane =
            egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(400.0, size::TRACK_HEIGHT));
        let clip_rect = egui::Rect::from_min_size(
            egui::pos2(lane.left() + 40.0, lane.top() + space::ONE),
            egui::vec2(244.0, lane.height() - space::TWO),
        );
        let band =
            envelope_band_rect(clip_rect, MediaKind::Audio).expect("an audio clip has a band");
        let body_rect = egui::Rect::from_min_max(
            egui::pos2(clip_rect.left() + EDGE_HANDLE_WIDTH, clip_rect.top()),
            egui::pos2(clip_rect.right() - EDGE_HANDLE_WIDTH, clip_rect.bottom()),
        );
        let interact = envelope_interact_rect(band, body_rect);
        assert!(
            interact.left() > band.left() && interact.right() < band.right(),
            "the interact is inside the band by the two trim handles"
        );

        let curve = envelope_curve(&[(0, 0), (29, 0)]);
        let points = envelope_points(band, TimeCode(30), &curve.keyframes);
        let drawn = envelope_polyline(band, &points, &curve.keyframes);
        let outside = egui::pos2(clip_rect.left() - 5.0, points[0].y);
        assert!(
            envelope_near_curve(&drawn, band, outside),
            "against the band, a pointer 5 px outside the clip is `near` the line"
        );
        assert!(
            !interact.contains(outside),
            "but the interact's rect does not contain it"
        );
        assert!(
            !envelope_near_curve(&drawn, interact, outside),
            "so tested against the interact rect it allocates nothing"
        );
        // And a pointer genuinely on the line still allocates.
        assert!(
            envelope_near_curve(&drawn, interact, egui::pos2(band.center().x, points[0].y)),
            "the ordinary hover is untouched"
        );
    }

    /// One audio track with a leading gap and an interior gap, plus a
    /// room-tone asset in the pool.
    ///
    /// Clips at 40..70 and 100..130 on a 30 fps project, so the gaps are
    /// `0..40` and `70..100` and the tail after 130 is **not** a gap.
    fn gapped_fixture(project_fps: Rational) -> Document {
        let asset_fps = Rational::new(30, 1).unwrap();
        let source = MediaAsset {
            remote_locator: None,
            id: AssetId(1),
            path: PathBuf::from("interview.wav"),
            name: "interview.wav".to_owned(),
            duration: TimeCode(600),
            fps: asset_fps,
            kind: MediaKind::Audio,
            resolution: None,
            source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
            color_description: kinewright_core::ColorDescription::default(),
            hdr_source_metadata: Vec::new(),
            assumed_from: None,
        };
        let tone = MediaAsset {
            remote_locator: None,
            id: AssetId(2),
            path: PathBuf::from("/p/show.kinewright-assets/room-tone/abc.wav"),
            name: "Room tone \u{2014} interview.wav".to_owned(),
            duration: TimeCode(60),
            fps: asset_fps,
            kind: MediaKind::Audio,
            resolution: None,
            source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
            color_description: kinewright_core::ColorDescription::default(),
            hdr_source_metadata: Vec::new(),
            assumed_from: None,
        };
        let clip = |id: u64, at: i64, source_start: i64, source_end: i64| Clip {
            enabled: true,
            enabled_curve: None,
            id: ClipId(id),
            asset: AssetId(1),
            source_range: TimeCode(source_start)..TimeCode(source_end),
            content: kinewright_core::ClipContent::Media,
            timeline_start: TimeCode(at),
            effects: Vec::new(),
            transition_in: None,
            link: None,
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
        };
        let second =
            map_project_duration_to_source(TimeCode::ZERO, TimeCode(30), asset_fps, project_fps)
                .unwrap_or(TimeCode(30));
        let span = map_source_range_to_project(TimeCode::ZERO..second, asset_fps, project_fps)
            .unwrap_or(TimeCode(30));
        Document {
            investigator: None,
            imported_from: Vec::new(),
            motion_tracks: std::collections::BTreeMap::new(),
            composites: Vec::new(),
            opened: None,
            catalog: kinewright_core::MediaCatalog::default(),
            audio_mix: kinewright_core::AudioMix::default(),
            color_context: kinewright_core::ColorContext::default(),
            tracks: vec![
                Track {
                    id: TrackId(1),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: Vec::new(),
                },
                Track {
                    id: TrackId(2),
                    kind: TrackKind::Audio,
                    name: None,
                    sync_lock: true,
                    clips: vec![
                        clip(1, 40, 0, second.0),
                        clip(2, 70 + span.0, second.0, second.0 * 2),
                    ],
                },
            ],
            media_pool: vec![source, tone],
            markers: Vec::new(),
            fps: project_fps,
            resolution: (1_920, 1_080),
            lut_assets: Vec::new(),
            model_assets: Vec::new(),
            blender_scenes: Vec::new(),
            duration: TimeCode(400),
        }
    }

    /// AU5 §7 B15 (§6.4 rule 129): the button fills the gap **nearest the
    /// playhead on the selected clip's track**, and is disabled otherwise.
    #[test]
    fn au5_the_room_tone_button_targets_the_gap_nearest_the_playhead() {
        let fps = Rational::new(30, 1).unwrap();
        let document = gapped_fixture(fps);
        assert_eq!(
            document.track_gaps(TrackId(2)),
            Some(vec![TimeCode(0)..TimeCode(40), TimeCode(70)..TimeCode(100),])
        );
        for (playhead, expected) in [
            (TimeCode(0), TimeCode(0)..TimeCode(40)),
            (TimeCode(45), TimeCode(0)..TimeCode(40)),
            (TimeCode(80), TimeCode(70)..TimeCode(100)),
            (TimeCode(300), TimeCode(70)..TimeCode(100)),
        ] {
            let (track, gap) = room_tone_target(&document, ClipId(1), playhead)
                .expect("the clip's track has gaps");
            assert_eq!(track, TrackId(2));
            assert_eq!(gap, expected, "with the playhead at {}", playhead.0);
        }

        assert!(room_tone_target(&document, ClipId(99), TimeCode::ZERO).is_none());
        let mut gapless = document.clone();
        gapless.tracks[1].clips[0].timeline_start = TimeCode::ZERO;
        gapless.tracks[1].clips[1].timeline_start = TimeCode(30);
        assert_eq!(
            gapless.track_gaps(TrackId(2)),
            Some(Vec::new()),
            "butt-joined clips leave no gap"
        );
        assert!(room_tone_target(&gapless, ClipId(1), TimeCode::ZERO).is_none());
    }

    /// AU5 §7 B15 and §5.3: the fill is butt-joined, exact, and capped.
    #[test]
    fn au5_the_room_tone_fill_tiles_the_gap_exactly() {
        let fps = Rational::new(30, 1).unwrap();
        let document = gapped_fixture(fps);
        let tone = document
            .asset(AssetId(2))
            .expect("the pool holds room tone");
        let gap = TimeCode(0)..TimeCode(40);
        let operations = room_tone_fill_operations(&document, TrackId(2), &gap, tone)
            .expect("a 40-frame gap tiles from a 60-frame capture");
        assert_eq!(operations.len(), 1, "one tile covers it: {operations:?}");
        let Operation::AddClip {
            track,
            asset,
            at,
            source,
        } = &operations[0]
        else {
            panic!("a fill is `AddClip`s and nothing else: {operations:?}");
        };
        assert_eq!(*track, TrackId(2));
        assert_eq!(*asset, AssetId(2));
        assert_eq!(*at, TimeCode::ZERO);
        assert_eq!(*source, TimeCode::ZERO..TimeCode(40));

        let long = TimeCode(0)..TimeCode(150);
        let operations = room_tone_fill_operations(&document, TrackId(2), &long, tone)
            .expect("a 150-frame gap tiles from a 60-frame capture");
        assert_eq!(operations.len(), 3);
        let mut cursor = long.start;
        for operation in &operations {
            let Operation::AddClip { at, source, .. } = operation else {
                panic!("a fill is `AddClip`s: {operation:?}");
            };
            assert_eq!(*at, cursor, "butt-joined, never overlapping");
            let span = map_source_range_to_project(source.clone(), tone.fps, document.fps)
                .expect("the tile maps");
            cursor = TimeCode(cursor.0 + span.0);
        }
        assert_eq!(cursor, long.end, "the tiles cover the gap exactly");
        assert_eq!(
            operations.last().map(|operation| match operation {
                Operation::AddClip { source, .. } => source.end,
                _ => TimeCode::ZERO,
            }),
            Some(TimeCode(30)),
            "the last tile is the short one"
        );

        // The ceiling is a refusal with a reason, never a partial fill.
        let huge =
            TimeCode(0)..TimeCode(60 * i64::try_from(ROOM_TONE_MAX_TILES).unwrap_or(i64::MAX) + 60);
        let refusal = room_tone_fill_operations(&document, TrackId(2), &huge, tone)
            .expect_err("a gap past the tile ceiling is refused");
        assert!(
            refusal.contains(&ROOM_TONE_MAX_TILES.to_string()),
            "the refusal names the ceiling: {refusal}"
        );
    }

    /// AU5 §0 R12 and §5.3 rule 98: a gap with no exact source range is
    /// refused **by name** rather than filled one frame short.
    #[test]
    fn au5_a_gap_with_no_exact_source_range_is_refused_with_its_reason() {
        let document = gapped_fixture(Rational::new(60, 1).unwrap());
        let tone = document
            .asset(AssetId(2))
            .expect("the pool holds room tone");
        let odd = TimeCode(0)..TimeCode(7);
        let refusal = room_tone_fill_operations(&document, TrackId(2), &odd, tone)
            .expect_err("7 project frames is not representable at 30/60");
        assert!(
            refusal.contains("has no exact source range at 30/1 / 60/1"),
            "the refusal names both rates: {refusal}"
        );
        // An even gap at the same two rates fills exactly.
        let even = TimeCode(0)..TimeCode(8);
        let operations = room_tone_fill_operations(&document, TrackId(2), &even, tone)
            .expect("8 project frames is four source frames");
        assert_eq!(operations.len(), 1);
        let Operation::AddClip { source, .. } = &operations[0] else {
            panic!("a fill is `AddClip`s");
        };
        assert_eq!(*source, TimeCode::ZERO..TimeCode(4));
    }

    /// AU5 §5.1 rule 90: a silence longer than the writer cap is trimmed
    /// before it is decoded, not decoded and then refused.
    #[test]
    fn au5_a_capture_is_capped_before_it_is_decoded() {
        let fps = Rational::new(30, 1).unwrap();
        // 60 s at 30 fps is 1 800 asset frames.
        let long = TimeCode(100)..TimeCode(9_000);
        assert_eq!(
            capped_capture_range(&long, fps),
            TimeCode(100)..TimeCode(1_900)
        );
        let short = TimeCode(10)..TimeCode(40);
        assert_eq!(capped_capture_range(&short, fps), short);
    }

    /// AU5 §5.1 rule 89: "is this room tone?" is a question about the store,
    /// not about a document flag.
    #[test]
    fn au5_the_room_tone_asset_is_recognised_by_its_store_directory() {
        let document = gapped_fixture(Rational::new(30, 1).unwrap());
        let directory = PathBuf::from("/p/show.kinewright-assets/room-tone");
        assert_eq!(
            existing_room_tone_asset(&document, &directory).map(|asset| asset.id),
            Some(AssetId(2))
        );
        let elsewhere = PathBuf::from("/other/show.kinewright-assets/room-tone");
        assert!(
            existing_room_tone_asset(&document, &elsewhere).is_none(),
            "a capture from a different project's store is not this project's room tone"
        );
    }

    /// AU5 §0 R135 (media R101 reversed): a 25 fps fill takes the **covering**
    /// source range, not the phase-0 exact one.
    ///
    /// `map_project_duration_to_source(TimeCode::ZERO, 7, 30, 25)` answers
    /// `0..8`, which maps to exactly seven project frames and is still 640
    /// sample frames short of what the mixer will ask the decoder for, so the
    /// join dips to silence. `covering_source_range_for_project_duration`
    /// sweeps the phase and answers `1..10`.
    #[test]
    fn au5_a_twenty_five_fps_fill_covers_the_gap_in_samples_not_only_in_frames() {
        let project_fps = Rational::new(25, 1).unwrap();
        let asset_fps = Rational::new(30, 1).unwrap();
        let document = seven_frame_gap_fixture(project_fps, asset_fps);
        let tone = document
            .asset(AssetId(2))
            .expect("the pool holds room tone");
        let gap = TimeCode(0)..TimeCode(7);
        assert_eq!(
            document.track_gaps(TrackId(2)),
            Some(vec![gap.clone()]),
            "the fixture's only gap is the leading seven frames"
        );

        // The exact-in-frames answer, which is what R135 reverses.
        assert_eq!(
            map_project_duration_to_source(TimeCode::ZERO, TimeCode(7), asset_fps, project_fps),
            Ok(TimeCode(8)),
            "phase 0 is exact in frames — and short in samples"
        );
        let covering = covering_source_range_for_project_duration(
            TimeCode(7),
            asset_fps,
            project_fps,
            tone.duration,
            kinewright_media::ROOM_TONE_SAMPLE_RATE,
        )
        .expect("a 60-frame capture covers seven project frames at 25 fps");
        assert_eq!(
            covering,
            TimeCode(1)..TimeCode(10),
            "the covering range is the phase-1 one"
        );

        let operations = room_tone_fill_operations(&document, TrackId(2), &gap, tone)
            .expect("the seven-frame gap fills");
        assert_eq!(operations.len(), 1);
        let Operation::AddClip { at, source, .. } = &operations[0] else {
            panic!("a fill is `AddClip`s: {operations:?}");
        };
        assert_eq!(*at, TimeCode::ZERO);
        assert_eq!(
            *source, covering,
            "the button lays exactly the range the core helper answers"
        );

        // And the fill really closes the gap: applied, the track has none left.
        let mut filled = document.clone();
        for operation in &operations {
            operation
                .apply(&mut filled)
                .expect("the fill is a document the core accepts");
        }
        assert_eq!(
            filled.track_gaps(TrackId(2)),
            Some(Vec::new()),
            "no residual `track_gap` remains after the fill"
        );
    }

    /// One 25 fps audio track whose only gap is the leading seven frames.
    ///
    /// The dialogue clip starts at project frame 7 and runs 12 source frames
    /// of a 30 fps asset, which is ten project frames at 25.
    fn seven_frame_gap_fixture(project_fps: Rational, asset_fps: Rational) -> Document {
        let source = MediaAsset {
            remote_locator: None,
            id: AssetId(1),
            path: PathBuf::from("interview.wav"),
            name: "interview.wav".to_owned(),
            duration: TimeCode(600),
            fps: asset_fps,
            kind: MediaKind::Audio,
            resolution: None,
            source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
            color_description: kinewright_core::ColorDescription::default(),
            hdr_source_metadata: Vec::new(),
            assumed_from: None,
        };
        let tone = MediaAsset {
            id: AssetId(2),
            path: PathBuf::from("/p/show.kinewright-assets/room-tone/abc.wav"),
            name: "Room tone \u{2014} interview.wav".to_owned(),
            duration: TimeCode(60),
            fps: asset_fps,
            ..source.clone()
        };
        Document {
            investigator: None,
            imported_from: Vec::new(),
            motion_tracks: std::collections::BTreeMap::new(),
            composites: Vec::new(),
            opened: None,
            catalog: kinewright_core::MediaCatalog::default(),
            audio_mix: kinewright_core::AudioMix::default(),
            color_context: kinewright_core::ColorContext::default(),
            tracks: vec![
                Track {
                    id: TrackId(1),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: Vec::new(),
                },
                Track {
                    id: TrackId(2),
                    kind: TrackKind::Audio,
                    name: None,
                    sync_lock: true,
                    clips: vec![Clip {
                        enabled: true,
                        enabled_curve: None,
                        id: ClipId(1),
                        asset: AssetId(1),
                        source_range: TimeCode(0)..TimeCode(12),
                        content: kinewright_core::ClipContent::Media,
                        timeline_start: TimeCode(7),
                        effects: Vec::new(),
                        transition_in: None,
                        link: None,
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
                    }],
                },
            ],
            media_pool: vec![source, tone],
            markers: Vec::new(),
            fps: project_fps,
            resolution: (1_920, 1_080),
            lut_assets: Vec::new(),
            model_assets: Vec::new(),
            blender_scenes: Vec::new(),
            duration: TimeCode(17),
        }
    }

    /// AU5 §0 R137: the repeating tile is the longest one the asset can
    /// **cover**, not its whole mapped length.
    ///
    /// A 61-frame capture maps to 51 project frames at 25 fps, and a 51-frame
    /// tile is impossible: the demand is `⌈51 × 48 000 / 25⌉ = 97 920` sample
    /// frames and the whole asset supplies `⌊61 × 48 000 / 30⌋ = 97 600`. That
    /// is not a rare shape — every capture length with `D mod 6 ∈ {1, 2, 3}`
    /// has it, about half of them — and asking for it refused the **whole**
    /// fill of any gap at least as long as the tone. One project frame shorter
    /// tiles the same gap exactly.
    #[test]
    fn au5_a_full_tile_that_cannot_cover_steps_down_instead_of_refusing_the_fill() {
        let project_fps = Rational::new(25, 1).unwrap();
        let asset_fps = Rational::new(30, 1).unwrap();
        let mut document = seven_frame_gap_fixture(project_fps, asset_fps);
        // A capture in the failing residue class, and a gap twice its length.
        document
            .media_pool
            .iter_mut()
            .find(|asset| asset.id == AssetId(2))
            .expect("the pool holds room tone")
            .duration = TimeCode(61);
        let tone = document
            .asset(AssetId(2))
            .expect("the pool holds room tone");

        let whole =
            map_source_range_to_project(TimeCode::ZERO..tone.duration, asset_fps, project_fps)
                .expect("the asset maps");
        assert_eq!(whole, TimeCode(51));
        assert!(
            covering_source_range_for_project_duration(
                whole,
                asset_fps,
                project_fps,
                tone.duration,
                kinewright_media::ROOM_TONE_SAMPLE_RATE,
            )
            .is_err(),
            "the premise: a 51-frame tile cannot be covered by a 61-frame asset at 30 → 25"
        );
        let tile = tile_for(&document, tone, TimeCode(100))
            .expect("one frame shorter is coverable, and core's search finds it");
        assert_eq!(tile, TimeCode(50), "the search lands on the frame below");

        let gap = TimeCode(0)..TimeCode(100);
        let operations = room_tone_fill_operations(&document, TrackId(2), &gap, tone)
            .expect("a 100-frame gap tiles from a 61-frame capture rather than refusing");
        assert_eq!(operations.len(), 2, "50 + 50: {operations:?}");
        let mut cursor = gap.start;
        for operation in &operations {
            let Operation::AddClip { at, source, .. } = operation else {
                panic!("a fill is `AddClip`s: {operation:?}");
            };
            assert_eq!(*at, cursor, "butt-joined, never overlapping");
            let span = map_source_range_to_project(source.clone(), tone.fps, project_fps)
                .expect("the tile maps");
            cursor = TimeCode(cursor.0 + span.0);
        }
        assert_eq!(cursor, gap.end, "the tiles cover the gap exactly");

        // And it is a real fill: laid into the document, the gap is gone.
        let mut filled = document.clone();
        filled.tracks[1].clips[0].timeline_start = TimeCode(100);
        filled.duration = TimeCode(110);
        assert_eq!(
            filled.track_gaps(TrackId(2)),
            Some(vec![gap.clone()]),
            "the fixture's only gap is the leading hundred frames"
        );
        for operation in
            &room_tone_fill_operations(&filled, TrackId(2), &gap, tone).expect("the fill holds")
        {
            operation
                .apply(&mut filled)
                .expect("the fill is a document the core accepts");
        }
        assert_eq!(
            filled.track_gaps(TrackId(2)),
            Some(Vec::new()),
            "no residual `track_gap` remains after a multi-tile fill"
        );
    }

    /// Core's tile search at the app's own sample rate, for a whole gap.
    fn tile_for(
        document: &Document,
        asset: &MediaAsset,
        gap: TimeCode,
    ) -> Result<TimeCode, String> {
        kinewright_core::longest_coverable_project_tile(
            asset.duration,
            asset.fps,
            document.fps,
            kinewright_media::ROOM_TONE_SAMPLE_RATE,
            gap,
        )
        .map(|(tile, _)| tile)
        .map_err(|error| error.to_string())
    }

    /// AU5 §0 R139: each of core's three mapping refusals gets its own
    /// sentence, and none of them gets another's.
    ///
    /// `SourceTooShortToCover` is the one whose answer really is *record more
    /// room tone*; under a `_ =>` wildcard it printed
    /// `InexactDuration`'s "no exact source range", which sends an editor to
    /// look at the rate pair instead of at the microphone — the exact
    /// misdirection R137 exists to end.
    #[test]
    fn au5_each_mapping_refusal_gets_its_own_sentence() {
        use kinewright_core::TimeMappingError;
        let source_fps = Rational::new(30, 1).unwrap();
        let project_fps = Rational::new(25, 1).unwrap();
        let reason = |error: &TimeMappingError| {
            room_tone_skip_reason(TimeCode(7), source_fps, project_fps, error)
        };

        let inexact = reason(&TimeMappingError::InexactDuration {
            source_start: 0,
            project_duration: 7,
        });
        let no_covering = reason(&TimeMappingError::NoCoveringSourceRange {
            project_duration: 7,
            source_duration: 61,
        });
        let too_short = reason(&TimeMappingError::SourceTooShortToCover {
            project_duration: 7,
            minimum_source_frames: 62,
            source_duration: 61,
        });
        for sentence in [&inexact, &no_covering, &too_short] {
            assert!(
                sentence.contains("gap of 7 project frames"),
                "every refusal names the span that was asked for: {sentence}"
            );
            assert!(
                sentence.contains("30/1 / 25/1"),
                "and both rates: {sentence}"
            );
        }
        assert_ne!(inexact, no_covering);
        assert_ne!(no_covering, too_short);
        assert_ne!(inexact, too_short);

        assert!(inexact.ends_with("no exact source range at 30/1 / 25/1"));
        assert!(
            no_covering.contains("also carries its sample frames within the 61-source-frame"),
            "{no_covering}"
        );
        assert!(
            too_short.contains("needs at least 62 source frames of room tone")
                && too_short.contains("carries only 61"),
            "the one refusal whose answer is `record more room tone` says so: {too_short}"
        );
        assert!(
            !too_short.contains("no exact source range"),
            "and never wears `InexactDuration`'s sentence: {too_short}"
        );

        let other = reason(&TimeMappingError::NegativeFrames(TimeCode(-1)));
        assert!(
            other.contains("has no usable source range at 30/1 / 25/1"),
            "{other}"
        );
        for sentence in [&inexact, &no_covering, &too_short] {
            assert_ne!(*sentence, other);
        }
    }

    /// AU5 §0 R141: an uncoverable remainder is **split again**, not refused.
    ///
    /// Coverability is not monotone in `want`, so a remainder core cannot
    /// cover says nothing about `remainder − 1` or about 1. Asking core once
    /// for the whole gap and then insisting the leftover be coverable at
    /// exactly its own length refused gaps `plan_room_tone_fill` fills: 300
    /// combinations at 30 → 59.94, 226 at 30 → 50, 240 at 30 → 48, all with a
    /// store-produced 30 fps tone, because `RoomToneStore::asset_fps()` is
    /// `Rational::default()` and those three are workspace project rates.
    ///
    /// This is the reviewer's worked case: a twenty-second tone and a
    /// 1 001-frame gap at 30 → 59.94. Asking for the residue of 2 refuses;
    /// asking core for "the largest span at most 2" answers 1, twice.
    #[test]
    fn au5_an_uncoverable_remainder_is_split_again_rather_than_refusing_the_gap() {
        let project_fps = Rational::new(60_000, 1_001).unwrap();
        let asset_fps = Rational::new(30, 1).unwrap();
        let mut document = seven_frame_gap_fixture(project_fps, asset_fps);
        document.tracks[1].clips[0].timeline_start = TimeCode(1_001);
        // Twelve 30 fps source frames are twenty-four project frames at 59.94.
        document.duration = TimeCode(1_025);
        document
            .media_pool
            .iter_mut()
            .find(|asset| asset.id == AssetId(2))
            .expect("the pool holds room tone")
            .duration = TimeCode(600);
        let tone = document
            .asset(AssetId(2))
            .expect("the pool holds room tone");
        let gap = TimeCode(0)..TimeCode(1_001);
        assert_eq!(document.track_gaps(TrackId(2)), Some(vec![gap.clone()]));

        assert_eq!(tile_for(&document, tone, gap.end), Ok(TimeCode(999)));
        assert!(
            covering_source_range_for_project_duration(
                TimeCode(2),
                asset_fps,
                project_fps,
                tone.duration,
                kinewright_media::ROOM_TONE_SAMPLE_RATE,
            )
            .is_err(),
            "the residue of 2 has no covering range"
        );
        assert_eq!(tile_for(&document, tone, TimeCode(2)), Ok(TimeCode(1)));

        let operations = room_tone_fill_operations(&document, TrackId(2), &gap, tone)
            .expect("the residue is split again rather than refusing the gap");
        assert_eq!(operations.len(), 3, "999 + 1 + 1: {operations:?}");
        let mut cursor = gap.start;
        for operation in &operations {
            let Operation::AddClip { at, source, .. } = operation else {
                panic!("a fill is `AddClip`s: {operation:?}");
            };
            assert_eq!(*at, cursor, "butt-joined, never overlapping");
            let span = map_source_range_to_project(source.clone(), tone.fps, project_fps)
                .expect("the tile maps");
            cursor = TimeCode(cursor.0 + span.0);
        }
        assert_eq!(cursor, gap.end, "the three tiles sum to the gap exactly");

        let mut filled = document.clone();
        for operation in &operations {
            operation
                .apply(&mut filled)
                .expect("the fill is a document the core accepts");
        }
        assert_eq!(
            filled.track_gaps(TrackId(2)),
            Some(Vec::new()),
            "no residual `track_gap` remains at 30 \u{2192} 59.94"
        );
    }

    /// AU5 §0 R141: a partly-tiled gap names **both** the gap and the residue.
    ///
    /// The headline names the gap, which is the span an editor can see and
    /// asked about; core's refusal is about whatever is left of it. Printing
    /// only the residue said "gap of 1 project frames" about a 241-frame hole,
    /// and printing only the gap hid which span actually had no range. The
    /// annotation is `plan_room_tone_fill`'s, word for word.
    #[test]
    fn au5_a_refused_tile_names_both_the_gap_and_the_residue() {
        let project_fps = Rational::new(60, 1).unwrap();
        let asset_fps = Rational::new(30, 1).unwrap();
        let mut document = seven_frame_gap_fixture(project_fps, asset_fps);
        document.tracks[1].clips[0].timeline_start = TimeCode(241);
        document.duration = TimeCode(265);
        let tone = document
            .asset(AssetId(2))
            .expect("the pool holds room tone");
        let gap = TimeCode(0)..TimeCode(241);
        assert_eq!(document.track_gaps(TrackId(2)), Some(vec![gap.clone()]));
        assert_eq!(
            tile_for(&document, tone, gap.end),
            Ok(TimeCode(120)),
            "the repeating tile is the whole two-second capture"
        );
        let refusal = room_tone_fill_operations(&document, TrackId(2), &gap, tone)
            .expect_err("an odd residue is not representable at 30 \u{2192} 60");
        assert!(
            refusal.contains("gap of 241 project frames"),
            "the headline names the hole the editor can see: {refusal}"
        );
        assert!(
            refusal.contains("2 tile(s) covered all but its last 1 project frame(s)"),
            "and the annotation names how far it got and what is left: {refusal}"
        );

        let mut odd = document.clone();
        odd.tracks[1].clips[0].timeline_start = TimeCode(1);
        odd.duration = TimeCode(25);
        let tone = odd.asset(AssetId(2)).expect("the pool holds room tone");
        let first = TimeCode(0)..TimeCode(1);
        let refusal = room_tone_fill_operations(&odd, TrackId(2), &first, tone)
            .expect_err("one project frame is not representable at 30 \u{2192} 60");
        assert!(refusal.contains("gap of 1 project frames"), "{refusal}");
        assert!(
            !refusal.contains("tile(s) covered"),
            "nothing was covered, so nothing claims to have been: {refusal}"
        );
    }

    /// AU5 §0 R140: an NTSC capture under the floor is refused as a
    /// **coverage** failure naming the asset's own length, not as a rate one.
    ///
    /// The refusal has to send the editor to the microphone, not to the frame
    /// rate. Which sentence it is is core's call, not the app's: below the
    /// ~501-source-frame floor at 30 → 29.97 the search's last refusal is
    /// `NoCoveringSourceRange`, whose sentence ends by naming the
    /// **60-source-frame room-tone asset** as the thing the samples had to fit
    /// inside. The app no longer computes a floor of its own to append (R138's
    /// first text did, and it was a figure the app remembered rather than one
    /// the search produced).
    #[test]
    fn au5_a_short_ntsc_capture_is_refused_with_the_length_it_needs() {
        let project_fps = Rational::new(30_000, 1_001).unwrap();
        let asset_fps = Rational::new(30, 1).unwrap();
        let document = seven_frame_gap_fixture(project_fps, asset_fps);
        let tone = document
            .asset(AssetId(2))
            .expect("the pool holds room tone");
        assert_eq!(tone.duration, TimeCode(60), "two seconds of room tone");
        let gap = TimeCode(0)..TimeCode(7);
        let refusal = room_tone_fill_operations(&document, TrackId(2), &gap, tone)
            .expect_err("a two-second capture covers nothing at 29.97");
        assert!(
            refusal.contains("within the 60-source-frame room-tone asset"),
            "the refusal names the asset's own length as the binding limit: {refusal}"
        );
        assert!(
            refusal.contains("also carries its sample frames"),
            "and says coverage, not representability, is what failed: {refusal}"
        );
        let mut longer = document.clone();
        longer
            .media_pool
            .iter_mut()
            .find(|asset| asset.id == AssetId(2))
            .expect("the pool holds room tone")
            .duration = TimeCode(501);
        let tone = longer.asset(AssetId(2)).expect("the pool holds room tone");
        assert!(
            room_tone_fill_operations(&longer, TrackId(2), &gap, tone).is_ok(),
            "501 source frames is where covering first becomes possible at this rate pair"
        );
    }

    /// AU5 §0 R138 / R140: an NTSC project fills, and the tile starts deep in
    /// the capture.
    ///
    /// 30000/1001 against a 30/1 capture is the rate pair every North American
    /// project is in, and it needs both of core's AU5 searches. A 29.97
    /// project frame demands 1 601.6 sample frames and a 30 fps source frame
    /// supplies 1 600, so **no phase-0 range can ever cover**: the covering
    /// range for a 40-frame gap is `460..501`, forty-one source frames from
    /// the middle of the capture, which only a phase sweep as deep as the
    /// ratio's period can find.
    ///
    /// Two capture lengths, and the second is the point of R140. Twenty
    /// seconds is comfortably over the ~501-source-frame floor below which
    /// nothing at this rate pair covers anything. **Forty seconds is the
    /// length the app's own four-frame step-down used to refuse** — its
    /// coverable tile is 1 000 project frames — the span of the 1 001-frame
    /// map period — 199 frames
    /// below what 1 200 source frames map to — and it is an entirely ordinary
    /// capture, so that bound skipped every gap on the track for a large part
    /// of all NTSC recordings.
    #[test]
    fn au5_a_drop_frame_project_still_proposes_a_fill() {
        let project_fps = Rational::new(30_000, 1_001).unwrap();
        let asset_fps = Rational::new(30, 1).unwrap();
        for (label, capture) in [("twenty seconds", 600_i64), ("forty seconds", 1_200)] {
            let mut document = seven_frame_gap_fixture(project_fps, asset_fps);
            document.tracks[1].clips[0].timeline_start = TimeCode(40);
            document.duration = TimeCode(52);
            document
                .media_pool
                .iter_mut()
                .find(|asset| asset.id == AssetId(2))
                .expect("the pool holds room tone")
                .duration = TimeCode(capture);
            let tone = document
                .asset(AssetId(2))
                .expect("the pool holds room tone");
            let gap = TimeCode(0)..TimeCode(40);
            assert_eq!(document.track_gaps(TrackId(2)), Some(vec![gap.clone()]));
            let operations = room_tone_fill_operations(&document, TrackId(2), &gap, tone)
                .unwrap_or_else(|error| {
                    panic!("a {label} 30 fps capture fills an NTSC gap: {error}")
                });
            assert_eq!(operations.len(), 1, "{label}: {operations:?}");
            let Operation::AddClip { at, source, .. } = &operations[0] else {
                panic!("a fill is `AddClip`s: {operations:?}");
            };
            assert_eq!(*at, TimeCode::ZERO);
            assert_eq!(
                *source,
                TimeCode(460)..TimeCode(501),
                "{label}: forty-one source frames from the middle of the capture, which only \
                 a phase sweep deeper than three can find"
            );
            let mut filled = document.clone();
            for operation in &operations {
                operation
                    .apply(&mut filled)
                    .expect("the fill is a document the core accepts");
            }
            assert_eq!(
                filled.track_gaps(TrackId(2)),
                Some(Vec::new()),
                "{label}: no residual `track_gap` remains at 30000/1001"
            );
        }
    }

    /// AU5 §0 R134, carried into `IN1b` §5.4 rule 27: a room-tone refusal
    /// carries `timeline_unclassified`, and the inspector's own default is
    /// still `look_unclassified`.
    #[test]
    fn au5_a_room_tone_refusal_is_not_filed_under_look() {
        assert_eq!(
            InspectorEdits::default().incident_code(),
            crate::inspector_ui::LOOK_INCIDENT_CODE,
            "every CC4-CC6 look card keeps the code it has always had"
        );
        assert_eq!(
            crate::inspector_ui::LOOK_INCIDENT_CODE.code(),
            "look_unclassified"
        );
        let mut edits = InspectorEdits::default();
        edits.set_incident_code(ROOM_TONE_INCIDENT_CODE);
        assert_eq!(edits.incident_code(), ROOM_TONE_INCIDENT_CODE);
        assert_eq!(edits.incident_code().code(), "timeline_unclassified");
        assert_ne!(
            ROOM_TONE_INCIDENT_CODE,
            crate::inspector_ui::LOOK_INCIDENT_CODE,
            "the button is a timeline gesture; a `Room tone` refusal under `Look` \
             sends the editor to a surface that had nothing to do with it"
        );
        let source = include_str!("timeline_ui.rs")
            .split_once("\n#[cfg(test)]")
            .expect("timeline_ui.rs has a test module")
            .0;
        assert_eq!(
            source
                .matches("set_incident_code(ROOM_TONE_INCIDENT_CODE)")
                .count(),
            2,
            "`fill_room_tone_at_selection` and `poll_room_tone` both set it"
        );
        assert_eq!(
            source.matches("InspectorEdits::default()").count(),
            3,
            "and those are two of the file's three `InspectorEdits`; the third is \
             the envelope's, which keeps the `Look` default"
        );
    }

    /// MO1 R25: the clip context menu offers no paste with an empty
    /// clipboard, or when the clipboard holds this same clip.
    #[test]
    fn paste_menu_needs_another_clip_on_the_clipboard() {
        use kinewright_core::ClipId;

        assert!(clip_attributes_paste_operations(None, ClipId(2)).is_empty());
        assert!(clip_attributes_paste_operations(Some(ClipId(2)), ClipId(2)).is_empty());
    }

    /// MO1 R25: pasting copies every effect (`names: None`), with and
    /// without keyframes — the same `CopyClipAttributes` op either way.
    #[test]
    fn paste_menu_offers_keys_and_values_only() {
        use kinewright_core::{ClipId, Operation};

        let offered = clip_attributes_paste_operations(Some(ClipId(9)), ClipId(2));
        assert_eq!(
            offered,
            vec![
                Operation::CopyClipAttributes {
                    from_clip: ClipId(9),
                    to_clip: ClipId(2),
                    names: None,
                    include_keyframes: true,
                },
                Operation::CopyClipAttributes {
                    from_clip: ClipId(9),
                    to_clip: ClipId(2),
                    names: None,
                    include_keyframes: false,
                },
            ]
        );
    }
}

#[cfg(test)]
pub(crate) fn tests_paste_operations(clipboard: Option<ClipId>, clip: ClipId) -> Vec<Operation> {
    clip_attributes_paste_operations(clipboard, clip)
}

#[cfg(test)]
#[path = "review_c2_timeline.rs"]
mod review_c2_timeline;

/// MO2 R26: the generated-clip placement rule, the "+ Layer" menu through a
/// real app, and the wedge direction glyphs.
#[cfg(test)]
pub(crate) mod mo2_tests {
    use std::time::Duration;

    use kinewright_core::{AssetId, Rational, SolidColor, TRANSITION_DESCRIPTORS, Track};

    use super::*;

    const GREY: SolidColor = SolidColor {
        r: 128,
        g: 128,
        b: 128,
    };

    fn solid(id: u64, start: i64, end: i64) -> Clip {
        Clip {
            enabled: true,
            enabled_curve: None,
            id: ClipId(id),
            asset: AssetId(0),
            source_range: TimeCode(0)..TimeCode(end - start),
            content: ClipContent::Solid(GREY),
            timeline_start: TimeCode(start),
            effects: Vec::new(),
            transition_in: None,
            link: None,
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

    /// Tracks numbered 1.. bottom-up (`tracks[0]` is the bottom track), each
    /// holding solids at `(clip id, start, end)`.
    /// One track: its kind and its solids at `(clip id, start, end)`.
    type Lane<'a> = (TrackKind, &'a [(u64, i64, i64)]);

    fn layered(fps: (u32, u32), tracks: &[Lane]) -> Document {
        Document {
            tracks: (tracks.iter().zip(1..))
                .map(|((kind, clips), id)| Track {
                    id: TrackId(id),
                    kind: *kind,
                    name: None,
                    sync_lock: true,
                    clips: (clips.iter())
                        .map(|(clip, start, end)| solid(*clip, *start, *end))
                        .collect(),
                })
                .collect(),
            fps: Rational::new(fps.0, fps.1).expect("valid fps"),
            duration: TimeCode(1_000),
            ..Document::default()
        }
    }

    fn solid_at(track: u64, start: i64, duration: i64) -> Operation {
        Operation::AddSolidClip {
            track: TrackId(track),
            timeline_start: TimeCode(start),
            duration: TimeCode(duration),
            color: GREY,
        }
    }

    fn adjustment_at(track: u64, start: i64, duration: i64) -> Operation {
        Operation::AddAdjustmentClip {
            track: TrackId(track),
            timeline_start: TimeCode(start),
            duration: TimeCode(duration),
            effects: Vec::new(),
        }
    }

    const V: TrackKind = TrackKind::Video;

    /// R26: with no selection both kinds span `max(1, round(2×fps))` frames
    /// from the playhead.
    #[test]
    fn mo2_the_default_span_is_two_seconds_from_the_playhead() {
        for (fps, frames) in [
            ((30, 1), 60),
            ((30_000, 1_001), 60),
            ((24_000, 1_001), 48),
            ((25, 1), 50),
            ((1, 5), 1),
        ] {
            let document = layered(fps, &[(V, &[])]);
            for adjustment in [false, true] {
                let placed =
                    generated_clip_placement(&document, adjustment, None, TimeCode(10), None);
                let expected = if adjustment {
                    adjustment_at(1, 10, frames)
                } else {
                    solid_at(1, 10, frames)
                };
                assert_eq!(placed, Ok(expected), "{fps:?}");
            }
        }
    }

    /// R26: an adjustment spans the selected clip and takes the lowest free
    /// video track above it; a solid ignores the selection's span.
    #[test]
    fn mo2_an_adjustment_spans_the_selection_and_sits_above_it() {
        let document = layered(
            (30, 1),
            &[
                (V, &[(1, 20, 50)]),
                (V, &[(2, 30, 40)]),
                (V, &[]),
                (TrackKind::Audio, &[]),
            ],
        );
        let selected = Some(ClipId(1));
        assert_eq!(
            generated_clip_placement(&document, true, selected, TimeCode(0), None),
            Ok(adjustment_at(3, 20, 30))
        );
        assert_eq!(
            generated_clip_placement(&document, false, selected, TimeCode(100), None),
            Ok(solid_at(1, 100, 60)),
            "a solid needs only a free video track, from the playhead"
        );
    }

    /// R26: with no selection an adjustment sits above every video track
    /// with content in its span; a solid takes the lowest free track.
    #[test]
    fn mo2_without_a_selection_an_adjustment_clears_every_affected_track() {
        let document = layered(
            (30, 1),
            &[(V, &[(1, 0, 100)]), (V, &[]), (V, &[(2, 0, 100)]), (V, &[])],
        );
        assert_eq!(
            generated_clip_placement(&document, true, None, TimeCode(10), None),
            Ok(adjustment_at(4, 10, 60))
        );
        assert_eq!(
            generated_clip_placement(&document, false, None, TimeCode(10), None),
            Ok(solid_at(2, 10, 60))
        );
    }

    /// R26: an explicit eligible target track wins; an ineligible one (below
    /// the affected tracks, busy, or audio) falls back to the lowest eligible.
    #[test]
    fn mo2_an_eligible_target_wins_and_an_ineligible_one_falls_back() {
        let document = layered(
            (30, 1),
            &[
                (V, &[(1, 0, 100)]),
                (V, &[]),
                (V, &[]),
                (TrackKind::Audio, &[]),
            ],
        );
        let place = |adjustment, target| {
            generated_clip_placement(
                &document,
                adjustment,
                None,
                TimeCode(10),
                Some(TrackId(target)),
            )
        };
        assert_eq!(place(true, 3), Ok(adjustment_at(3, 10, 60)));
        assert_eq!(place(true, 1), Ok(adjustment_at(2, 10, 60)), "below");
        assert_eq!(place(true, 4), Ok(adjustment_at(2, 10, 60)), "audio");
        assert_eq!(place(false, 3), Ok(solid_at(3, 10, 60)));
        assert_eq!(place(false, 1), Ok(solid_at(2, 10, 60)), "busy");
    }

    /// R26: with no eligible track the refusal is typed — span and required
    /// position — and names no invented track.
    #[test]
    fn mo2_no_eligible_track_is_a_typed_refusal() {
        let document = layered((30, 1), &[(V, &[(1, 0, 100)]), (TrackKind::Audio, &[])]);
        let refused = generated_clip_placement(&document, true, None, TimeCode(10), None);
        let expected = PlacementRefusal {
            kind: "adjustment clip",
            span: TimeCode(10)..TimeCode(70),
            above: Some(TrackId(1)),
            overflow: false,
        };
        assert_eq!(refused, Err(expected.clone()));
        let message = expected.to_string();
        assert!(
            message.contains("frames 10..70") && message.contains("above track"),
            "{message}"
        );
        let refused = generated_clip_placement(&document, false, None, TimeCode(10), None);
        assert_eq!(
            refused,
            Err(PlacementRefusal {
                kind: "solid",
                span: TimeCode(10)..TimeCode(70),
                above: None,
                overflow: false,
            })
        );
    }

    /// One frame of the toolbar's "+ Layer" menu on `ctx`.
    fn layer_menu_frame(
        ctx: &egui::Context,
        app: &mut KinewrightApp,
        events: Vec<egui::Event>,
        time: f64,
    ) -> Vec<(String, egui::Rect)> {
        let _ = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(600.0, 400.0),
                )),
                time: Some(time),
                events,
                ..Default::default()
            },
            |ui| {
                let _ = crate::mixer_ui::take_strip_rects();
                app.generated_layer_menu(ui);
            },
        );
        crate::mixer_ui::take_strip_rects()
    }

    fn press_layer_menu(
        ctx: &egui::Context,
        app: &mut KinewrightApp,
        time: &mut f64,
        button: &str,
    ) {
        for _ in 0..2 {
            *time += 0.02;
            let _ = layer_menu_frame(ctx, app, Vec::new(), *time);
        }
        let rects = layer_menu_frame(ctx, app, Vec::new(), *time + 0.01);
        let target = (rects.iter().find(|(name, _)| name == button))
            .unwrap_or_else(|| panic!("the menu lays out `{button}`: {rects:?}"))
            .1
            .center();
        for pressed in [true, false] {
            *time += 0.02;
            let mut events = vec![egui::Event::PointerButton {
                pos: target,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }];
            if pressed {
                events.insert(0, egui::Event::PointerMoved(target));
            }
            let _ = layer_menu_frame(ctx, app, events, *time);
        }
    }

    /// Fix round 1 (review 2 B3): the wedge glyph is painted by the real
    /// timeline, not only by its helper — a directional transition shows its
    /// family letter on the clip, a crossfade shows none.
    #[test]
    fn mo2_the_timeline_paints_directional_wedge_glyphs() {
        use crate::app::in1_tests::{in1_harness, in1_shutdown};
        let painted = |name: &str| {
            let mut document = layered((30, 1), &[(V, &[(1, 0, 60), (2, 60, 120)])]);
            document.duration = TimeCode(120);
            document.tracks[0].clips[1].transition_in = Some(Transition {
                name: name.into(),
                duration: TimeCode(30),
            });
            let (mut app, _engine) = in1_harness(document);
            let ctx = egui::Context::default();
            crate::theme::install(&ctx);
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 500.0));
            let input = || egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            let _ = ctx.run_ui(input(), |ui| app.timeline(ui));
            let output = ctx.run_ui(input(), |ui| app.timeline(ui));
            in1_shutdown(&mut app);
            crate::theme::painted_text(&output)
        };
        let push = painted("push_left");
        assert!(push.iter().any(|text| text == "P"), "{push:?}");
        let fade = painted("crossfade");
        assert!(!fade.iter().any(|text| text == "P"), "{fade:?}");
    }

    /// The §8 parity gate's "+ Layer" rows: the real toolbar menu through the
    /// app to the Core; returns the operations the Core applied.
    pub(crate) fn mo2_layer_menu_sends(adjustment: bool) -> Vec<Operation> {
        use crate::app::in1_tests::{in1_drain_until_revision, in1_harness, in1_shutdown};
        let mut document = layered((30, 1), &[(V, &[(1, 10, 40)]), (V, &[])]);
        (document.resolution, document.duration) = ((320, 180), TimeCode(40));
        let selected = document.tracks[0].clips[0].id;
        let (mut app, _engine) = in1_harness(document);
        app.focused_mut().select_clip(selected);
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let (mut time, from) = (0.0, app.focused().revision);
        let entry = if adjustment {
            "New adjustment clip"
        } else {
            "New solid"
        };
        // The whole timeline, toolbar included — not the menu function alone.
        let mut frame = |app: &mut KinewrightApp, events: Vec<egui::Event>| {
            time += 0.05;
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1600.0, 500.0));
            let input = egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                events,
                ..Default::default()
            };
            let _ = crate::mixer_ui::take_strip_rects();
            let _ = ctx.run_ui(input, |ui| app.timeline(ui));
            crate::mixer_ui::take_strip_rects()
        };
        for name in ["timeline_add_layer", entry] {
            frame(&mut app, Vec::new());
            let rects = frame(&mut app, Vec::new());
            let at = (rects.iter().find(|(id, _)| id == name))
                .unwrap_or_else(|| panic!("the timeline draws {name}: {rects:?}"))
                .1
                .center();
            for pressed in [true, false] {
                let button = egui::Event::PointerButton {
                    pos: at,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                };
                frame(&mut app, vec![egui::Event::PointerMoved(at), button]);
            }
        }
        in1_drain_until_revision(&mut app, 0, from);
        let applied = crate::inspector_ui::mo2_parity::mo2_applied(&app);
        in1_shutdown(&mut app);
        applied
    }

    /// R26: "+ Layer ▸ New solid" lands a solid through the real app and
    /// core; "New adjustment clip" with nowhere above it is refused typed —
    /// no operation, no track created.
    #[test]
    fn mo2_the_layer_menu_places_a_solid_and_refuses_an_unplaceable_adjustment() {
        use crate::app::in1_tests::{
            in1_drain_core, in1_drain_until_revision, in1_harness, in1_shutdown,
        };
        let mut document = layered((30, 1), &[(V, &[])]);
        (document.resolution, document.duration) = ((320, 180), TimeCode::ZERO);
        let (mut app, _engine) = in1_harness(document);
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut time = 0.0;
        let from = app.focused().revision;
        press_layer_menu(&ctx, &mut app, &mut time, "timeline_add_layer");
        press_layer_menu(&ctx, &mut app, &mut time, "New solid");
        in1_drain_until_revision(&mut app, 0, from);
        let landed = &app.focused().document.tracks[0].clips;
        assert_eq!(landed.len(), 1);
        assert_eq!(landed[0].content, ClipContent::Solid(GREY));
        assert_eq!(
            (
                landed[0].timeline_start,
                app.focused().document.clip_duration(&landed[0])
            ),
            (TimeCode(0), Ok(TimeCode(60)))
        );

        let placed = app.focused().revision;
        let noted = app.pending_observations.len();
        press_layer_menu(&ctx, &mut app, &mut time, "timeline_add_layer");
        press_layer_menu(&ctx, &mut app, &mut time, "New adjustment clip");
        std::thread::sleep(Duration::from_millis(100));
        in1_drain_core(&mut app, 0);
        assert_eq!(app.focused().revision, placed, "no operation was sent");
        assert_eq!(
            app.focused().document.tracks.len(),
            1,
            "no track was created"
        );
        let refusal = &app.pending_observations[noted..];
        assert!(
            refusal.iter().any(
                |observation| observation.observed.contains("new adjustment clip")
                    && observation.observed.contains("above track")
            ),
            "the typed refusal is noted: {refusal:?}"
        );
        in1_shutdown(&mut app);
    }

    /// R26: the twelve directional transitions carry a letter and the
    /// on-screen motion (the name is the entry edge, so `_left` moves
    /// right); the three fades carry none.
    #[test]
    fn mo2_wedge_glyphs_name_each_directional_transition() {
        let mut directional = 0;
        for descriptor in TRANSITION_DESCRIPTORS {
            let (family, edge) = descriptor.name.split_once('_').unwrap_or_default();
            let letter = match family {
                "push" => "P",
                "slide" => "S",
                "wipe" => "W",
                _ => {
                    assert_eq!(
                        transition_glyph(descriptor.name),
                        None,
                        "{}",
                        descriptor.name
                    );
                    continue;
                }
            };
            let motion = match edge {
                "left" => egui::vec2(1.0, 0.0),
                "right" => egui::vec2(-1.0, 0.0),
                "up" => egui::vec2(0.0, 1.0),
                "down" => egui::vec2(0.0, -1.0),
                other => panic!("unknown edge {other}"),
            };
            assert_eq!(
                transition_glyph(descriptor.name),
                Some((letter, motion)),
                "{}",
                descriptor.name
            );
            directional += 1;
        }
        assert_eq!(directional, 12);
        let paint = |name: &str, duration| {
            let ctx = egui::Context::default();
            let output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(200.0, 40.0));
                let transition = Transition {
                    name: name.into(),
                    duration: TimeCode(duration),
                };
                paint_transition_glyph(ui.painter(), rect, &transition, 4.0);
            });
            crate::theme::painted_text(&output)
        };
        assert_eq!(paint("slide_down", 10), ["S"]);
        assert!(paint("crossfade", 10).is_empty());
        assert!(
            paint("push_left", 2).is_empty(),
            "too narrow a wedge stays bare"
        );
    }

    // Injected inside timeline_ui::mo2_tests; experiments only.
    #[test]
    fn reviewer2_mo2_successful_adjustment_menu_and_refusal_preserve_history() {
        use crate::app::in1_tests::{
            in1_drain_core, in1_drain_until_revision, in1_harness, in1_shutdown,
        };
        let mut document = layered((30, 1), &[(V, &[(1, 10, 40)]), (V, &[])]);
        (document.resolution, document.duration) = ((320, 180), TimeCode(40));
        let original = document.clone();
        let selected = document.tracks[0].clips[0].id;
        let (mut app, _engine) = in1_harness(document);
        app.focused_mut().select_clip(selected);
        let ctx = egui::Context::default();
        crate::theme::install(&ctx);
        let mut time = 0.0;
        let from = app.focused().revision;
        press_layer_menu(&ctx, &mut app, &mut time, "timeline_add_layer");
        press_layer_menu(&ctx, &mut app, &mut time, "New adjustment clip");
        in1_drain_until_revision(&mut app, 0, from);
        let stable = app.focused().document.clone();
        let placed = app.focused().revision;
        let clip = &stable.tracks[1].clips[0];
        assert_eq!(clip.content, ClipContent::Adjustment);
        assert_eq!(clip.timeline_start, TimeCode(10));
        assert_eq!(stable.clip_duration(clip), Ok(TimeCode(30)));
        // Same menu now has no room above the selected clip.
        press_layer_menu(&ctx, &mut app, &mut time, "timeline_add_layer");
        press_layer_menu(&ctx, &mut app, &mut time, "New adjustment clip");
        std::thread::sleep(Duration::from_millis(100));
        in1_drain_core(&mut app, 0);
        assert_eq!(app.focused().revision, placed);
        assert_eq!(app.focused().document, stable);
        app.undo();
        in1_drain_until_revision(&mut app, 0, placed);
        assert_eq!(
            *app.focused().document,
            original,
            "refusal adds no undo entry"
        );
        in1_shutdown(&mut app);
    }

    #[test]
    fn reviewer2_mo2_selected_span_does_not_eagerly_overflow_unused_default() {
        let mut document = layered((30, 1), &[(V, &[(1, 0, 60)]), (V, &[])]);
        document.tracks[0].clips[0].timeline_start = TimeCode(i64::MAX - 100);
        document.duration = TimeCode(i64::MAX - 40);
        document.validate().unwrap();
        let selected = document.tracks[0].clips[0].id;
        let op = generated_clip_placement(
            &document,
            true,
            Some(selected),
            TimeCode(i64::MAX - 45),
            None,
        )
        .expect("selected span is representable");
        assert!(
            matches!(op,Operation::AddAdjustmentClip{timeline_start:TimeCode(start),duration:TimeCode(60),..} if start==i64::MAX-100)
        );
        // Without a selection the default two-second span is unrepresentable:
        // a typed refusal, not an overflow.
        for adjustment in [true, false] {
            let playhead = TimeCode(i64::MAX - 45);
            let refused = generated_clip_placement(&document, adjustment, None, playhead, None);
            let refusal = refused.expect_err("the default span passes i64::MAX");
            assert!(refusal.overflow, "{refusal:?}");
            let message = refusal.to_string();
            assert!(message.contains("past the last frame"), "{message}");
        }
    }
}
