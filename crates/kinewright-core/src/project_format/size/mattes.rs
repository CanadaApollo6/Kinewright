//! Which clips shape others while both are on screen, found the way the
//! renderer finds it: a clip that is switched off neither shows nor shapes.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use super::{Affine, Layer};
use crate::{Clip, ClipContent, CompositeId, TimeCode, TrackId};

type Run = Range<TimeCode>;

/// A clip and one that shapes it, and the frames of their timeline at which it
/// does.
pub(super) struct MattePair {
    pub user: usize,
    pub matte: usize,
    shared: Vec<Run>,
}

struct OnScreen<'a> {
    layers: &'a [Layer<'a>],
    tracks: BTreeMap<(CompositeId, TrackId), Vec<usize>>,
    /// When each layer is switched on.
    runs: Vec<Vec<Run>>,
    /// When each layer gives a clip it shapes something to show, once known.
    shaping: Vec<Option<Vec<Run>>>,
}

impl OnScreen<'_> {
    /// The layers on the track that shapes this one.
    fn mattes(&self, index: usize) -> Vec<usize> {
        let layer = &self.layers[index];
        (layer.clip.track_matte)
            .and_then(|matte| self.tracks.get(&(layer.timeline.id, matte.track)))
            .cloned()
            .unwrap_or_default()
    }

    fn shaping(&mut self, index: usize) -> Vec<Run> {
        if let Some(known) = &self.shaping[index] {
            return known.clone();
        }
        self.shaping[index] = Some(Vec::new());
        let clip = self.layers[index].clip;
        // An adjustment alone on a track has nothing to show.
        let mut runs = if matches!(clip.content, ClipContent::Adjustment) {
            Vec::new()
        } else {
            self.runs[index].clone()
        };
        // Where its own matte is empty, it shows nothing either.
        if clip.track_matte.is_some_and(|matte| !matte.invert) {
            let shown: Vec<_> = (self.mattes(index).into_iter())
                .flat_map(|matte| self.shaping(matte))
                .collect();
            runs = shared(&runs, &shown);
        }
        self.shaping[index] = Some(runs.clone());
        runs
    }
}

fn shared(a: &[Run], b: &[Run]) -> Vec<Run> {
    (a.iter())
        .flat_map(|a| b.iter().map(|b| a.start.max(b.start)..a.end.min(b.end)))
        .filter(|run| !run.is_empty())
        .collect()
}

pub(super) fn matte_pairs(layers: &[Layer<'_>]) -> Vec<MattePair> {
    if layers.iter().all(|layer| layer.clip.track_matte.is_none()) {
        return Vec::new();
    }
    let mut tracks = BTreeMap::<_, Vec<_>>::new();
    for (index, layer) in layers.iter().enumerate() {
        let track = (layer.timeline.id, layer.track.id);
        tracks.entry(track).or_default().push(index);
    }
    let mut on_screen = OnScreen {
        layers,
        tracks,
        runs: layers.iter().map(switched_on).collect(),
        shaping: vec![None; layers.len()],
    };
    let mut pairs = Vec::new();
    for user in 0..layers.len() {
        for matte in on_screen.mattes(user) {
            let shaping = on_screen.shaping(matte);
            let shared = shared(&on_screen.runs[user], &shaping);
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

fn switched_on(layer: &Layer<'_>) -> Vec<Run> {
    let start = layer.clip.timeline_start;
    let length = layer.timeline.clip_duration(layer.clip).unwrap_or_default();
    (layer.clip.enabled_runs(TimeCode::ZERO, length).into_iter())
        .map(|(from, to)| {
            TimeCode(start.0.saturating_add(from.0))..TimeCode(start.0.saturating_add(to.0))
        })
        .collect()
}

/// The layers that have to stay together, because they shape one another.
pub(super) fn matte_groups(pairs: &[MattePair]) -> Vec<BTreeSet<usize>> {
    let mut groups: Vec<BTreeSet<usize>> = Vec::new();
    for MattePair { user, matte, .. } in pairs {
        let (mut joined, rest) = (groups.into_iter())
            .partition::<Vec<_>, _>(|group| group.contains(user) || group.contains(matte));
        let mut group = joined.pop().unwrap_or_default();
        group.extend(joined.into_iter().flatten());
        group.extend([*user, *matte]);
        groups = rest;
        groups.push(group);
    }
    groups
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
        for layer in [self.user, self.matte].map(|index| &layers[index]) {
            let effects = (layer.clip.effects.iter())
                .filter(|effect| matches!(effect.name.as_str(), "transform" | "reframe"));
            for curve in
                effects.flat_map(|effect| effect.keyframes.values().chain(&effect.enabled_curve))
            {
                keys.extend(
                    (curve.keyframes.iter())
                        .map(|key| TimeCode(layer.clip.timeline_start.0.saturating_add(key.at.0))),
                );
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
