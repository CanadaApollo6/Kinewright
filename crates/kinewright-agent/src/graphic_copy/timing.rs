//! The still part of a graphic, and copies that make it longer or shorter.
//!
//! Everything before the still part keeps its distance from the start of the
//! shot, and everything after it keeps its distance from the end. The work grows
//! with the number of layers and keys, never with the number of frames.

use std::{borrow::Cow, collections::BTreeSet, ops::Range};

use kinewright_core::{
    AutomationCurve, Clip, ClipContent, ClipId, CompositeShot, Effect, KeyframeInterpolation,
    Marker, MotionTiming, ProtectedFrames, TimeCode, Title, TrackKind,
};

use super::{Changes, Field, Part, changes_by_layer, check_layer, layers, shape};

/// The frames of a shot that a copy can repeat or leave out.
///
/// Every title that is ever switched on is on the timeline here with all its
/// words, and nothing moves. An effect can still hide a title.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hold {
    /// The first still frame.
    pub start: TimeCode,
    /// The frame after the last still frame.
    pub end: TimeCode,
    /// The shortest copy, which keeps at least one still frame.
    pub minimum_duration: TimeCode,
}

/// Find the frames of a graphic that can change length: the longest still part,
/// or the later of two equal ones.
///
/// # Errors
///
/// Returns why a copy can only have the original length.
pub fn hold(shot: &CompositeShot) -> Result<Hold, String> {
    hold_for_changes(shot, &Changes::new())
}

/// A field error says nothing about whether the shot can change length.
#[derive(Clone, Debug, thiserror::Error)]
pub enum HoldError {
    #[error("{0}")]
    InvalidFields(String),
    #[error("{0}")]
    FixedLength(String),
}

/// Find the still part on the original clock with the copy's words and colours.
///
/// # Errors
///
/// Returns why the fields are invalid or only the original length is available.
pub fn hold_with_fields(shot: &CompositeShot, changes: &[Field]) -> Result<Hold, HoldError> {
    let changes = changes_by_layer(shot, changes).map_err(HoldError::InvalidFields)?;
    let draft = shape::recolored(shot, &changes);
    hold_for_changes(&draft, &changes).map_err(HoldError::FixedLength)
}

fn hold_for_changes(shot: &CompositeShot, changes: &Changes<'_>) -> Result<Hold, String> {
    let still = still_part(shot, changes)?;
    let (spare, _) = spare_frames(shot, &still)?;
    Ok(Hold {
        start: TimeCode(still.start),
        end: TimeCode(still.end),
        minimum_duration: TimeCode(shot.duration.0 - spare),
    })
}

/// Add or remove frames at the end of the hold and return its first frame.
pub(super) fn retime(
    shot: &mut CompositeShot,
    duration: TimeCode,
    changes: &Changes<'_>,
) -> Result<TimeCode, String> {
    let still = still_part(shot, changes)?;
    let (spare, limit) = spare_frames(shot, &still)?;
    let shortest = shot.duration.0 - spare;
    if duration.0 < shortest {
        return Err(match limit {
            Limit::Motion => format!(
                "“{}” needs at least {shortest} frames. Its opening and ending use the rest.",
                shot.name
            ),
            Limit::Marker(marker) if marker.label.is_empty() => format!(
                "Marker {} is in the still part, so this copy needs at least {shortest} frames.",
                marker.id
            ),
            Limit::Marker(marker) => format!(
                "Marker “{}” is in the still part, so this copy needs at least {shortest} frames.",
                marker.label
            ),
            Limit::Fitted(layer) => format!(
                "Layer {layer} needs room between its entrance and exit keys. Use at least {shortest} frames."
            ),
            Limit::Protected(layer, frames) => format!(
                "Layer {layer} protects {frames} frames of its entrance and exit, so this copy needs at least {shortest} frames."
            ),
        });
    }

    let change = duration.0 - shot.duration.0;
    shot.duration = duration;
    for marker in &mut shot.markers {
        if marker.position.0 >= still.end {
            shift(&mut marker.position, change)?;
        }
    }
    for track in &mut shot.tracks {
        if track.kind == TrackKind::Video {
            for clip in &mut track.clips {
                move_ending(clip, still.end, change)?;
            }
        }
    }
    Ok(TimeCode(still.start))
}

