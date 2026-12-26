//! Which clips shape others while both are on screen, found the way the
//! renderer finds it: a clip that is switched off neither shows nor shapes.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use super::{Affine, Layer};
use crate::{Clip, ClipContent, CompositeId, Keyframe, TimeCode, TrackId};

type Run = Range<TimeCode>;

/// A clip and one that shapes it, and the frames of their timeline at which it
/// does.
pub(super) struct MattePair {
    pub user: usize,
    pub matte: usize,
    shared: Vec<Run>,
}

/// Where each layer is in time.
struct OnScreen<'a> {
    layers: &'a [Layer<'a>],
    /// From each layer's first frame to its end.
    spans: Vec<Run>,
    /// The layers on each track that shapes another, in the order of time.
    tracks: BTreeMap<(CompositeId, TrackId), Vec<usize>>,
}

impl<'a> OnScreen<'a> {
    fn new(layers: &'a [Layer<'a>]) -> Self {
        let mut tracks: BTreeMap<_, Vec<_>> = (layers.iter())
            .filter_map(|layer| Some(((layer.timeline.id, layer.clip.track_matte?.track), vec![])))
            .collect();
        for (index, layer) in layers.iter().enumerate() {
            if let Some(track) = tracks.get_mut(&(layer.timeline.id, layer.track.id)) {
                track.push(index);
            }
        }
        let span = |layer: &Layer<'_>| {
            let start = layer.clip.timeline_start;
            let length = layer.timeline.clip_duration(layer.clip).unwrap_or_default();
            start..TimeCode(start.0.saturating_add(length.0))
        };
        Self {
            layers,
            spans: layers.iter().map(span).collect(),
            tracks,
        }
    }

    /// The layers that share a frame with this one, on the track that shapes it.
    fn mattes(&self, index: usize) -> &[usize] {
        let layer = &self.layers[index];
        let Some(track) = (layer.clip.track_matte)
            .and_then(|matte| self.tracks.get(&(layer.timeline.id, matte.track)))
        else {
            return &[];
        };
        // Clips on a track never overlap, so their ends are in order too.
        let span = &self.spans[index];
        let first = track.partition_point(|matte| self.spans[*matte].end <= span.start);
        let rest = &track[first..];
        &rest[..rest.partition_point(|matte| self.spans[*matte].start < span.end)]
    }

    fn switched_on(&self, index: usize) -> Vec<Run> {
        let Range { start, end } = self.spans[index];
        let at = |local: TimeCode| TimeCode(start.0.saturating_add(local.0));
        let length = TimeCode(end.0 - start.0);
        (self.layers[index].clip.enabled_runs(TimeCode::ZERO, length))
            .into_iter()
            .map(|(from, to)| at(from)..at(to))
            .collect()
    }

    /// When a layer gives a clip it shapes something to show. `known` has the
    /// answers so far.
    fn shaping<'k>(&self, index: usize, known: &'k mut BTreeMap<usize, Vec<Run>>) -> &'k [Run] {
        if !known.contains_key(&index) {
            // A track never shapes itself, but do not go round if one does.
            known.insert(index, Vec::new());
            let clip = self.layers[index].clip;
            // An adjustment alone on a track has nothing to show.
            let mut runs = if matches!(clip.content, ClipContent::Adjustment) {
                Vec::new()
            } else {
                self.switched_on(index)
            };
            // Where its own matte is empty, it shows nothing either.
            if clip.track_matte.is_some_and(|matte| !matte.invert) {
                runs = (self.mattes(index).iter())
                    .flat_map(|matte| shared(&runs, self.shaping(*matte, known)))
                    .collect();
            }
            known.insert(index, runs);
        }
        &known[&index]
    }
}

/// The frames in both. The runs of each are in order and apart.
fn shared(a: &[Run], b: &[Run]) -> Vec<Run> {
    let mut found = Vec::new();
    let from = |runs: &[Run], start| runs.partition_point(|run| run.end <= start);
    let (Some(first_a), Some(first_b)) = (a.first(), b.first()) else {
        return found;
    };
    let (mut left, mut right) = (from(a, first_b.start), from(b, first_a.start));
    while let (Some(one), Some(other)) = (a.get(left), b.get(right)) {
        #[cfg(test)]
        tests::STEPS.set(tests::STEPS.get() + 1);
        let both = one.start.max(other.start)..one.end.min(other.end);
        if !both.is_empty() {
            found.push(both);
        }
        if one.end <= other.end {
            left += 1;
        } else {
            right += 1;
        }
    }
    found
}

