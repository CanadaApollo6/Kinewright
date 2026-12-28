//! Entrances and exits that a title plays one letter, word or line at a time.
//!
//! A move says where each unit starts and how it comes to rest where the text
//! is laid out. It is kept by its distance from the ends of the clip, so
//! trims and new words never leave it unfinished. Nothing here lays out text:
//! a move only says how far each part of it is from its place.

use std::ops::{Range, RangeInclusive};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    AutomationCurve, Keyframe, KeyframeInterpolation, MAX_KEY_FRAME_OFFSET, Rational, TimeCode,
    Title, ease_kernel, title_layout,
};

/// Letter spacing in thousandths of the font size.
pub const LETTER_SPACING_MIN: i64 = -200;
pub const LETTER_SPACING_MAX: i64 = 1_000;

/// Delays are stored in hundredths of a frame.
const TICKS_PER_FRAME: i64 = 100;
const PROGRESS_ONE: i64 = 1_000_000;

/// The part of a title that moves as one.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TextUnit {
    /// A grapheme cluster: a letter with its marks, or a whole emoji.
    #[default]
    Letter,
    Word,
    Line,
}

/// Which unit moves first.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TextOrder {
    #[default]
    Forwards,
    Backwards,
    /// From the middle of each line outwards. Lines go from the middle one.
    FromCenter,
}

/// How far a unit is from its place before an entrance, or after an exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields, default)]
pub struct TextOffsets {
    /// Hundredths of the font size. Positive is right.
    #[serde(skip_serializing_if = "is_zero")]
    #[schemars(range(min = -2_000, max = 2_000), extend("default" = 0))]
    pub x_hundredths: i32,
    /// Hundredths of the font size. Positive is down.
    #[serde(skip_serializing_if = "is_zero")]
    #[schemars(range(min = -2_000, max = 2_000), extend("default" = 0))]
    pub y_hundredths: i32,
    #[serde(skip_serializing_if = "is_whole")]
    #[schemars(range(min = 0, max = 1_000), extend("default" = 100))]
    pub scale_percent: i32,
    /// Hundredths of a degree, clockwise.
    #[serde(skip_serializing_if = "is_zero")]
    #[schemars(range(min = -72_000, max = 72_000), extend("default" = 0))]
    pub rotation_centidegrees: i32,
    #[serde(skip_serializing_if = "is_whole")]
    #[schemars(range(min = 0, max = 100), extend("default" = 100))]
    pub opacity_percent: i32,
    /// Extra distance from the side or middle the line is aligned to, as a
    /// percentage of the distance at rest.
    #[serde(skip_serializing_if = "is_zero")]
    #[schemars(range(min = -100, max = 400), extend("default" = 0))]
    pub spread_percent: i32,
}

// Serde's `skip_serializing_if` callbacks receive references to the fields.
#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_zero(value: &i32) -> bool {
    *value == 0
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_whole(value: &i32) -> bool {
    *value == 100
}

impl TextOffsets {
    /// A unit in its place.
    pub const REST: Self = Self {
        x_hundredths: 0,
        y_hundredths: 0,
        scale_percent: 100,
        rotation_centidegrees: 0,
        opacity_percent: 100,
        spread_percent: 0,
    };
}

impl Default for TextOffsets {
    fn default() -> Self {
        Self::REST
    }
}

/// How a title's text arrives or leaves, one unit after another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TextMove {
    #[serde(default)]
    pub unit: TextUnit,
    #[serde(default)]
    pub order: TextOrder,
    /// Hundredths of a frame between one unit and the next, 0..=10000.
    #[serde(default)]
    #[schemars(range(min = 0, max = 10_000))]
    pub delay_hundredths: i32,
    /// How long each unit moves, in frames, 1..=10000.
    #[schemars(range(min = 1, max = 10_000))]
    pub length_frames: i32,
    /// Where each unit comes from in an entrance and goes to in an exit.
    pub offsets: TextOffsets,
    /// How an entrance slows down. An exit plays it backwards.
    #[serde(default)]
    pub easing: KeyframeInterpolation,
}

