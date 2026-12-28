//! Finding new words that run into another title before a copy is placed.
//!
//! This compares text boxes on the first still frame, and then on the frames
//! where something moves. It draws no pixels, so two boxes can overlap where no
//! letters touch. Each text is laid out once, however many frames there are.

use std::{borrow::Cow, collections::BTreeSet, ops::Range};

use kinewright_core::{
    Clip, ClipContent, ClipId, CompositeShot, Document, Parents, TITLE_MAX_WORDS, TemplateFields,
    TimeCode, Title, TitlePixelBounds, title_layout,
};
use kinewright_media::{OverlayGeometry, project_text_boxes, review_layer_reshapes_below_at};

use super::{Changes, Field, Part, layers, timing};

/// How many layers and effects the check of the moving frames may work out. A
/// graphic with more movement than that is checked at even steps.
const MOVING_WORK_MAX: usize = 16_384;
/// The fewest frames that check covers, however many layers there are.
const MOVING_FRAMES_MIN: usize = 24;
/// Looking through this many keys takes about as long as one effect.
const KEYS_PER_EFFECT: usize = 256;

/// Two titles whose text boxes overlap more with a copy's new words than with
/// the original ones on the same frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextOverlap {
    /// The two layers in the original shot, with the lower ID first.
    pub first: ClipId,
    pub second: ClipId,
    /// The name of the template field, or "Layer N" for any other title.
    pub first_label: String,
    pub second_label: String,
    /// The frame of the copy to look at. This is the first still frame, or the
    /// moment the overlap shows most when the two are clear of it by then.
    pub at: TimeCode,
}

/// A title with its original text and with the new text.
struct Words<'a> {
    clip: &'a Clip,
    /// Its place among all the layers, from the bottom up.
    layer: usize,
    original: &'a Title,
    /// The same as `original` when the copy keeps the words.
    edited: Cow<'a, Title>,
    /// Where each text is laid out. Empty without any words.
    before: TitlePixelBounds,
    after: TitlePixelBounds,
    /// The layer frames where every letter of both texts is in its place, or
    /// `None` when there are none.
    rest: Option<Range<i64>>,
    widest_spacing: Option<i64>,
}

/// Where the words are on one frame. A box is empty when it cannot be seen.
#[derive(Clone, Copy)]
struct Seen {
    before: TitlePixelBounds,
    after: TitlePixelBounds,
    /// From 0 to 255.
    opacity: i64,
}

/// The layers of the copy, which still have their IDs from the source shot.
struct Layers<'a> {
    copy: &'a CompositeShot,
    parents: Parents<'a>,
    /// Layers that may move or crop the picture below them, with their places.
    reshaping: Vec<(usize, &'a Clip)>,
}

/// Pairs on the first still frame come first, then those that are clear of each
/// other by then and meet on the way in or out. Each part is in ID order.
///
/// A length change already found the first still frame with the new words.
/// Otherwise find it only when some new words take up more room.
pub(super) fn text_overlaps(
    document: &Document,
    copy: &CompositeShot,
    changes: &Changes<'_>,
    still_start: Option<TimeCode>,
) -> Vec<TextOverlap> {
    let placed = |edited: bool| {
        (layers(copy).enumerate())
            .filter(move |(_, clip)| has_new_words(clip, changes) == edited)
            .filter_map(|(layer, clip)| Words::new(layer, clip, copy.resolution, changes))
    };
    let mut titles: Vec<_> = placed(true).collect();
    // Two titles that take up no more room than before never overlap more.
    if !titles.iter().any(Words::grows) {
        return Vec::new();
    }
    titles.extend(placed(false));
    titles.sort_unstable_by_key(|words| words.clip.id);
    let mut pairs = Vec::new();
    for (first, words) in titles.iter().enumerate() {
        for (second, other) in titles.iter().enumerate().skip(first + 1) {
            if words.grows() || other.grows() {
                pairs.push((first, second));
            }
        }
    }
    if pairs.is_empty() {
        return Vec::new();
    }

    let shot = Layers::new(document, copy);
    let mut found = Vec::new();
    let still = still_start.or_else(|| {
        let still = timing::still_part(copy, changes).ok()?;
        Some(TimeCode(still.start))
    });
    if let Some(at) = still {
        let seen = shot.seen_at(at, &titles, |_| true);
        pairs.retain(|&(first, second)| {
            let overlaps = extra_pixels(seen[first], seen[second]) > 0;
            if overlaps {
                found.push((first, second, at));
            }
            !overlaps
        });
    }
    found.extend(shot.moving_overlaps(&titles, &pairs));
    found
        .into_iter()
        .map(|(first, second, at)| {
            let [first, second] = [first, second].map(|index| titles[index].clip.id);
            TextOverlap {
                first,
                second,
                first_label: label(copy, first),
                second_label: label(copy, second),
                at,
            }
        })
        .collect()
}

