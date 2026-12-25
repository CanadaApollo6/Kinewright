//! What an edit did to layers through the clips they follow.
//!
//! The question is always what the parents do to a layer at each of its own
//! frames, before the edit and after it. That is worked out and compared, at
//! the frames where it can differ.

use std::cell::{OnceCell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};

use super::cuts::{Index, same_motion, same_transforms, shows_the_same, transforms};
use super::{PARENT_DEPTH_MAX, ParentLink, ParentOffset, Placement};
use crate::composite::Timeline;
use crate::{AutomationCurve, Clip, ClipId, Document, Effect, TimeCode, TrackId};

/// One link up from a layer.
#[derive(Clone, Copy)]
pub(super) struct Step<'a> {
    pub(super) offset: ParentOffset,
    /// The effects of the clip that is followed, and where it starts.
    pub(super) parent: Option<(&'a [Effect], i64)>,
}

/// Every link from `link` up, with `find` to look clips up.
pub(super) fn steps<'a>(
    mut link: Option<ParentLink>,
    find: impl Fn(ClipId) -> Option<&'a Clip>,
) -> impl Iterator<Item = Step<'a>> {
    (0..=PARENT_DEPTH_MAX).map_while(move |_| {
        let up = link.take()?;
        let parent = up.clip.and_then(&find);
        link = parent.and_then(|clip| clip.parent.as_deref().copied());
        Some(Step {
            offset: up.offset,
            parent: parent.map(|clip| (clip.effects.as_slice(), clip.timeline_start.0)),
        })
    })
}

/// What a step follows, moved in time by `by` frames.
fn along<'a>(step: &Step<'a>, by: i64) -> Option<(&'a [Effect], i64)> {
    let (effects, start) = step.parent?;
    Some((effects, start.saturating_add(by)))
}

/// Take a picture up a chain of links at a frame of the timeline.
pub(super) fn carry<'a>(
    mut picture: Placement,
    steps: impl IntoIterator<Item = Step<'a>>,
    at: TimeCode,
    frame: (u32, u32),
) -> Placement {
    for step in steps {
        if step.offset != ParentOffset::NONE {
            picture = step.offset.placement(frame).after(&picture);
        }
        if let Some((effects, start)) = step.parent {
            let local = TimeCode(at.0.saturating_sub(start));
            picture = Placement::of(effects, local, frame).after(&picture);
        }
    }
    picture
}

/// The layers that an edit moved in time against what carries them, so that
/// their parents now take them elsewhere. A parent that another part took over
/// from counts, and so do keys that were fitted to a new clip length. Layers
/// that were given another parent or offset are left out, and so is what new
/// values of a parent do: both are asked for.
#[must_use]
pub fn slipped_layers(before: &Document, after: &Document) -> Vec<ClipId> {
    let mut slipped = Vec::new();
    for change in changes(before, after) {
        slipped.extend(
            (change.new.timeline.video_clips())
                .filter(|layer| layer.parent.is_some())
                .filter(|layer| change.slipped(layer))
                .map(|layer| layer.id),
        );
    }
    slipped
}

/// What an edit did to layers that were there before, only through the clips
/// they follow.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct CarriedLayers {
    /// Seen elsewhere at one of their own frames, for whatever reason.
    pub moved: Vec<ClipId>,
    /// Following another part of the same clip, without having moved.
    pub repointed: Vec<ClipId>,
}

impl CarriedLayers {
    #[must_use]
    pub fn between(before: &Document, after: &Document) -> Self {
        let mut layers = Self::default();
        for change in changes(before, after) {
            for layer in change.new.timeline.video_clips() {
                let Some(was) = change.old.clip(layer.id) else {
                    continue;
                };
                if was.parent.is_none() && layer.parent.is_none() {
                    continue;
                }
                let [old, new] = [(&change.old, was), (&change.new, layer)].map(|(side, clip)| {
                    steps(clip.parent.as_deref().copied(), |id| side.clip(id)).collect::<Vec<_>>()
                });
                if change.differs(was, layer, &old, &new) {
                    layers.moved.push(layer.id);
                } else if let (Some(old), Some(new)) = (was.parent.as_deref(), &layer.parent)
                    && old.clip != new.clip
                    && change.same_link(*old, **new)
                {
                    layers.repointed.push(layer.id);
                }
            }
        }
        layers
    }
}

