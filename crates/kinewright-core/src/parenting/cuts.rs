//! Which clips are parts of one that was cut, and who takes over from a part
//! that goes.
//!
//! There is one rule: the next clip on the track is a part of the same clip
//! when it starts where this one ends, on the timeline and in its source, and
//! the two move alike. Two clips that only look the same are never parts of
//! one, and neither are parts that were moved apart.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::PARENT_DEPTH_MAX;
use crate::composite::Timeline;
use crate::operation::find_clip;
use crate::{AutomationCurve, Clip, ClipId, Document, Effect, TimeCode, TrackKind};

/// The clips with a picture on one timeline, found by id once for many
/// questions.
pub(super) struct Index<'a> {
    pub(super) timeline: Timeline<'a>,
    /// With the place of the track each is on.
    clips: OnceCell<HashMap<ClipId, (usize, &'a Clip)>>,
}

impl<'a> Index<'a> {
    pub(super) const fn of(timeline: Timeline<'a>) -> Self {
        Self {
            timeline,
            clips: OnceCell::new(),
        }
    }

    pub(super) fn place(&self, clip: ClipId) -> Option<(usize, &'a Clip)> {
        let clips = self.clips.get_or_init(|| {
            (self.timeline.tracks.iter().enumerate())
                .filter(|(_, track)| track.kind == TrackKind::Video)
                .flat_map(|(place, track)| track.clips.iter().map(move |clip| (place, clip)))
                .map(|(place, clip)| (clip.id, (place, clip)))
                .collect()
        });
        clips.get(&clip).copied()
    }

    pub(super) fn clip(&self, clip: ClipId) -> Option<&'a Clip> {
        Some(self.place(clip)?.1)
    }

    pub(super) fn end(&self, clip: &Clip) -> Option<TimeCode> {
        let length = self.timeline.clip_duration(clip).ok()?;
        clip.timeline_start.checked_add(length)
    }

    /// Whether `right` is the part of the same clip that comes after `left`.
    pub(super) fn is_next_part(&self, left: &Clip, right: &Clip) -> bool {
        if self.end(left) != Some(right.timeline_start) || !shows_the_same(left, right) {
            return false;
        }
        // Reverses meet in the other direction and freezes repeat a frame.
        // A split keeps the whole curve on both parts, shifted to each start.
        let continuous = match (left.time_remap.as_deref(), right.time_remap.as_deref()) {
            (None, None) => left.source_range.end == right.source_range.start,
            (Some(a), Some(b)) => ramp_offset(a, b) == Some(a.duration.0),
            _ => false,
        };
        continuous && self.moves_alike(left, right, PARENT_DEPTH_MAX)
    }

    /// The clips of a track in time order, those that are parts of one clip
    /// together. The clips in `pasted` are part of nothing.
    pub(super) fn runs(&self, track: usize, pasted: &HashSet<ClipId>) -> Vec<Vec<&'a Clip>> {
        let mut runs: Vec<Vec<&Clip>> = Vec::new();
        for clip in &self.timeline.tracks[track].clips {
            if pasted.contains(&clip.id) {
                continue;
            }
            match runs.last_mut() {
                Some(run) if (run.last()).is_some_and(|last| self.is_next_part(last, clip)) => {
                    run.push(clip);
                }
                _ => runs.push(vec![clip]),
            }
        }
        runs
    }

    /// Whether two clips do the same to what follows them, at every frame of
    /// the timeline.
    fn moves_alike(&self, a: &Clip, b: &Clip, depth: usize) -> bool {
        let offset = |clip: &Clip| clip.parent.as_deref().map(|link| link.offset);
        offset(a) == offset(b)
            && same_motion(
                (&a.effects, a.timeline_start.0),
                (&b.effects, b.timeline_start.0),
            )
            && match (a.parent_clip(), b.parent_clip()) {
                (None, None) => true,
                (Some(a), Some(b)) if a == b => true,
                (Some(a), Some(b)) if depth > 0 => (self.clip(a).zip(self.clip(b)))
                    .is_some_and(|(a, b)| self.moves_alike(a, b, depth - 1)),
                _ => false,
            }
    }
}