/// Move the part of a layer at or after frame `end` of the shot by `change`
/// frames.
fn move_ending(clip: &mut Clip, end: i64, change: i64) -> Result<(), String> {
    let end = end - clip.timeline_start.0;
    if end <= 0 {
        return shift(&mut clip.timeline_start, change);
    }
    if length(clip)? < end {
        return Ok(());
    }
    shift(&mut clip.source_range.end, change)?;
    let length = TimeCode(length(clip)?);
    let id = clip.id;
    for curve in curves_mut(clip) {
        for key in &mut curve.keyframes {
            if key.at.0 >= end {
                shift(&mut key.at, change)?;
            }
        }
        // Fitted keys are checked against the layer's length, and later trims
        // start from the positions recorded here.
        let moved = match curve.motion.as_deref().map(MotionTiming::protected) {
            Some(protected) => curve.fit_motion(protected, length, length),
            None => curve.validate_ordered().map_err(|error| error.to_string()),
        };
        moved.map_err(|reason| {
            format!("Layer {id} cannot keep its timing at this length. {reason}")
        })?;
    }
    Ok(())
}

fn shift(at: &mut TimeCode, change: i64) -> Result<(), String> {
    *at = at
        .checked_add(TimeCode(change))
        .ok_or("This length runs past the last timeline frame.")?;
    Ok(())
}

/// What stops a copy from being any shorter.
enum Limit<'a> {
    Motion,
    Marker(&'a Marker),
    Fitted(ClipId),
    Protected(ClipId, i64),
}

/// Core can fit a single unprotected value at frame zero to any length,
/// including one frame. It has no entrance or exit to keep apart.
fn fitted_bounds(curve: &AutomationCurve) -> Option<ProtectedFrames> {
    let protected = curve.motion.as_ref()?.protected();
    if protected == ProtectedFrames::default()
        && let [key] = curve.keyframes.as_slice()
        && key.at == TimeCode::ZERO
    {
        return None;
    }
    Some(protected)
}

/// How many still frames a copy can leave out, and what needs the others.
fn spare_frames<'a>(
    shot: &'a CompositeShot,
    still: &Range<i64>,
) -> Result<(i64, Limit<'a>), String> {
    let mut spare = (still.end - still.start - 1, Limit::Motion);
    let mut keep = |frames: i64, limit| {
        if frames < spare.0 {
            spare = (frames.max(0), limit);
        }
    };
    for marker in &shot.markers {
        if still.contains(&marker.position.0) {
            keep(still.end - 1 - marker.position.0, Limit::Marker(marker));
        }
    }
    for clip in layers(shot) {
        let layer = Layer::new(clip, shot.resolution)?;
        if layer.start >= still.end || layer.end() < still.end {
            continue;
        }
        for curve in curves(clip) {
            let Some(protected) = fitted_bounds(curve) else {
                continue;
            };
            let total = protected.intro.saturating_add(protected.outro);
            // Core cannot refit a curve with no frame between its two protected
            // parts, so later trims of the copy need one.
            let needed = total.saturating_add(2);
            keep(
                layer.length.saturating_sub(needed),
                if total == 0 {
                    Limit::Fitted(clip.id)
                } else {
                    Limit::Protected(clip.id, total)
                },
            );
            // A later trim scales interior keys but pins the two ends. Keep
            // each interior key strictly between those ends on the new clock.
            let exit = layer.length - 1 - protected.outro;
            let cut = still.end - layer.start;
            for key in &curve.keyframes {
                let at = key.at.0;
                if protected.intro < at && at < exit {
                    let room = if at < cut {
                        exit - 1 - at
                    } else {
                        at - 1 - protected.intro
                    };
                    keep(room, Limit::Fitted(clip.id));
                }
            }
        }
    }
    Ok(spare)
}