pub(super) fn matte_pairs(layers: &[Layer<'_>]) -> Vec<MattePair> {
    if layers.iter().all(|layer| layer.clip.track_matte.is_none()) {
        return Vec::new();
    }
    let on_screen = OnScreen::new(layers);
    let mut known = BTreeMap::new();
    let mut pairs = Vec::new();
    for user in 0..layers.len() {
        let mattes = on_screen.mattes(user);
        if mattes.is_empty() {
            continue;
        }
        let runs = on_screen.switched_on(user);
        for &matte in mattes {
            let shared = shared(&runs, on_screen.shaping(matte, &mut known));
            if !shared.is_empty() {
                pairs.push(MattePair {
                    user,
                    matte,
                    shared,
                });
            }
        }
    }
    pairs
}

/// The layers that have to stay together, because they shape one another.
pub(super) fn matte_groups(pairs: &[MattePair]) -> Vec<BTreeSet<usize>> {
    fn head(leads: &mut [usize], mut layer: usize) -> usize {
        while leads[layer] != layer {
            leads[layer] = leads[leads[layer]];
            layer = leads[layer];
        }
        layer
    }
    let layers = pairs.iter().map(|pair| pair.user.max(pair.matte) + 1).max();
    // Each layer leads to another of its group, and the head to itself.
    let mut leads: Vec<_> = (0..layers.unwrap_or(0)).collect();
    for pair in pairs {
        let [user, matte] = [pair.user, pair.matte].map(|layer| head(&mut leads, layer));
        leads[user] = matte;
    }
    let mut groups = BTreeMap::<_, BTreeSet<_>>::new();
    for layer in pairs.iter().flat_map(|pair| [pair.user, pair.matte]) {
        let group = groups.entry(head(&mut leads, layer)).or_default();
        group.insert(layer);
    }
    groups.into_values().collect()
}

impl MattePair {
    /// Whether the matte still covers the same part of the clip it shapes.
    /// `after` has each layer's clip as it will be.
    pub(super) fn in_register(&self, layers: &[Layer<'_>], after: &[Clip]) -> bool {
        let pair = [self.user, self.matte].map(|index| (&layers[index], &after[index]));
        if pair.iter().all(|(layer, _)| !layer.reshaped()) {
            return true;
        }
        if pair.iter().any(|(layer, _)| layer.redrawn_inside()) {
            return false;
        }
        // With the same parent and offset they are carried alike.
        if pair[0].1.parent != pair[1].1.parent {
            return false;
        }
        let between = |at: TimeCode, size: usize| {
            let [user, matte] = pair.map(|(layer, after)| -> Affine {
                let clip = if size == 0 { layer.clip } else { after };
                layer.map(clip, TimeCode(at.0 - clip.timeline_start.0), size)
            });
            Some(matte.inverse()?.after(user))
        };
        self.sample_frames(layers).into_iter().all(|at| {
            matches!((between(at, 0), between(at, 1)), (Some(old), Some(new)) if old.is_near(new))
        })
    }

    /// The first and the last frame of each stretch both are shown for, the
    /// ones at which either has a key, and the ones halfway between.
    fn sample_frames(&self, layers: &[Layer<'_>]) -> BTreeSet<TimeCode> {
        let mut keys = BTreeSet::new();
        let ([first, ..], [.., last]) = (self.shared.as_slice(), self.shared.as_slice()) else {
            return keys;
        };
        for layer in [self.user, self.matte].map(|index| &layers[index]) {
            let start = layer.clip.timeline_start;
            let at = |key: &Keyframe| TimeCode(start.0.saturating_add(key.at.0));
            let effects = (layer.clip.effects.iter())
                .filter(|effect| matches!(effect.name.as_str(), "transform" | "reframe"));
            for curve in
                effects.flat_map(|effect| effect.keyframes.values().chain(&effect.enabled_curve))
            {
                let from = curve.keyframes.partition_point(|key| at(key) < first.start);
                let inside = curve.keyframes[from..].iter().map(at);
                keys.extend(inside.take_while(|at| *at < last.end));
            }
        }
        let mut frames = BTreeSet::new();
        for run in &self.shared {
            let mut inside = BTreeSet::from([run.start, TimeCode(run.end.0 - 1)]);
            inside.extend(keys.range(run.clone()));
            let between = (inside.iter().zip(inside.iter().skip(1)))
                .map(|(a, b)| TimeCode(a.0 + (b.0 - a.0) / 2))
                .collect::<Vec<_>>();
            frames.extend(inside);
            frames.extend(between);
        }
        frames
    }
}

#[cfg(test)]
#[path = "matte_pair_tests.rs"]
mod tests;