/// Trims shift the entire speed curve, even points outside the clip.
/// The same source frames can occur more than once, but this offset in
/// timeline frames is unique as every valid curve has at least one key.
pub(super) fn ramp_offset(whole: &crate::TimeRemap, part: &crate::TimeRemap) -> Option<i64> {
    if whole.sampling != part.sampling || whole.fractions != part.fractions {
        return None;
    }
    let (a, b) = (&whole.curve.keyframes, &part.curve.keyframes);
    let shift = a.first()?.at.0 - b.first()?.at.0;
    let matches = a.len() == b.len()
        && a.iter().zip(b).all(|(old, new)| {
            crate::Keyframe {
                at: TimeCode(old.at.0 - shift),
                ..*old
            } == *new
        });
    matches.then_some(shift)
}

/// Whether two clips show the same thing at the same speed, as two parts of one
/// do.
pub(super) fn shows_the_same(a: &Clip, b: &Clip) -> bool {
    a.asset == b.asset
        && a.speed_percent == b.speed_percent
        && a.content.is_alike_but_for_a_cut(&b.content)
}

/// The transforms of a clip, which are all that its layers inherit.
pub(super) fn transforms(effects: &[Effect]) -> impl Iterator<Item = &Effect> {
    effects.iter().filter(|effect| effect.name == "transform")
}

/// Whether the transforms in two lists of effects do the same at every frame.
/// Each list comes with the frame its keys count from.
pub(super) fn same_motion(a: (&[Effect], i64), b: (&[Effect], i64)) -> bool {
    let same_curve = |one: &AutomationCurve, two: &AutomationCurve| {
        one.keyframes.len() == two.keyframes.len()
            && (one.keyframes.iter().zip(&two.keyframes)).all(|(one, two)| {
                one.at.0.saturating_add(a.1) == two.at.0.saturating_add(b.1)
                    && one.value == two.value
                    && one.interpolation == two.interpolation
            })
            // One key holds its value wherever it is.
            || matches!(
                (one.keyframes.as_slice(), two.keyframes.as_slice()),
                ([one], [two]) if one.value == two.value
            )
    };
    same_transforms(a.0, b.0, same_curve)
}

/// Whether two lists of effects hold the same transforms, with `same_curve` to
/// say it of their curves.
pub(super) fn same_transforms(
    a: &[Effect],
    b: &[Effect],
    same_curve: impl Fn(&AutomationCurve, &AutomationCurve) -> bool,
) -> bool {
    transforms(a).count() == transforms(b).count()
        && transforms(a).zip(transforms(b)).all(|(a, b)| {
            a.enabled == b.enabled
                && a.parameters == b.parameters
                && a.keyframes.keys().eq(b.keyframes.keys())
                && (a.keyframes.values().zip(b.keyframes.values())).all(|(a, b)| same_curve(a, b))
                && match (&a.enabled_curve, &b.enabled_curve) {
                    (Some(a), Some(b)) => same_curve(a, b),
                    (a, b) => a.is_none() && b.is_none(),
                }
        })
}