/// The longest run of frames where nothing changes and every title shows all
/// its words.
pub(super) fn still_part(
    shot: &CompositeShot,
    changes: &Changes<'_>,
) -> Result<Range<i64>, String> {
    let duration = shot.duration.0;
    if duration <= 0 {
        return Err("This shot has no frames.".to_owned());
    }
    let mut busy = Vec::new();
    let followed: BTreeSet<_> = layers(shot).filter_map(Clip::parent_clip).collect();
    for clip in layers(shot) {
        let layer = Layer::new(clip, shot.resolution)?;
        if layer.end() > duration {
            return Err(format!("Layer {} ends after the shot.", clip.id));
        }
        if followed.contains(&clip.id) && !layer.has_all_keys_inside() {
            return Err(format!(
                "Layer {} moves the layers that follow it before it starts or after it ends. Keep {duration} frames.",
                clip.id
            ));
        }
        let title = titled(clip, changes.get(&Part::own(clip.id)).copied());
        let mut moves = layer.moves(title.as_deref());
        if longest_gap(&mut moves, duration).is_none() {
            return Err(format!(
                "Layer {} moves from the first frame to the last, so this graphic has no still part to make longer or shorter. Keep {duration} frames.",
                clip.id
            ));
        }
        busy.append(&mut moves);
        if let Some(title) = &title {
            layer.add_incomplete_title(duration, title, &mut busy);
        }
    }
    longest_gap(&mut busy, duration).ok_or_else(|| {
        format!(
            "The titles in “{}” are never all on screen, complete and still at the same time, so there is no single hold to change. Keep {duration} frames.",
            shot.name
        )
    })
}

/// The frames that between them show every place a graphic's layers take.
pub(super) struct Frames {
    /// The first frame of each stretch where nothing changes.
    pub still: Vec<Range<i64>>,
    /// Every frame where something does.
    pub moving: Vec<Range<i64>>,
}

/// Find the frames that differ for the `drawn` layers, each with the layer
/// frames where its letters are at rest, and for the `parents` that carry them.
pub(super) fn changing_frames<'a>(
    shot: &CompositeShot,
    drawn: impl Iterator<Item = (&'a Clip, Range<i64>)>,
    parents: impl Iterator<Item = &'a Clip>,
) -> Result<Frames, String> {
    let end = shot.duration.0;
    let mut spans = Vec::new();
    for (clip, rest) in drawn {
        let layer = Layer::new(clip, shot.resolution)?;
        spans.append(&mut layer.moves_as_one(clip.content.title(), Purpose::Overlap));
        // Individual letter motion makes this box unavailable. Only its
        // arrival and departure change which pairs we can compare.
        spans.extend([
            layer.span(rest.start, rest.start),
            layer.span(rest.end, rest.end),
        ]);
    }
    for clip in parents {
        let layer = Layer::new(clip, shot.resolution)?;
        if layer.has_all_keys_inside() {
            spans.append(&mut layer.moves_as_one(None, Purpose::Overlap));
        } else {
            spans.push(0..end);
        }
    }
    spans.sort_unstable_by_key(|span| span.start);
    let (mut still, mut moving) = (Vec::new(), Vec::new());
    let mut free = 0;
    for span in spans.iter().chain([&(end..end)]) {
        let (from, to) = (span.start.min(end), span.end.min(end));
        if free < from {
            still.push(free..free + 1);
            free = from;
        }
        if free < to {
            moving.push(free..to);
            free = to;
        }
    }
    Ok(Frames { still, moving })
}

/// The longest run of frames from 0 to `end` that no span covers, or the later
/// of two equal ones. An empty span covers nothing but still splits a run.
fn longest_gap(spans: &mut [Range<i64>], end: i64) -> Option<Range<i64>> {
    spans.sort_unstable_by_key(|span| span.start);
    let mut free = 0;
    let mut longest: Option<Range<i64>> = None;
    for span in spans.iter().chain([&(end..end)]) {
        let gap = free..span.start;
        if !gap.is_empty()
            && longest
                .as_ref()
                .is_none_or(|longest| gap.end - gap.start >= longest.end - longest.start)
        {
            longest = Some(gap);
        }
        free = free.max(span.end);
    }
    longest
}

/// Retiming must preserve even a flat key. Overlap checks only need
/// another sample when a layer changes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Retime,
    Overlap,
}

/// A layer's place in the shot. Its own frames count from its start.
struct Layer<'a> {
    clip: &'a Clip,
    /// The picture size of the shot, which decides how its titles wrap.
    resolution: (u32, u32),
    start: i64,
    length: i64,
}