/// One timeline before and after an edit.
struct Change<'a> {
    old: Index<'a>,
    new: Index<'a>,
    /// Clips there were that no longer show all they did, by track.
    cut: OnceCell<HashMap<TrackId, Vec<&'a Clip>>>,
    /// Which cut clip each clip of a track was a part of, for tracks asked about.
    runs: RefCell<HashMap<usize, HashMap<ClipId, usize>>>,
}

/// The timelines that exist on both sides and hold linked layers.
fn changes<'a>(before: &'a Document, after: &'a Document) -> impl Iterator<Item = Change<'a>> {
    let linked = |timeline: Timeline<'_>| timeline.video_clips().any(|clip| clip.parent.is_some());
    (after.timelines()).filter_map(move |new| {
        let old = before.timelines().find(|timeline| timeline.id == new.id)?;
        (linked(new) || linked(old)).then(|| Change {
            old: Index::of(old),
            new: Index::of(new),
            cut: OnceCell::new(),
            runs: RefCell::default(),
        })
    })
}

impl<'a> Change<'a> {
    fn slipped(&self, layer: &'a Clip) -> bool {
        self.origin(layer).is_some_and(|was| {
            (self.old_steps(was, layer)).is_some_and(|old| {
                let link = layer.parent.as_deref().copied();
                let new: Vec<_> = steps(link, |id| self.new.clip(id)).collect();
                self.differs(was, layer, &old, &new)
            })
        })
    }