/// What each value of a move must stay within: its delay and length, then its
/// offsets.
pub const TEXT_MOVE_LIMITS: [(&str, RangeInclusive<i32>); 8] = [
    ("delay_hundredths", 0..=10_000),
    ("length_frames", 1..=10_000),
    ("x_hundredths", -2_000..=2_000),
    ("y_hundredths", -2_000..=2_000),
    ("scale_percent", 0..=1_000),
    ("rotation_centidegrees", -72_000..=72_000),
    ("opacity_percent", 0..=100),
    ("spread_percent", -100..=400),
];

/// A value outside its range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OutOfRange {
    pub name: &'static str,
    pub min: i64,
    pub max: i64,
    pub actual: i64,
}

impl TextMove {
    fn validate(&self) -> Result<(), OutOfRange> {
        let offsets = self.offsets;
        let values = [
            self.delay_hundredths,
            self.length_frames,
            offsets.x_hundredths,
            offsets.y_hundredths,
            offsets.scale_percent,
            offsets.rotation_centidegrees,
            offsets.opacity_percent,
            offsets.spread_percent,
        ];
        for ((name, range), actual) in TEXT_MOVE_LIMITS.into_iter().zip(values) {
            if !range.contains(&actual) {
                return Err(OutOfRange {
                    name,
                    min: i64::from(*range.start()),
                    max: i64::from(*range.end()),
                    actual: i64::from(actual),
                });
            }
        }
        Ok(())
    }

    /// From the first unit setting off to the last one at rest.
    fn ticks(&self, last_rank: i64) -> i64 {
        i64::from(self.length_frames) * TICKS_PER_FRAME
            + i64::from(self.delay_hundredths) * last_rank
    }
}

/// How a title's letters are set and how they arrive and leave.
///
/// The entrance starts with the clip and the exit ends with it. When the two
/// do not both fit with a frame at rest between them, they play faster, by the
/// same amount, until they do.
#[derive(Debug, Default, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Lettering {
    /// Extra room between letters in thousandths of the font size, -200..=1000.
    /// Ignored while `spacing_curve` is set.
    #[serde(default, skip_serializing_if = "is_no_spacing")]
    #[schemars(default, range(min = LETTER_SPACING_MIN, max = LETTER_SPACING_MAX))]
    pub spacing: i16,
    /// `spacing` at each clip-local frame. The font size and the scrim leave
    /// room for the widest key throughout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub spacing_curve: Option<AutomationCurve>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub entrance: Option<TextMove>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default)]
    pub exit: Option<TextMove>,
    /// Frames of the moves that a cut left before this clip. A split title
    /// goes on from where it was, so both halves show what they did before.
    #[serde(default, skip_serializing_if = "is_no_time")]
    #[schemars(default)]
    pub hidden_before: TimeCode,
    /// Frames of the moves that a cut left after this clip.
    #[serde(default, skip_serializing_if = "is_no_time")]
    #[schemars(default)]
    pub hidden_after: TimeCode,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_no_spacing(spacing: &i16) -> bool {
    *spacing == 0
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_no_time(time: &TimeCode) -> bool {
    time.0 == 0
}

/// One change to how a title is animated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TitleAnimation {
    /// Replace the entrance. `null` removes it.
    Entrance(Option<TextMove>),
    /// Replace the exit. `null` removes it.
    Exit(Option<TextMove>),
    /// Replace the letter spacing keys. `null` removes them. Values are
    /// thousandths of the font size, -200..=1000, at clip-local frames.
    LetterSpacing(Option<AutomationCurve>),
}

/// How far one unit still is from its place, as the renderer draws it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextPose {
    /// Font sizes.
    pub x: f32,
    pub y: f32,
    pub scale: f32,
    /// Radians, clockwise.
    pub rotation: f32,
    pub opacity: f32,
    /// A share of the distance from where the line is aligned.
    pub spread: f32,
}

/// Characters of one line that move together.
#[derive(Debug, Clone, PartialEq)]
pub struct TextPiece {
    pub line: usize,
    /// Places in the line, counted in characters.
    pub characters: Range<usize>,
    /// `None` once the piece is in its place.
    pub pose: Option<TextPose>,
}

/// Which move plays at a frame, and how far into it that is.
struct Playing<'a> {
    text_move: &'a TextMove,
    exit: bool,
    /// Ticks from the clip's own end of the move, times `scale`.
    elapsed: i128,
    scale: i128,
}

