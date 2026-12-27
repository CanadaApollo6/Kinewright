use std::cell::Cell;

use super::super::changed_layers;
use super::*;
use crate::enabled_runs::tests::LOOKS;
use crate::project_format::tests::{PORTRAIT, clip, fps, track};
use crate::project_format::{Resize, size_change};
use crate::{
    AutomationCurve, Document, KeyframeInterpolation, MatteChannel, SolidColor, TrackMatte,
};

thread_local! {
    /// How often two runs were compared.
    pub(super) static STEPS: Cell<usize> = const { Cell::new(0) };
}

fn grey(id: u64, at: i64, length: i64) -> Clip {
    let grey = ClipContent::Solid(SolidColor { r: 9, g: 9, b: 9 });
    let mut clip = clip(id, grey, 0);
    clip.timeline_start = TimeCode(at);
    clip.source_range = TimeCode::ZERO..TimeCode(length);
    clip
}

fn shaped_by(mut clip: Clip, track: u64, invert: bool) -> Clip {
    clip.track_matte = Some(TrackMatte {
        track: TrackId(track),
        channel: MatteChannel::Alpha,
        invert,
    });
    clip
}

fn switched(mut clip: Clip, keys: impl IntoIterator<Item = (i64, i64)>) -> Clip {
    let key = |(at, value)| Keyframe {
        at: TimeCode(at),
        value,
        interpolation: KeyframeInterpolation::Hold,
        tangent_in: 0,
        tangent_out: 0,
    };
    clip.enabled_curve = Some(Box::new(AutomationCurve {
        motion: None,
        keyframes: keys.into_iter().map(key).collect(),
    }));
    clip
}

/// Tracks 1, 2 and so on, from the bottom.
fn project(tracks: Vec<Vec<Clip>>) -> Document {
    let mut document = Document {
        tracks: (1..)
            .zip(tracks)
            .map(|(id, clips)| track(id, clips))
            .collect(),
        fps: fps(30),
        ..Document::default()
    };
    document.recompute_duration().unwrap();
    document.validate().unwrap();
    document
}