impl<'a> Layer<'a> {
    fn new(clip: &'a Clip, resolution: (u32, u32)) -> Result<Self, String> {
        check_layer(clip)?;
        let length = length(clip)?;
        let start = clip.timeline_start.0;
        if start < 0 || length <= 0 || start.checked_add(length).is_none() {
            return Err(format!("Layer {} has no valid length.", clip.id));
        }
        Ok(Self {
            clip,
            resolution,
            start,
            length,
        })
    }

    const fn end(&self) -> i64 {
        self.start + self.length
    }

    /// Whether nothing is keyed before the layer starts or after it ends. A
    /// parent also carries its layers while it is not on the timeline.
    fn has_all_keys_inside(&self) -> bool {
        (curves(self.clip).flat_map(|curve| &curve.keyframes))
            .all(|key| (0..self.length).contains(&key.at.0))
    }

    /// The frames of the shot that show the layer's frames `from..to`.
    fn span(&self, from: i64, to: i64) -> Range<i64> {
        self.start + from.clamp(0, self.length)..self.start + to.clamp(0, self.length)
    }

    /// The frames of a move that comes to rest at `to`. A move that arrives on
    /// the layer's last frame is never seen at rest.
    fn moving(&self, from: i64, to: i64) -> Range<i64> {
        let rests = to < self.length - 1;
        self.span(from, if rests { to } else { self.length })
    }

    /// Where the layer changes. Its start, its end and each key split a still
    /// part, so whatever moves with the ending is never inside one.
    fn moves(&self, title: Option<&Title>) -> Vec<Range<i64>> {
        let mut spans = self.moves_as_one(title, Purpose::Retime);
        if let Some(title) = title {
            // More letters take longer to arrive and to leave.
            match title.text_at_rest(TimeCode(self.length), self.resolution) {
                Some(rest) => {
                    spans.push(self.span(0, *rest.start()));
                    spans.push(self.span(rest.end() + 1, self.length));
                }
                None => spans.push(self.span(0, self.length)),
            }
        }
        spans
    }

    /// The same, but for letters that move on their own.
    fn moves_as_one(&self, title: Option<&Title>, purpose: Purpose) -> Vec<Range<i64>> {
        if matches!(
            self.clip.content,
            ClipContent::Model(_) | ClipContent::Particles(_)
        ) {
            return vec![self.span(0, self.length)];
        }
        let mut spans = vec![self.span(0, 0), self.span(self.length, self.length)];
        if let Some(transition) = &self.clip.transition_in
            && transition.duration.0 > 1
        {
            spans.push(self.moving(0, transition.duration.0 - 1));
        }
        if let Some(title) = title {
            // The renderer shows a fade of one frame as no fade.
            if title.fade_in_frames.0 > 1 {
                spans.push(self.moving(0, title.fade_in_frames.0 - 1));
            }
            if title.fade_out_frames.0 > 1 {
                spans.push(self.span(
                    self.length.saturating_sub(title.fade_out_frames.0),
                    self.length,
                ));
            }
        }
        for curve in curves(self.clip) {
            let mut held = None;
            for piece in pieces(curve) {
                match piece.value {
                    Some(value) if purpose == Purpose::Overlap && held == Some(value) => continue,
                    Some(_) => spans.push(self.span(piece.from, piece.from)),
                    None => spans.push(self.moving(piece.from, piece.to)),
                }
                held = piece.value;
            }
            if purpose == Purpose::Overlap {
                continue;
            }
            // Keep every key of a protected entrance and exit in place, even
            // where the curve is flat between two of them.
            if let Some(protected) = fitted_bounds(curve) {
                let exit = (self.length - 1).saturating_sub(protected.outro);
                let keys = || curve.keyframes.iter().map(|key| key.at.0);
                if let Some(last) = keys().rfind(|at| *at <= protected.intro) {
                    spans.push(self.span(0, last));
                }
                if let Some(first) = keys().find(|at| *at >= exit) {
                    spans.push(self.span(first, self.length));
                }
            }
        }
        spans
    }