impl Playing<'_> {
    /// How far a unit is from its place, from 1 down to 0.
    #[allow(clippy::cast_precision_loss)]
    fn remaining(&self, rank: i64, last_rank: i64) -> f32 {
        // Seen from the end of the clip, the unit that leaves last is first.
        let rank = if self.exit { last_rank - rank } else { rank };
        let since = self.elapsed
            - i128::from(rank) * i128::from(self.text_move.delay_hundredths) * self.scale;
        let length =
            i128::from(self.text_move.length_frames) * i128::from(TICKS_PER_FRAME) * self.scale;
        let progress = (since * i128::from(PROGRESS_ONE) / length).clamp(0, PROGRESS_ONE.into());
        let progress = i64::try_from(progress).unwrap_or(PROGRESS_ONE);
        if progress == PROGRESS_ONE {
            return 0.0;
        }
        let eased = ease_kernel(progress, self.text_move.easing);
        (PROGRESS_ONE - eased) as f32 / PROGRESS_ONE as f32
    }
}

/// The frames that hold this many ticks.
const fn whole_frames(ticks: i64) -> i64 {
    (ticks + TICKS_PER_FRAME - 1) / TICKS_PER_FRAME
}

/// A key's value as letter spacing. Validation keeps it in range.
fn spacing_value(value: i64) -> i16 {
    let value = value.clamp(LETTER_SPACING_MIN, LETTER_SPACING_MAX);
    i16::try_from(value).unwrap_or_default()
}

impl Lettering {
    pub(crate) fn validate(&self) -> Result<(), OutOfRange> {
        for text_move in [&self.entrance, &self.exit].into_iter().flatten() {
            text_move.validate()?;
        }
        for (name, frames) in [
            ("hidden_before", self.hidden_before),
            ("hidden_after", self.hidden_after),
        ] {
            if !(0..=MAX_KEY_FRAME_OFFSET).contains(&frames.0) {
                return Err(OutOfRange {
                    name,
                    min: 0,
                    max: MAX_KEY_FRAME_OFFSET,
                    actual: frames.0,
                });
            }
        }
        // Only a move can have a part that a cut hid.
        if !self.moves()
            && let Some((name, frames)) = [
                ("hidden_before", self.hidden_before),
                ("hidden_after", self.hidden_after),
            ]
            .into_iter()
            .find(|(_, frames)| !is_no_time(frames))
        {
            return Err(OutOfRange {
                name,
                min: 0,
                max: 0,
                actual: frames.0,
            });
        }
        Ok(())
    }

    const fn moves(&self) -> bool {
        self.entrance.is_some() || self.exit.is_some()
    }

    fn spacing_at(&self, at: TimeCode) -> i16 {
        let keyed = (self.spacing_curve.as_ref()).and_then(|curve| curve.value_at(at));
        keyed.map_or(self.spacing, spacing_value)
    }

    /// The tightest and the widest the letters ever stand, which the layout
    /// leaves room for. Letters set tighter than their font can take up more
    /// room, as a narrow one then lands before the one it follows.
    fn spacing_range(&self) -> (i16, i16) {
        let keys = self.spacing_curve.iter().flat_map(|curve| &curve.keyframes);
        let mut values = keys.map(|key| spacing_value(key.value));
        let Some(first) = values.next() else {
            return (self.spacing, self.spacing);
        };
        values.fold((first, first), |(low, high), value| {
            (low.min(value), high.max(value))
        })
    }

    /// The lettering with its spacing fixed as it is at one frame, and without
    /// its moves.
    fn spacing_only(&self, at: TimeCode) -> Self {
        let spacing = self.spacing_at(at);
        let (tightest, widest) = self.spacing_range();
        // Keys past the frame keep the room for the other spacings.
        let mut values = vec![spacing];
        values.extend((spacing != widest).then_some(widest));
        values.extend((tightest < spacing.min(0)).then_some(tightest));
        let spacing_curve = (values.len() > 1).then(|| {
            let keyframes = (0..).zip(values).map(|(at, value)| Keyframe {
                at: TimeCode(at),
                value: value.into(),
                interpolation: KeyframeInterpolation::Hold,
                tangent_in: 0,
                tangent_out: 0,
            });
            AutomationCurve {
                motion: None,
                keyframes: keyframes.collect(),
            }
        });
        Self {
            spacing,
            spacing_curve,
            ..Self::default()
        }
    }