/// The layer that shows at a frame, and whether it has something to show.
fn shows(layers: &[Layer<'_>], index: usize, at: i64) -> bool {
    let clip = layers[index].clip;
    let local = TimeCode(at - clip.timeline_start.0);
    let on = local.0 >= 0 && local < clip.source_range.end && clip.is_enabled_at(local);
    on && clip.content != ClipContent::Adjustment
        && clip.track_matte.is_none_or(|matte| {
            matte.invert
                || (0..layers.len())
                    .any(|other| layers[other].track.id == matte.track && shows(layers, other, at))
        })
}

/// Three tracks, each shaped by the one above it, with gaps, clips that meet,
/// switches and adjustments.
#[test]
fn a_pair_is_what_both_show_at_each_frame() {
    let mut state = 11_u64;
    let mut number = |limit: i64| {
        state = (state.wrapping_mul(6_364_136_223_846_793_005)).wrapping_add(1_442_695_040_888_963);
        i64::try_from(state >> 33).unwrap() % limit
    };
    let (mut found, mut hidden) = (0, 0);
    for _ in 0..300 {
        let tracks = (1..=3).map(|track| {
            let mut at = 0;
            (0..number(6))
                .map(|place| {
                    let length = 1 + number(12);
                    at += number(3) * number(4);
                    let mut clip = grey(track * 10 + place.unsigned_abs(), at, length);
                    at += length;
                    if number(8) == 0 {
                        clip.content = ClipContent::Adjustment;
                    }
                    if track < 3 && number(4) > 0 {
                        clip = shaped_by(clip, track + 1, number(4) == 0);
                    }
                    if number(3) == 0 {
                        let first = number(6) - 2;
                        let keys = [(first, number(2)), (first + 1 + number(8), number(2))];
                        clip = switched(clip, keys);
                    }
                    clip.enabled = number(6) > 0;
                    clip
                })
                .collect()
        });
        let document = project(tracks.collect());
        let layers = changed_layers(&document, &Resize::new(&document, PORTRAIT));
        let mut expected = Vec::new();
        for (user, layer) in layers.iter().enumerate() {
            let Some(matte) = layer.clip.track_matte else {
                continue;
            };
            for other in (0..layers.len()).filter(|at| layers[*at].track.id == matte.track) {
                let start = layer.clip.timeline_start.0;
                let frames: Vec<_> = (start..start + layer.clip.source_range.end.0)
                    .filter(|at| layer.clip.is_enabled_at(TimeCode(at - start)))
                    .filter(|at| shows(&layers, other, *at))
                    .collect();
                if frames.is_empty() {
                    hidden += 1;
                } else {
                    expected.push((user, other, frames));
                }
            }
        }
        let pairs: Vec<_> = (matte_pairs(&layers).into_iter())
            .map(|pair| {
                let frames = pair.shared.iter().flat_map(|run| run.start.0..run.end.0);
                (pair.user, pair.matte, frames.collect::<Vec<_>>())
            })
            .collect();
        found += pairs.len();
        assert_eq!(pairs, expected, "{:?}", document.tracks);
    }
    assert!(found > 300 && hidden > 300, "{found} and {hidden}");
}

#[test]
fn layers_that_shape_one_another_are_one_group() {
    let pairs = [(4, 1), (2, 3), (3, 1), (5, 6), (7, 6), (6, 5)].map(|(user, matte)| MattePair {
        user,
        matte,
        shared: Vec::new(),
    });
    let groups = matte_groups(&pairs);
    assert_eq!(
        groups,
        [BTreeSet::from([1, 2, 3, 4]), BTreeSet::from([5, 6, 7])]
    );
    assert_eq!(matte_groups(&[]), Vec::<BTreeSet<_>>::new());
}

/// Many clips over many: each only meets the one it is on screen with.
#[test]
fn clips_that_never_meet_are_not_compared() {
    const CLIPS: u64 = 1_000;
    let row = |first: u64| {
        (0..CLIPS).map(move |place| grey(first + place, i64::try_from(place).unwrap() * 10, 10))
    };
    let users = row(1).map(|clip| shaped_by(clip, 2, false)).collect();
    let document = project(vec![users, row(5_000).collect()]);
    let layers = changed_layers(&document, &Resize::new(&document, PORTRAIT));
    STEPS.set(0);
    let pairs = matte_pairs(&layers);
    assert_eq!(pairs.len(), 1_000);
    assert_eq!(matte_groups(&pairs).len(), 1_000);
    assert_eq!(STEPS.get(), 1_000);
}

/// A clip that blinks over one that blinks, and over many short ones.
#[test]
fn runs_are_merged_in_one_pass() {
    let blinking = |clip: Clip, length: i64| switched(clip, (0..length).map(|at| (at, at % 2)));
    let long = || shaped_by(blinking(grey(1, 0, 2_000), 2_000), 2, false);
    let short = |place: i64| grey(5_000 + place.unsigned_abs(), place * 2, 2);
    for (matte, pairs) in [
        (vec![blinking(grey(2, 0, 2_000), 2_000)], 1),
        ((0..1_000).map(short).collect(), 1_000),
    ] {
        let document = project(vec![vec![long()], matte]);
        let layers = changed_layers(&document, &Resize::new(&document, PORTRAIT));
        STEPS.set(0);
        assert_eq!(matte_pairs(&layers).len(), pairs);
        assert!(STEPS.get() <= 2_000, "{}", STEPS.get());
    }
}

/// Only clips that shape, or are shaped, are asked when they are on.
#[test]
fn a_clip_without_a_matte_is_not_looked_at() {
    let ramp = |mut clip: Clip| {
        clip = switched(clip, [(0, 0), (90_000, 1)]);
        for key in &mut clip.enabled_curve.as_mut().unwrap().keyframes {
            key.interpolation = KeyframeInterpolation::Linear;
        }
        clip
    };
    let shaped = vec![shaped_by(grey(1, 0, 10), 2, false)];
    let away = vec![grey(2, 0, 10), ramp(grey(3, 10, 100_000))];
    let alone = vec![ramp(grey(4, 0, 100_000))];
    let document = project(vec![shaped, away, alone]);
    LOOKS.set(0);
    let change = size_change(&document, PORTRAIT, true);
    assert_eq!(change.stretched, []);
    assert_eq!(LOOKS.get(), 0);
}