    /// Add the frames where a title is missing, switched off or without some of
    /// its words. A title that is never switched on does not count.
    fn add_incomplete_title(&self, duration: i64, title: &Title, spans: &mut Vec<Range<i64>>) {
        let switch = self.clip.enabled_curve.as_deref();
        let last = TimeCode(self.length - 1);
        let ever_on = self.clip.is_enabled_at(TimeCode::ZERO)
            || self.clip.is_enabled_at(last)
            || switch.is_some_and(|curve| {
                curve
                    .keyframes
                    .iter()
                    .any(|key| key.value >= 1 && (TimeCode::ZERO..last).contains(&key.at))
            });
        if !ever_on {
            return;
        }
        spans.extend([0..self.start, self.end()..duration]);
        let words = i64::try_from(title.word_count()).unwrap_or(i64::MAX);
        let reveal = title.words_revealed_curve.as_deref();
        if reveal.is_none() && i64::from(title.words_revealed) < words {
            spans.push(0..duration);
        }
        for (curve, needed) in [(switch, 1), (reveal, words)] {
            spans.extend(
                curve
                    .into_iter()
                    .flat_map(pieces)
                    .filter(|piece| piece.value.is_some_and(|value| value < needed))
                    .map(|piece| self.span(piece.from, piece.to)),
            );
        }
    }
}

/// The title of a layer with the copy's words in place. A pause that showed the
/// full original name may show only the first word of its replacement, so this
/// uses the same refit as the edit.
pub(super) fn titled<'a>(clip: &'a Clip, change: Option<&Field>) -> Option<Cow<'a, Title>> {
    let title = clip.content.title()?;
    match change {
        Some(Field::Text { value, .. }) if value.as_str() != title.text.as_ref() => {
            let mut edited = title.clone();
            edited.set_text(value.clone());
            Some(Cow::Owned(edited))
        }
        _ => Some(Cow::Borrowed(title)),
    }
}

fn length(clip: &Clip) -> Result<i64, String> {
    clip.source_range
        .end
        .checked_sub(clip.source_range.start)
        .map(|length| length.0)
        .ok_or_else(|| format!("Layer {} has no valid length.", clip.id))
}

/// The frames `from..to` of a curve, with their value or `None` while it moves.
struct Piece {
    from: i64,
    to: i64,
    value: Option<i64>,
}

/// Split a curve at its keys. The first and last values hold outside them.
fn pieces(curve: &AutomationCurve) -> impl Iterator<Item = Piece> {
    let keys = &curve.keyframes;
    let before = keys.first().map(|first| Piece {
        from: i64::MIN,
        to: first.at.0,
        value: Some(first.value),
    });
    let after = keys.last().map(|last| Piece {
        from: last.at.0,
        to: i64::MAX,
        value: Some(last.value),
    });
    let between = keys.windows(2).map(|pair| {
        let still =
            pair[0].interpolation == KeyframeInterpolation::Hold || pair[0].value == pair[1].value;
        Piece {
            from: pair[0].at.0,
            to: pair[1].at.0,
            value: still.then_some(pair[0].value),
        }
    });
    before.into_iter().chain(between).chain(after)
}

/// Every curve that a copied layer keeps, on or off.
pub(super) fn curves(clip: &Clip) -> impl Iterator<Item = &AutomationCurve> {
    let title = clip.content.title();
    let words = title.and_then(|title| title.words_revealed_curve.as_deref());
    let spacing = title.and_then(|title| title.lettering.as_ref()?.spacing_curve.as_ref());
    clip.effects
        .iter()
        .flat_map(|effect| effect.keyframes.values().chain(&effect.enabled_curve))
        .chain(clip.enabled_curve.as_deref())
        .chain(words)
        .chain(spacing)
}

/// The same curves as [`curves`], to change.
fn curves_mut(clip: &mut Clip) -> impl Iterator<Item = &mut AutomationCurve> {
    let (words, spacing) = match &mut clip.content {
        ClipContent::Title(title) => (
            title.words_revealed_curve.as_deref_mut(),
            (title.lettering.as_mut()).and_then(|lettering| lettering.spacing_curve.as_mut()),
        ),
        _ => (None, None),
    };
    clip.effects
        .iter_mut()
        .flat_map(|effect: &mut Effect| {
            effect
                .keyframes
                .values_mut()
                .chain(&mut effect.enabled_curve)
        })
        .chain(clip.enabled_curve.as_deref_mut())
        .chain(words)
        .chain(spacing)
}