    /// The last frame of the moves' own clock, for a clip this long.
    const fn last_frame(&self, duration: TimeCode) -> i64 {
        self.hidden_before
            .0
            .saturating_add(duration.0)
            .saturating_add(self.hidden_after.0)
            .saturating_sub(1)
    }

    /// The pace of the moves, as ticks played over ticks passed. They play as
    /// written when a whole frame shows the text at rest between them, and
    /// faster when that takes it. `None` in a clip too short for that too.
    const fn pace(&self, duration: TimeCode, spans: (i64, i64)) -> Option<(i64, i64)> {
        let last = self.last_frame(duration);
        if whole_frames(spans.0) + whole_frames(spans.1) <= last {
            return Some((1, 1));
        }
        let room = (last - 1).saturating_mul(TICKS_PER_FRAME);
        if room > 0 {
            Some((spans.0 + spans.1, room))
        } else {
            None
        }
    }

    /// The ticks both moves take, given each one's last rank.
    fn spans(&self, last_rank: impl Fn(&TextMove) -> i64) -> (i64, i64) {
        let span = |text_move: &Option<TextMove>| {
            text_move.map_or(0, |text_move| text_move.ticks(last_rank(&text_move)))
        };
        (span(&self.entrance), span(&self.exit))
    }

    /// The move that plays at a frame, or `None` while the text is at rest.
    fn playing(&self, at: TimeCode, duration: TimeCode, spans: (i64, i64)) -> Option<Playing<'_>> {
        let ticks = |frames: i64| i128::from(frames) * i128::from(TICKS_PER_FRAME);
        let (played, passed) = self.pace(duration, spans)?;
        let (played, passed) = (i128::from(played), i128::from(passed));
        let last = ticks(self.last_frame(duration));
        let from_start = ticks(self.hidden_before.0.saturating_add(at.0));
        // Both sides are scaled by `passed`, so nothing is rounded here.
        for (text_move, exit, elapsed, span) in [
            (&self.entrance, false, from_start, spans.0),
            (&self.exit, true, last - from_start, spans.1),
        ] {
            if let Some(text_move) = text_move
                && elapsed * played < i128::from(span) * passed
            {
                return Some(Playing {
                    text_move,
                    exit,
                    elapsed: elapsed * played,
                    scale: passed,
                });
            }
        }
        None
    }
}

/// The units of a laid-out text: one piece for each unit on each line, with
/// its place in the order and the last place anything has.
fn ranked_pieces(
    text: &str,
    lines: &[String],
    unit: TextUnit,
    order: TextOrder,
) -> (Vec<(TextPiece, i64)>, i64) {
    // Wrapping only adds or drops whitespace, so counting the other characters
    // finds each one again on its line.
    let mut unit_of = Vec::new();
    let mut add = |id: usize, part: &str| {
        let shown = part.chars().filter(|character| !character.is_whitespace());
        let before = unit_of.len();
        unit_of.extend(shown.map(|_| id));
        id + usize::from(unit_of.len() > before)
    };
    match unit {
        TextUnit::Letter => text.graphemes(true).fold(0, &mut add),
        TextUnit::Word => text.split_whitespace().fold(0, &mut add),
        TextUnit::Line => lines.iter().map(String::as_str).fold(0, &mut add),
    };
    let mut pieces: Vec<(TextPiece, i64)> = Vec::new();
    let mut units = unit_of.into_iter();
    for (line, text) in lines.iter().enumerate() {
        for (place, character) in text.chars().enumerate() {
            if character.is_whitespace() {
                continue;
            }
            let Some(id) = units.next().and_then(|id| i64::try_from(id).ok()) else {
                break;
            };
            match pieces.last_mut() {
                Some((piece, last)) if piece.line == line && *last == id => {
                    piece.characters.end = place + 1;
                }
                _ => pieces.push((
                    TextPiece {
                        line,
                        characters: place..place + 1,
                        pose: None,
                    },
                    id,
                )),
            }
        }
    }
    let last_unit = pieces.last().map_or(0, |(_, id)| *id);
    match order {
        TextOrder::Forwards => {}
        TextOrder::Backwards => {
            for (_, id) in &mut pieces {
                *id = last_unit - *id;
            }
        }
        TextOrder::FromCenter => {
            let ids: Vec<_> = pieces.iter().map(|(_, id)| *id).collect();
            let same_group = |a: &(TextPiece, i64), b: &(TextPiece, i64)| {
                unit == TextUnit::Line || a.0.line == b.0.line
            };
            for group in pieces.chunk_by_mut(same_group) {
                let end = i64::try_from(group.len()).unwrap_or(i64::MAX) - 1;
                for (place, (_, rank)) in (0..).zip(group) {
                    *rank = (2 * place - end).abs() / 2;
                }
            }
            // The rest of a word broken over lines goes with its first part.
            for place in 1..pieces.len() {
                if ids[place] == ids[place - 1] {
                    pieces[place].1 = pieces[place - 1].1;
                }
            }
        }
    }
    let last_rank = pieces.iter().map(|(_, rank)| *rank).max().unwrap_or(0);
    (pieces, last_rank)
}