impl<'a> Words<'a> {
    /// `None` for a layer without text, or with text that has no layout.
    fn new(layer: usize, clip: &'a Clip, size: (u32, u32), changes: &Changes<'_>) -> Option<Self> {
        let original = clip.content.title()?;
        let edited = timing::titled(clip, changes.get(&Part::own(clip.id)).copied())?;
        let length = TimeCode(clip.source_range.end.0 - clip.source_range.start.0);
        // A centre-out entrance starts afresh on each line. Only captions
        // need font layout to tell us where those lines break.
        if edited.caption_preset.is_none() && edited.lettering.is_some() {
            let lines: Vec<_> = edited.text.split('\n').map(str::to_owned).collect();
            edited.lines_at_rest(length, Some(&lines))?;
        }
        let (before, first) = laid_out(original, length, size)?;
        let (after, second) = match &edited {
            Cow::Borrowed(_) => (before, first.clone()),
            Cow::Owned(title) => laid_out(title, length, size)?,
        };
        let rest = first
            .zip(second)
            .map(|(a, b)| a.start.max(b.start)..a.end.min(b.end))
            .filter(|both| !both.is_empty());
        Some(Self {
            clip,
            layer,
            original,
            edited,
            before,
            after,
            rest,
            widest_spacing: original
                .lettering
                .as_ref()
                .and_then(|lettering| lettering.spacing_curve.as_ref())
                .and_then(|curve| curve.keyframes.iter().map(|key| key.value).max()),
        })
    }

    /// Whether the new words reach anywhere that the original ones do not.
    fn grows(&self) -> bool {
        !is_empty(self.after) && !self.before.contains(self.after)
    }

    /// Whether both texts fill their boxes at a frame of the layer: every word
    /// shows, and the letters take all the room that is kept for them.
    fn fills_box(&self, local: TimeCode) -> bool {
        self.original.words_shown_at(local) == TITLE_MAX_WORDS
            && self.edited.words_shown_at(local) == TITLE_MAX_WORDS
            && self
                .widest_spacing
                .is_none_or(|widest| i64::from(self.original.letter_spacing_at(local)) >= widest)
    }
}

impl<'a> Layers<'a> {
    fn new(document: &'a Document, copy: &'a CompositeShot) -> Self {
        Self {
            copy,
            parents: Parents::of(document.stored_timeline(copy), layers(copy)),
            reshaping: (layers(copy).enumerate())
                .filter(|(_, clip)| {
                    clip.transition_in.is_some() || matches!(clip.content, ClipContent::Adjustment)
                })
                .collect(),
        }
    }