/// A clip was cut in two at `at`. Layers that start at the cut or later follow
/// the right part. If the clip follows one that was cut there too, its right
/// part follows the right part of that. Both parts of a clip move alike, so
/// nothing moves now, and a later edit that shifts what comes after the cut
/// takes parents and children along together.
pub(crate) fn after_split(
    doc: &mut Document,
    left: ClipId,
    right: ClipId,
    at: TimeCode,
    pasted: &HashSet<ClipId>,
) {
    for clip in doc.tracks.iter_mut().flat_map(|track| &mut track.clips) {
        if clip.timeline_start >= at
            && let Some(link) = clip.parent.as_deref_mut()
            && link.clip == Some(left)
        {
            link.clip = Some(right);
        }
    }
    let Some(parent) = doc.clip(right).and_then(Clip::parent_clip) else {
        return;
    };
    let timeline = doc.timeline();
    let next = (timeline.tracks.iter()).find_map(|track| {
        let place = track.clips.iter().position(|clip| clip.id == parent)?;
        let next = (track.clips[place + 1..].iter()).find(|clip| !pasted.contains(&clip.id))?;
        let index = Index::of(timeline);
        (next.timeline_start == at && index.is_next_part(&track.clips[place], next))
            .then_some(next.id)
    });
    if let Some(next) = next
        && let Ok((track, index)) = find_clip(doc, right)
        && let Some(link) = doc.tracks[track].clips[index].parent.as_deref_mut()
    {
        link.clip = Some(next);
    }
}

/// Who takes over from clips that go: the nearest part of the same clip that
/// stays.
pub(crate) struct Heirs(BTreeMap<ClipId, Heir>);

struct Heir {
    /// Where the clip that goes ended.
    until: TimeCode,
    before: Option<ClipId>,
    after: Option<ClipId>,
}

impl Heirs {
    /// All the clips in `gone` are about to be taken off their tracks in one
    /// edit. The ones in `pasted` are only now being put there, and take over
    /// from nothing.
    pub(crate) fn of(doc: &Document, gone: &HashSet<ClipId>, pasted: &HashSet<ClipId>) -> Self {
        let followed: BTreeSet<_> = (doc.timeline().video_clips())
            .filter(|clip| !gone.contains(&clip.id))
            .filter_map(Clip::parent_clip)
            .filter(|parent| gone.contains(parent))
            .collect();
        let mut heirs = BTreeMap::new();
        if followed.is_empty() {
            return Self(heirs);
        }
        let index = Index::of(doc.timeline());
        let tracks: BTreeSet<_> = (followed.iter())
            .filter_map(|clip| Some(index.place(*clip)?.0))
            .collect();
        for run in tracks
            .into_iter()
            .flat_map(|track| index.runs(track, pasted))
        {
            let stays = |clip: &Clip| (!gone.contains(&clip.id)).then_some(clip.id);
            let mut before = None;
            for clip in &run {
                before = stays(clip).or(before);
                if followed.contains(&clip.id)
                    && let Some(until) = index.end(clip)
                {
                    let after = None;
                    heirs.insert(
                        clip.id,
                        Heir {
                            until,
                            before,
                            after,
                        },
                    );
                }
            }
            let mut after = None;
            for clip in run.iter().rev() {
                after = stays(clip).or(after);
                if let Some(heir) = heirs.get_mut(&clip.id) {
                    heir.after = after;
                }
            }
        }
        Self(heirs)
    }

    /// Layers that followed a clip that goes follow the part that takes over. A
    /// layer that starts after the lost part goes with the one after it, and
    /// any other with the one before, while there are both. Where no part is
    /// left a layer keeps its link, and the edit is refused unless it goes too.
    pub(crate) fn take_over<'c>(&self, layers: impl IntoIterator<Item = &'c mut Clip>) {
        if self.0.is_empty() {
            return;
        }
        for layer in layers {
            let start = layer.timeline_start;
            if let Some(link) = layer.parent.as_deref_mut()
                && let Some(heir) = link.clip.and_then(|clip| self.0.get(&clip))
            {
                let [first, second] = if start >= heir.until {
                    [heir.after, heir.before]
                } else {
                    [heir.before, heir.after]
                };
                link.clip = first.or(second).or(link.clip);
            }
        }
    }
}

/// [`Heirs`] for the timeline `doc` is open at.
pub(crate) fn hand_over(doc: &mut Document, gone: &HashSet<ClipId>, pasted: &HashSet<ClipId>) {
    let heirs = Heirs::of(doc, gone, pasted);
    heirs.take_over(doc.tracks.iter_mut().flat_map(|track| &mut track.clips));
}