impl Title {
    /// The most places a move's order can have in a picture of any size. The
    /// lines of a wrapped caption are only known once it is laid out, so each
    /// letter counts for one. What an edit stores is decided with this.
    fn rank_bound(&self, text_move: &TextMove) -> i64 {
        let letters = || self.text.graphemes(true).filter(|g| !g.trim().is_empty());
        let units = match text_move.unit {
            TextUnit::Word => self.word_count(),
            TextUnit::Line if self.caption_preset.is_none() => {
                let lines = self.text.split('\n');
                lines.filter(|line| !line.trim().is_empty()).count()
            }
            TextUnit::Letter | TextUnit::Line => letters().count(),
        };
        let last = i64::try_from(units.max(1)).unwrap_or(i64::MAX) - 1;
        match text_move.order {
            TextOrder::FromCenter => last / 2,
            TextOrder::Forwards | TextOrder::Backwards => last,
        }
    }

    /// The lettering as it stands at one clip-local frame, or `None` when
    /// nothing sets this frame apart from a plain title.
    ///
    /// Moves under way are left as the one-frame piece that a cut on both
    /// sides of the frame would make.
    pub(crate) fn lettering_at(&self, at: TimeCode, duration: TimeCode) -> Option<Box<Lettering>> {
        let lettering = self.lettering.as_deref()?;
        let mut still = lettering.spacing_only(at);
        let at = TimeCode(at.0.clamp(0, duration.0.saturating_sub(1).max(0)));
        if self.under_way(lettering, at, duration) {
            still.entrance = lettering.entrance;
            still.exit = lettering.exit;
            still.hidden_before = TimeCode(lettering.hidden_before.0.saturating_add(at.0));
            still.hidden_after = TimeCode(
                (lettering.hidden_after.0)
                    .saturating_add(duration.0)
                    .saturating_sub(at.0 + 1),
            );
        }
        self.keep_layout(still)
    }

    // Even when a cut removes both moves, the still caption must wrap exactly
    // where it did during the move. Only multi-character letters can differ.
    fn keep_layout(&self, lettering: Lettering) -> Option<Box<Lettering>> {
        kept(lettering).or_else(|| {
            (self.caption_preset.is_some()
                && self
                    .text
                    .graphemes(true)
                    .any(|g| g.chars().nth(1).is_some()))
            .then(Box::default)
        })
    }

    /// Whether a move may be playing in a picture of some size. Moves that were
    /// sped up to fit only rest where they meet, which depends on how the lines
    /// were wrapped. [`Title::settled`] knows for one size.
    fn under_way(&self, lettering: &Lettering, at: TimeCode, duration: TimeCode) -> bool {
        if !lettering.moves() || self.text.trim().is_empty() {
            return false;
        }
        let spans = lettering.spans(|text_move| self.rank_bound(text_move));
        match lettering.pace(duration, spans) {
            None => false,
            Some((1, 1)) => lettering.playing(at, duration, spans).is_some(),
            Some(_) => true,
        }
    }

    /// Where each part of a laid-out text is, or `None` when all of it is in
    /// its place. Reads the title as one frame, so evaluate it first.
    #[must_use]
    pub fn text_pieces(&self, lines: &[String]) -> Option<Vec<TextPiece>> {
        let moves = self.lettering.as_deref()?;
        let ranked = |text_move: &TextMove| {
            ranked_pieces(&self.text, lines, text_move.unit, text_move.order)
        };
        let spans = moves.spans(|text_move| ranked(text_move).1);
        let playing = moves.playing(TimeCode::ZERO, TimeCode(1), spans)?;
        let (pieces, last_rank) = ranked(playing.text_move);
        let offsets = playing.text_move.offsets;
        Some(
            pieces
                .into_iter()
                .map(|(piece, rank)| TextPiece {
                    pose: offsets.pose(playing.remaining(rank, last_rank)),
                    ..piece
                })
                .collect(),
        )
    }