    /// Where the words of each title that is `wanted` are at frame `at`, or
    /// `None` when that cannot be worked out.
    fn seen_at(
        &self,
        at: TimeCode,
        titles: &[Words<'_>],
        wanted: impl Fn(usize) -> bool,
    ) -> Vec<Option<Seen>> {
        // A layer that moves or crops the picture takes every title below it
        // somewhere this cannot follow.
        let lowest = (self.reshaping.iter().rev())
            .find(|(_, clip)| {
                is_shown(clip, at) && review_layer_reshapes_below_at(&self.parents, clip, at)
            })
            .map_or(0, |(layer, _)| *layer);
        let seen = |(index, words): (usize, &Words<'_>)| {
            if words.layer < lowest || !is_shown(words.clip, at) || !wanted(index) {
                return None;
            }
            let boxes = [words.before, words.after];
            let (opacity, boxes) = project_text_boxes(&self.parents, words.clip, at, boxes).ok()?;
            let area = |projected| match projected {
                OverlayGeometry::Hidden => Some(TitlePixelBounds::default()),
                OverlayGeometry::Unresolved => None,
                OverlayGeometry::Visible(area) => Some(area),
            };
            #[allow(clippy::cast_possible_truncation, reason = "at most 255")]
            Some(Seen {
                before: area(boxes[0])?,
                after: area(boxes[1])?,
                opacity: (opacity.clamp(0.0, 1.0) * 255.0).round() as i64,
            })
        };
        titles.iter().enumerate().map(seen).collect()
    }

    /// The pairs that overlap more on any frame that is checked, each at the
    /// frame where the extra overlap is largest and least transparent.
    ///
    /// A title is left out where its box says little about what shows: while its
    /// words or letters arrive one after another, and with a track matte.
    fn moving_overlaps(
        &self,
        titles: &[Words<'_>],
        pairs: &[(usize, usize)],
    ) -> Vec<(usize, usize, TimeCode)> {
        let mut paired = vec![false; titles.len()];
        for &(first, second) in pairs {
            (paired[first], paired[second]) = (true, true);
        }
        let rests: Vec<_> = (titles.iter().zip(paired))
            .map(|(words, paired)| {
                let followed = paired && !self.has_matte(words.clip);
                words.rest.clone().filter(|_| followed)
            })
            .collect();
        let mut pairs: Vec<_> = pairs
            .iter()
            .filter(|(first, second)| rests[*first].is_some() && rests[*second].is_some())
            .map(|&(first, second)| (first, second, 0, TimeCode::ZERO))
            .collect();
        if pairs.is_empty() {
            return Vec::new();
        }

        let drawn: Vec<_> = (titles.iter().zip(&rests))
            .filter_map(|(words, rest)| Some((words.clip, rest.clone()?)))
            .chain((self.reshaping.iter()).map(|(_, clip)| (*clip, 0..i64::MAX)))
            .collect();
        let parents = || (drawn.iter()).flat_map(|(clip, _)| self.parents.above(clip));
        // A shared parent contributes its motion spans once. Projecting the
        // children still evaluates that transform for each child below.
        let mut visited = BTreeSet::new();
        let carriers = parents().filter(|clip| visited.insert(clip.id));
        let frames = timing::changing_frames(self.copy, drawn.iter().cloned(), carriers);
        let Ok(frames) = frames else {
            return Vec::new();
        };
        let cost: usize = (drawn.iter().map(|(clip, _)| *clip))
            .chain(parents())
            .map(work)
            .sum();
        let limit = (MOVING_WORK_MAX / cost.max(1)).max(MOVING_FRAMES_MIN);
        for at in samples(&frames, limit).map(TimeCode) {
            let seen = self.seen_at(at, titles, |index| {
                let words = &titles[index];
                let local = TimeCode(at.0 - words.clip.timeline_start.0);
                rests[index]
                    .as_ref()
                    .is_some_and(|rest| rest.contains(&local.0))
                    && words.fills_box(local)
            });
            for (first, second, most, frame) in &mut pairs {
                let (first, second) = (seen[*first], seen[*second]);
                let faintest = |a: Seen, b: Seen| a.opacity.min(b.opacity);
                let visible = first.zip(second).map_or(0, |(a, b)| faintest(a, b));
                let shows = extra_pixels(first, second) * visible;
                if shows > *most {
                    (*most, *frame) = (shows, at);
                }
            }
        }
        pairs.retain(|(_, _, most, _)| *most > 0);
        (pairs.into_iter())
            .map(|(first, second, _, at)| (first, second, at))
            .collect()
    }

    /// Whether a track matte cuts the layer, or the layer is part of one.
    fn has_matte(&self, clip: &Clip) -> bool {
        let timeline = self.parents.timeline();
        clip.track_matte.is_some()
            || (timeline.tracks.iter())
                .find(|track| track.clips.iter().any(|other| other.id == clip.id))
                .is_some_and(|track| timeline.matte_users(track.id).next().is_some())
    }
}

/// How much it takes to place one layer on one frame, in effects.
fn work(clip: &Clip) -> usize {
    let keys: usize = timing::curves(clip)
        .map(|curve| curve.keyframes.len())
        .sum();
    1 + clip.effects.len() + keys / KEYS_PER_EFFECT
}

/// Keep room for motion, and use any spare samples for additional stops.
pub(super) fn samples(frames: &timing::Frames, limit: usize) -> impl Iterator<Item = i64> {
    // A stretch without changes lasts, so those frames go first.
    let in_motion: i64 = frames
        .moving
        .iter()
        .map(|piece| piece.end - piece.start)
        .sum();
    let reserved = usize::try_from(in_motion)
        .unwrap_or(usize::MAX)
        .min(limit.div_ceil(2));
    let still = evenly(&frames.still, limit - reserved);
    let moving = evenly(&frames.moving, limit - still.len());
    still.into_iter().chain(moving)
}

/// Every frame in `ranges`, or `limit` of them at even steps.
pub(super) fn evenly(ranges: &[Range<i64>], limit: usize) -> Vec<i64> {
    let total: i64 = ranges.iter().map(|range| range.end - range.start).sum();
    let count = total.min(i64::try_from(limit).unwrap_or(i64::MAX));
    let mut ranges = ranges.iter();
    let (mut range, mut passed) = (0..0, 0);
    (0..count)
        .map(|step| {
            let place = i128::from(step) * i128::from(total) / i128::from(count);
            let place = i64::try_from(place).unwrap_or(i64::MAX);
            while place - passed >= range.end - range.start {
                passed += range.end - range.start;
                range = ranges.next().cloned().unwrap_or(0..i64::MAX);
            }
            range.start + place - passed
        })
        .collect()
}

fn has_new_words(clip: &Clip, changes: &Changes<'_>) -> bool {
    match (clip.content.title(), changes.get(&Part::own(clip.id))) {
        (Some(title), Some(Field::Text { value, .. })) => title.text.as_ref() != value,
        _ => false,
    }
}

fn is_shown(clip: &Clip, at: TimeCode) -> bool {
    let local = at.0 - clip.timeline_start.0;
    let length = clip.source_range.end.0 - clip.source_range.start.0;
    (0..length).contains(&local) && clip.is_enabled_at(TimeCode(local))
}

/// Where the text goes before anything moves the title, and the layer frames
/// where all its letters are there.
///
/// All the words count, even where an original that appears word by word still
/// waits for some. An overlap in the finished design is not a new one.
fn laid_out(
    title: &Title,
    length: TimeCode,
    size: (u32, u32),
) -> Option<(TitlePixelBounds, Option<Range<i64>>)> {
    let (area, lines) = if title.word_count() == 0 {
        (TitlePixelBounds::default(), Vec::new())
    } else {
        let layout = title_layout(title, size)?;
        (layout.text_bounds, layout.lines)
    };
    let rest = title.lines_at_rest(length, Some(&lines));
    Some((area, rest.map(|rest| *rest.start()..*rest.end() + 1)))
}

const fn is_empty(area: TitlePixelBounds) -> bool {
    area.left >= area.right || area.top >= area.bottom
}

/// How many more pixels two titles share with the new words, if any.
fn extra_pixels(first: Option<Seen>, second: Option<Seen>) -> i64 {
    first.zip(second).map_or(0, |(first, second)| {
        let after = shared_pixels(first.after, second.after);
        (after - shared_pixels(first.before, second.before)).max(0)
    })
}

fn shared_pixels(a: TitlePixelBounds, b: TitlePixelBounds) -> i64 {
    let width = a.right.min(b.right) - a.left.max(b.left);
    let height = a.bottom.min(b.bottom) - a.top.max(b.top);
    i64::from(width.max(0)) * i64::from(height.max(0))
}

fn label(shot: &CompositeShot, clip: ClipId) -> String {
    match &shot.template_fields {
        TemplateFields::Selected(selected) => selected
            .iter()
            .find(|field| field.clip == clip)
            .map(|field| field.name.clone()),
        TemplateFields::All => None,
    }
    .unwrap_or_else(|| format!("Layer {clip}"))
}