    /// The clip as it was before the edit, or the one it was cut from.
    fn origin(&self, layer: &Clip) -> Option<&'a Clip> {
        if let Some(was) = self.old.clip(layer.id) {
            return Some(was);
        }
        let (track, _) = self.new.place(layer.id)?;
        let left_of = |whole: &Clip| self.new.clip(whole.id).map(|left| &left.source_range);
        let cut = self.cut.get_or_init(|| {
            let shows_less = |whole: &&Clip| {
                left_of(whole).is_none_or(|left| {
                    left.start > whole.source_range.start || left.end < whole.source_range.end
                })
            };
            (self.old.timeline.tracks.iter())
                .map(|track| (track.id, track.clips.iter().filter(shows_less).collect()))
                .collect()
        });
        // A copy looks the same, but the clip it was made from still shows it.
        let shown = &layer.source_range;
        (cut.get(&self.new.timeline.tracks[track].id)?
            .iter()
            .copied())
        .find(|whole| {
            whole.source_range.start <= shown.start
                && shown.end <= whole.source_range.end
                && left_of(whole)
                    .is_none_or(|left| left.end <= shown.start || shown.end <= left.start)
                && shows_the_same(whole, layer)
        })
    }

    /// What carried a layer before, with the new values of any parent that was
    /// given some. `None` when the layer itself was given another parent.
    fn old_steps(&self, was: &'a Clip, layer: &'a Clip) -> Option<Vec<Step<'a>>> {
        let mut found = Vec::new();
        let (mut old, mut new) = (was, layer);
        for depth in 0..=PARENT_DEPTH_MAX {
            let links = [old, new].map(|clip| clip.parent.as_deref().copied());
            let [Some(old_link), Some(new_link)] = links else {
                if links == [None, None] {
                    break;
                }
                if depth == 0 {
                    return None;
                }
                found.extend(steps(links[1], |id| self.new.clip(id)));
                break;
            };
            if !self.same_link(old_link, new_link) {
                if depth == 0 {
                    return None;
                }
                found.extend(steps(Some(new_link), |id| self.new.clip(id)));
                break;
            }
            let pair = (old_link.clip.and_then(|id| self.old.clip(id)))
                .zip(new_link.clip.and_then(|id| self.new.clip(id)));
            found.push(Step {
                offset: old_link.offset,
                parent: pair.map(|(old, new)| {
                    if self.was_given_values(old, new) {
                        let start = new.timeline_start.0 - self.moved_by(old, new);
                        (new.effects.as_slice(), start)
                    } else {
                        (old.effects.as_slice(), old.timeline_start.0)
                    }
                }),
            });
            let Some(pair) = pair else { break };
            (old, new) = pair;
        }
        Some(found)
    }

    /// Whether two links are the same but for a cut in what they follow.
    fn same_link(&self, old: ParentLink, new: ParentLink) -> bool {
        old.offset == new.offset
            && match (old.clip, new.clip) {
                (Some(old), Some(new)) => old == new || self.was_one_with(old, new),
                (old, new) => old == new,
            }
    }

    /// Whether `new` is a part of the clip that `old` was a part of.
    fn was_one_with(&self, old: ClipId, new: ClipId) -> bool {
        let Some((track, _)) = self.old.place(old) else {
            return false;
        };
        let origin = self.new.clip(new).and_then(|new| self.origin(new));
        let mut runs = self.runs.borrow_mut();
        let run = runs.entry(track).or_insert_with(|| {
            (self.old.runs(track, &HashSet::new()).iter().enumerate())
                .flat_map(|(run, clips)| clips.iter().map(move |clip| (clip.id, run)))
                .collect()
        });
        origin.is_some_and(|origin| run.get(&origin.id).is_some_and(|it| run[&old] == *it))
    }

    /// How far an edit moved a clip in time, by the frames it shows. Trimming
    /// or cutting one moves nothing.
    fn moved_by(&self, old: &Clip, new: &Clip) -> i64 {
        let start = new.timeline_start.0 - old.timeline_start.0;
        if self.old.end(old) == self.new.end(new)
            || (start == 0 && old.source_range.start == new.source_range.start)
        {
            return 0;
        }
        let [from, to] = [old, new].map(|clip| clip.source_range.start);
        if from == to || old.speed_percent != new.speed_percent {
            return start;
        }
        let between = Clip {
            asset: old.asset,
            speed_percent: old.speed_percent,
            ..Clip::showing(
                old.id,
                old.content.clone(),
                from.min(to)..from.max(to),
                from,
            )
        };
        let between = (self.old.timeline.clip_duration(&between)).map_or(0, |length| length.0);
        start - if from < to { between } else { -between }
    }

    /// Whether a parent has other values or keys than before, and not only keys
    /// that went along with the clip, stayed in place under a trim, or were
    /// fitted to its new length.
    fn was_given_values(&self, old: &Clip, new: &Clip) -> bool {
        let start = new.timeline_start.0 - old.timeline_start.0;
        let shifts = [0, start, self.moved_by(old, new)];
        !same_transforms(&old.effects, &new.effects, |old, new| {
            let same_values = old.keyframes.len() == new.keyframes.len()
                && (old.keyframes.iter().zip(&new.keyframes)).all(|(old, new)| {
                    old.value == new.value && old.interpolation == new.interpolation
                });
            let fitted = old.motion.is_some() && (new.motion.is_none() || old.motion == new.motion);
            let shifted = |by: i64| {
                (old.keyframes.iter().zip(&new.keyframes))
                    .all(|(old, new)| new.at.0 + start - old.at.0 == by)
            };
            same_values && (fitted || old.keyframes.len() < 2 || shifts.into_iter().any(shifted))
        })
    }

    /// Whether the parents take a layer elsewhere than before at one of the
    /// frames it shows.
    fn differs(&self, was: &Clip, layer: &Clip, old: &[Step<'_>], new: &[Step<'_>]) -> bool {
        let moved_by = self.moved_by(was, layer);
        let same = |old: &Step<'_>, new: &Step<'_>| {
            old.offset == new.offset
                && match (along(old, moved_by), new.parent) {
                    (Some(old), Some(new)) => same_motion(old, new),
                    (old, new) => old.is_none() && new.is_none(),
                }
        };
        if old.len() == new.len() && old.iter().zip(new).all(|(old, new)| same(old, new)) {
            return false;
        }
        let first = layer.timeline_start.0;
        let last = (self.new.end(layer)).map_or(first, |end| (end.0 - 1).max(first));
        let mut frames = BTreeSet::from([first, last]);
        let then = old.iter().filter_map(|step| along(step, moved_by));
        for (effects, start) in then.chain(new.iter().filter_map(|step| step.parent)) {
            frames.extend(
                (transforms(effects)
                    .filter(|effect| effect.enabled || effect.enabled_curve.is_some()))
                .flat_map(|effect| effect.keyframes.values().chain(&effect.enabled_curve))
                .flat_map(|curve: &AutomationCurve| &curve.keyframes)
                .map(|key| key.at.0.saturating_add(start))
                .filter(|at| (first..=last).contains(at)),
            );
        }
        let keys: Vec<_> = frames.iter().copied().collect();
        // Eased keys can agree at both ends and in the middle.
        frames.extend(keys.windows(2).flat_map(|pair| {
            let span = pair[1] - pair[0];
            [1, 2, 3].map(|part| pair[0] + span * part / 4)
        }));
        let frame = self.new.timeline.resolution;
        let place = |steps: &[Step<'_>], at: i64| {
            let steps = steps.iter().copied();
            carry(Placement::FULL_FRAME, steps, TimeCode(at), frame)
        };
        frames
            .into_iter()
            .any(|at| !place(old, at - moved_by).is_near(&place(new, at)))
    }
}