    /// This one-frame title without the moves that have ended once it is laid
    /// out at a size. Every still frame is then the same title.
    #[must_use]
    pub fn settled(mut self, resolution: (u32, u32)) -> Self {
        if self.lettering.as_deref().is_some_and(Lettering::moves)
            && title_layout(&self, resolution)
                .is_some_and(|layout| self.text_pieces(&layout.lines).is_none())
        {
            let mut still = self.lettering.take().unwrap_or_default();
            still.entrance = None;
            still.exit = None;
            self.lettering = self.keep_layout(*still);
        }
        self
    }

    /// The clip-local frames where no move plays in a picture of this size,
    /// from the first to the last. `None` when the moves leave no such stretch.
    #[must_use]
    pub fn text_at_rest(
        &self,
        duration: TimeCode,
        resolution: (u32, u32),
    ) -> Option<RangeInclusive<i64>> {
        let moves = self.lettering.as_deref().is_some_and(Lettering::moves);
        let layout = (moves && !self.text.trim().is_empty())
            .then(|| title_layout(self, resolution))
            .flatten();
        self.lines_at_rest(duration, layout.as_ref().map(|layout| &*layout.lines))
    }

    /// [`Title::text_at_rest`] for text that is already laid out on `lines`.
    /// Without them, the moves take the longest they can in any picture.
    #[must_use]
    pub fn lines_at_rest(
        &self,
        duration: TimeCode,
        lines: Option<&[String]>,
    ) -> Option<RangeInclusive<i64>> {
        let last = duration.0.saturating_sub(1);
        let Some(moves) = self
            .lettering
            .as_deref()
            .filter(|held| held.moves() && !self.text.trim().is_empty())
        else {
            return Some(0..=last);
        };
        let spans = moves.spans(|text_move| match lines {
            Some(lines) => ranked_pieces(&self.text, lines, text_move.unit, text_move.order).1,
            None => self.rank_bound(text_move),
        });
        match moves.pace(duration, spans) {
            None => Some(0..=last),
            Some((1, 1)) => {
                let clock = moves.last_frame(duration);
                let from = (whole_frames(spans.0) - moves.hidden_before.0).max(0);
                let to = (clock - moves.hidden_before.0 - whole_frames(spans.1)).min(last);
                (from <= to).then_some(from..=to)
            }
            Some(_) => None,
        }
    }

    /// Keep the moves on their frames after a cut takes `before` and `after`
    /// frames off a clip that was `duration` long, and drop a move that the
    /// cut took away whole.
    pub(crate) fn cut_moves(&mut self, before: TimeCode, after: TimeCode, duration: TimeCode) {
        let Some(moves) = self.lettering.as_deref_mut().filter(|held| held.moves()) else {
            return;
        };
        let mut moves = std::mem::take(moves);
        let add = |hidden: TimeCode, more: TimeCode| {
            TimeCode(hidden.0.saturating_add(more.0).min(MAX_KEY_FRAME_OFFSET))
        };
        moves.hidden_before = add(moves.hidden_before, before);
        moves.hidden_after = add(moves.hidden_after, after);
        let left = TimeCode(duration.0 - before.0 - after.0);
        let spans = moves.spans(|text_move| self.rank_bound(text_move));
        let (entrance, exit) = (whole_frames(spans.0), whole_frames(spans.1));
        // Moves that were sped up to fit need each other to keep their pace.
        if moves.pace(left, spans) == Some((1, 1)) {
            if moves.hidden_before.0 >= entrance {
                moves.entrance = None;
            }
            if moves.hidden_after.0 >= exit {
                moves.exit = None;
            }
            let fits = |frames: i64, hidden: TimeCode| frames < left.0 + hidden.0;
            if moves.entrance.is_none() && (moves.exit.is_none() || fits(exit, moves.hidden_after))
            {
                moves.hidden_before = TimeCode::ZERO;
            }
            if moves.exit.is_none()
                && (moves.entrance.is_none() || fits(entrance, moves.hidden_before))
            {
                moves.hidden_after = TimeCode::ZERO;
            }
        }
        self.lettering = self.keep_layout(moves);
    }

    /// Start the entrance or the exit afresh after an edit moved that end of
    /// the clip, now `duration` long: no cut hides any of it. When the moves no
    /// longer fit with what is hidden at the other end, that comes back too.
    pub(crate) fn renew_moves(&mut self, start: bool, end: bool, duration: TimeCode) {
        let Some(mut moves) = self.lettering.take() else {
            return;
        };
        if start || (end && moves.entrance.is_none()) {
            moves.hidden_before = TimeCode::ZERO;
        }
        if end || (start && moves.exit.is_none()) {
            moves.hidden_after = TimeCode::ZERO;
        }
        if (start || end) && (moves.hidden_before.0 > 0 || moves.hidden_after.0 > 0) {
            // A cut can hide more than the remaining move at that end.
            // Those extra frames are not available to a new move.
            let (entrance, exit) = moves.spans(|text_move| self.rank_bound(text_move));
            let visible = |ticks, hidden: TimeCode| (whole_frames(ticks) - hidden.0).max(0);
            if visible(entrance, moves.hidden_before) + visible(exit, moves.hidden_after)
                >= duration.0
            {
                moves.hidden_before = TimeCode::ZERO;
                moves.hidden_after = TimeCode::ZERO;
            }
        }
        self.lettering = self.keep_layout(*moves);
    }

    /// Change the lettering, and drop it once it says nothing.
    pub(crate) fn set_lettering(&mut self, change: impl FnOnce(&mut Lettering)) {
        let before = self.lettering.take();
        // A cut may have kept just the caption's wrapping. Setting a control
        // to its current value must leave that layout intact.
        let layout_only = before.as_deref() == Some(&Lettering::default());
        let mut lettering = before.map_or_else(Lettering::default, |held| *held);
        change(&mut lettering);
        self.lettering = if layout_only {
            self.keep_layout(lettering)
        } else {
            kept(lettering)
        };
    }

    /// Letter spacing at one clip-local frame.
    #[must_use]
    pub fn letter_spacing_at(&self, at: TimeCode) -> i16 {
        (self.lettering.as_ref()).map_or(0, |lettering| lettering.spacing_at(at))
    }

    /// The tightest and the widest letter spacing of any frame.
    pub(crate) fn letter_spacing_range(&self) -> (i16, i16) {
        (self.lettering.as_ref()).map_or((0, 0), |lettering| lettering.spacing_range())
    }

    /// Replace one move. It plays whole from its own end of the clip, whatever
    /// an earlier cut had left of the one before it.
    pub(crate) fn set_move(&mut self, exit: bool, text_move: Option<TextMove>, duration: TimeCode) {
        if text_move.is_none()
            && self.lettering.as_deref().is_none_or(|moves| {
                if exit {
                    moves.exit.is_none()
                } else {
                    moves.entrance.is_none()
                }
            })
        {
            return;
        }
        self.set_lettering(|lettering| {
            if exit {
                lettering.exit = text_move;
            } else {
                lettering.entrance = text_move;
            }
        });
        self.renew_moves(!exit, exit, duration);
    }
}

/// Lettering worth storing. Without moves nothing of them can be hidden.
fn kept(mut lettering: Lettering) -> Option<Box<Lettering>> {
    if !lettering.moves() {
        lettering.hidden_before = TimeCode::ZERO;
        lettering.hidden_after = TimeCode::ZERO;
    }
    (lettering != Lettering::default()).then(|| Box::new(lettering))
}

impl TextOffsets {
    /// The far side of the place a unit passes through.
    const fn onwards(self) -> Self {
        Self {
            x_hundredths: -self.x_hundredths,
            y_hundredths: -self.y_hundredths,
            rotation_centidegrees: -self.rotation_centidegrees,
            ..self
        }
    }

    /// The offsets with this much of the way left to go.
    #[allow(clippy::cast_precision_loss)]
    fn pose(self, remaining: f32) -> Option<TextPose> {
        if remaining <= 0.0 {
            return None;
        }
        let share = |value: i32| value as f32 / 100.0 * remaining;
        Some(TextPose {
            x: share(self.x_hundredths),
            y: share(self.y_hundredths),
            scale: 1.0 + share(self.scale_percent - 100),
            rotation: share(self.rotation_centidegrees).to_radians(),
            opacity: 1.0 + share(self.opacity_percent - 100),
            spread: share(self.spread_percent),
        })
    }
}

/// Ready-made moves. A title keeps the values, not the preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextMovePreset {
    Rise,
    Fade,
    Scale,
    Spread,
    Slide,
    Tumble,
    Type,
}

impl TextMovePreset {
    pub const ALL: [Self; 7] = [
        Self::Rise,
        Self::Fade,
        Self::Scale,
        Self::Spread,
        Self::Slide,
        Self::Tumble,
        Self::Type,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Rise => "Rise",
            Self::Fade => "Fade",
            Self::Scale => "Scale",
            Self::Spread => "Spread",
            Self::Slide => "Slide",
            Self::Tumble => "Tumble",
            Self::Type => "Type",
        }
    }

    /// The preset as an entrance, at a project's frame rate.
    #[must_use]
    pub fn entrance(self, fps: Rational) -> TextMove {
        let (unit, delay, length) = match self {
            Self::Rise => (TextUnit::Letter, 32, 700),
            Self::Fade => (TextUnit::Letter, 40, 600),
            Self::Scale => (TextUnit::Letter, 35, 600),
            Self::Spread => (TextUnit::Letter, 0, 1_100),
            Self::Slide => (TextUnit::Word, 90, 750),
            Self::Tumble => (TextUnit::Letter, 35, 750),
            Self::Type => (TextUnit::Letter, 55, 1),
        };
        // `scale` hundredths of a frame in this many milliseconds, rounded.
        let frames = |milliseconds: u64, scale: u64| {
            let rate = u64::from(fps.numerator());
            let per_frame = u64::from(fps.denominator()).max(1) * 1_000;
            i32::try_from((milliseconds * rate * scale + per_frame / 2) / per_frame)
                .unwrap_or(10_000)
                .min(10_000)
        };
        let (offsets, easing) = self.look();
        TextMove {
            unit,
            order: TextOrder::Forwards,
            delay_hundredths: frames(delay, 100),
            length_frames: frames(length, 1).max(1),
            offsets,
            easing,
        }
    }

    /// The preset as an exit, which carries on the way the entrance came.
    #[must_use]
    pub fn exit(self, fps: Rational) -> TextMove {
        let entrance = self.entrance(fps);
        TextMove {
            offsets: entrance.offsets.onwards(),
            ..entrance
        }
    }

    /// The preset an entrance or an exit still looks like, whatever its unit,
    /// order and pace.
    #[must_use]
    pub fn of(text_move: &TextMove) -> Option<Self> {
        Self::ALL.into_iter().find(|preset| {
            let (offsets, easing) = preset.look();
            easing == text_move.easing && [offsets, offsets.onwards()].contains(&text_move.offsets)
        })
    }

    fn look(self) -> (TextOffsets, KeyframeInterpolation) {
        // Most of the way in the first third, then a long, soft landing.
        let soft = KeyframeInterpolation::Bezier {
            x1: 41,
            y1: 255,
            x2: 92,
            y2: 255,
        };
        // Slower to set off, for a change that is seen from its start.
        let gentle = KeyframeInterpolation::Bezier {
            x1: 64,
            y1: 140,
            x2: 90,
            y2: 255,
        };
        let hidden = TextOffsets {
            opacity_percent: 0,
            ..TextOffsets::REST
        };
        let offsets = match self {
            Self::Rise => TextOffsets {
                y_hundredths: 70,
                ..hidden
            },
            Self::Fade | Self::Type => hidden,
            Self::Scale => TextOffsets {
                scale_percent: 40,
                ..hidden
            },
            Self::Spread => TextOffsets {
                spread_percent: 45,
                ..hidden
            },
            Self::Slide => TextOffsets {
                x_hundredths: 90,
                ..hidden
            },
            Self::Tumble => TextOffsets {
                y_hundredths: -60,
                rotation_centidegrees: -3_500,
                ..hidden
            },
        };
        let easing = match self {
            Self::Type => KeyframeInterpolation::Hold,
            Self::Fade => gentle,
            _ => soft,
        };
        (offsets, easing)
    }
}
